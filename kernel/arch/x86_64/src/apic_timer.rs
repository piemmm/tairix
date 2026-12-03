//! PIT-calibrated LAPIC timer driver.
//!
//! The LAPIC timer runs at the CPU's bus frequency divided by a
//! programmable divisor; that frequency is not advertised by any
//! architectural register on pre-Skylake parts. The portable
//! calibration trick (Intel SDM Vol. 3A §11.5.4, "Local APIC Timer")
//! is to:
//!
//! 1. Program the LAPIC timer in **one-shot** mode with a known
//!    divisor and a large initial-count.
//! 2. Use the i8254 Programmable Interval Timer (PIT) — which has a
//!    fixed 1.193182 MHz tick — to busy-wait a precisely-known
//!    interval.
//! 3. Sample the LAPIC's current-count register before and after the
//!    interval; the delta gives ticks-per-second.
//! 4. From ticks-per-second compute the initial-count to program for
//!    the desired periodic tick (typically 1 ms for the scheduler).
//!
//! This module exposes:
//!
//! * [`PortIo`] — trait wrapping the three I/O ports PIT channel 2 is
//!   driven through (`0x42`, `0x43`, `0x61`). Production impl
//!   `PolledPit` is `#[cfg(target_os = "none")]`-only and wraps `in`
//!   /`out` instructions with a documented `// SAFETY:` rationale.
//! * [`calibrate`] — one window of channel 2, waited out for as long as
//!   its count is seen to move, so a PIT that stops, or ports nothing
//!   answers at, fail closed rather than hanging or calibrating nonsense.
//! * [`compute_initial_count`] — the pure ticks-per-second → initial-
//!   count math, host-unit-tested.
//! * [`Calibration`] — the parameters produced by [`calibrate`] and
//!   consumed by [`program_oneshot_disarmed`] (the per-quantum
//!   initial-count the tickless one-shot is armed to).
//!
//! Calibration via PIT channel 2 (gated by port 0x61 bit 0) is the
//! recommended approach because channel 0 may already be in use by
//! firmware and channel 2 has no IRQ side-effects.
//!
//! References:
//! * Intel SDM Vol. 3A §11.5.4 (LAPIC timer).
//! * Intel 8254 Programmable Interval Timer datasheet.

use crate::apic::{lapic_reg, Lapic, LapicMmio};

/// PIT base frequency (Hz). This is fixed by the 8254 part — the
/// classical 14.31818 MHz / 12.
pub const PIT_FREQUENCY_HZ: u64 = 1_193_182;

/// Divisor encoded into the LAPIC timer's Divide Configuration
/// Register (SDM §11.5.4). We always calibrate with `Divide16` because
/// it gives a comfortable count range on every CPU we target.
pub const LAPIC_TIMER_DIVIDE_16_RAW: u32 = 0b0011;
/// Numeric divisor selected by [`LAPIC_TIMER_DIVIDE_16_RAW`].
pub const LAPIC_TIMER_DIVIDE_16: u32 = 16;

/// `LVT_TIMER.mode` bits (SDM §11.5.4, Figure 11-11).
pub mod timer_mode {
    /// One-shot mode (initial-count decrements once to zero, then stops).
    ///
    /// TAIRiX programs the LAPIC timer one-shot only (
    /// tickless / `NO_HZ`); there is no periodic-mode constant because no
    /// path arms a fixed-frequency auto-reload (no dead code).
    pub const ONE_SHOT: u32 = 0b00 << 17;
}

/// Why PIT channel 2 could not time a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PitError {
    /// Nothing answers at its ports as an 8254 does, as on a machine built
    /// without one.
    Absent,
    /// Its count did not move: the PIT's clock does not run, as where
    /// firmware gates the 8254's.
    Stopped,
    /// Its count ran on past the window without its output, read through
    /// port `0x61`, rising.
    OutputOutOfStep,
}

/// Errors returned by the calibration helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationError {
    /// `period_micros` was zero or wider than the PIT's 16-bit reload
    /// can express in a single arming. Use a smaller window and call
    /// [`calibrate`] repeatedly if a longer interval is needed.
    PeriodOutOfRange,
    /// The LAPIC counter did not change measurably during the PIT
    /// window — strongly suggests the LAPIC is not actually running
    /// (timer LVT still masked, divisor mis-programmed, or no MMIO).
    NoLapicTickDetected,
    /// The PIT could not time the window.
    Pit(PitError),
    /// The TSC did not advance across the window.
    NoTscTickDetected,
}

impl CalibrationError {
    /// Stable cause string for audit records, naming the check that failed.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PeriodOutOfRange => "timer_calibration_window_out_of_range",
            Self::NoLapicTickDetected => "timer_calibration_lapic_stopped",
            Self::Pit(PitError::Absent) => "timer_calibration_pit_absent",
            Self::Pit(PitError::Stopped) => "timer_calibration_pit_stopped",
            Self::Pit(PitError::OutputOutOfStep) => "timer_calibration_pit_output_out_of_step",
            Self::NoTscTickDetected => "timer_calibration_tsc_stopped",
        }
    }
}

impl From<PitError> for CalibrationError {
    fn from(error: PitError) -> Self {
        Self::Pit(error)
    }
}

/// The 8254's command port.
const PIT_COMMAND: u16 = 0x43;
/// PIT channel 2's data port.
const PIT_CHANNEL_2: u16 = 0x42;
/// System control port B: bit 0 gates channel 2, bit 1 lets it drive the
/// speaker, bit 5 reads its output.
const PORT_B: u16 = 0x61;
const CHANNEL_2_GATE: u8 = 1 << 0;
const SPEAKER_ON: u8 = 1 << 1;
const CHANNEL_2_OUTPUT: u8 = 1 << 5;
/// Channel 2, its count written low byte then high, mode 0 (interrupt on
/// terminal count), binary.
const CHANNEL_2_ONE_SHOT: u8 = 0xB0;
/// Latches channel 2's count, so its two bytes are read from one instant.
const LATCH_CHANNEL_2: u8 = 0x80;
/// Reads back channel 2's status byte, which carries its programming.
const READ_BACK_STATUS_2: u8 = 0xE8;
/// The status byte's copy of the command's access, mode and BCD bits.
const STATUS_PROGRAMMING: u8 = 0x3F;

/// Reads of channel 2's output between two samples of its count: the
/// window's end is seen to one port read but for the rare sample, three.
const OUTPUT_READS_PER_SAMPLE: u32 = 64;

/// Unchanged samples in a row that show channel 2's count has stopped. A
/// counting PIT moves every 838 ns, and the 16,384 port reads between that
/// many samples take longer than that on any machine, an emulator that times
/// its guest by the instructions it runs included.
const STOPPED_SAMPLES: u32 = 256;

/// The 16-bit count's whole range: what a first sample, taken before the
/// count loaded, can put on the run ahead of the window's own ticks.
const COUNT_RANGE: u32 = 1 << 16;

/// PIT I/O port abstraction. Production uses [`PolledPit`]; tests use
/// an in-memory mock (see the `tests` module, `#[cfg(test)]`-only).
pub trait PortIo {
    /// Read one byte from `port`.
    fn inb(&mut self, port: u16) -> u8;
    /// Write one byte to `port`.
    fn outb(&mut self, port: u16, value: u8);
}

/// Time-stamp-counter reader. Production uses [`Rdtsc`]; tests use the
/// in-memory `MockTsc` (see the `tests` module).
///
/// The TSC is sampled across the same PIT calibration window the LAPIC
/// is measured over, so the resulting `tsc_per_second` is derived from
/// exactly the same time base as `ticks_per_second`. Wiring the reader
/// as a trait rather than calling `_rdtsc()` directly inside
/// [`calibrate`] keeps the calibration deterministic under host unit
/// tests (no flaky tests).
pub trait TscReader {
    /// Read the current TSC value.
    fn read(&mut self) -> u64;
}

/// Production [`TscReader`]: reads the time-stamp counter.
///
/// `calibrate`'s own tests drive the calibration window through a mock
/// reader, so this one is exercised only on the kernel target.
#[derive(Debug, Default, Clone, Copy)]
pub struct Rdtsc;

impl TscReader for Rdtsc {
    fn read(&mut self) -> u64 {
        crate::tsc::read_tsc()
    }
}

/// Computed calibration result: LAPIC ticks-per-second, the matching
/// `initial_count`, and the time-stamp-counter rate sampled across the
/// same PIT calibration window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Calibration {
    /// LAPIC counter ticks observed per second, with the divisor
    /// applied. Use [`compute_initial_count`] to convert this into
    /// the value programmed into the LAPIC's initial-count register
    /// for any period.
    pub ticks_per_second: u64,
    /// `initial_count` that produces a period of `period_micros`.
    pub initial_count: u32,
    /// The period the `initial_count` field above was derived for.
    pub period_micros: u32,
    /// Time-stamp-counter ticks observed per second, sampled across
    /// the same PIT window as `ticks_per_second`.
    ///
    /// The rate an `rdtsc` reading becomes nanoseconds since boot at, and a
    /// deadline becomes a TSC reading at ([`tairix_arch_api::CounterRate`]).
    pub tsc_per_second: u64,
}

impl Calibration {
    /// One `initial_count` quantum rebased from LAPIC ticks onto the TSC, so
    /// it can be added to an `rdtsc` reading; `0` when either rate is unknown.
    #[must_use]
    pub fn quantum_tsc(self) -> u64 {
        if self.ticks_per_second == 0 {
            return 0;
        }
        let ticks = u128::from(self.initial_count).saturating_mul(u128::from(self.tsc_per_second))
            / u128::from(self.ticks_per_second);
        u64::try_from(ticks).unwrap_or(u64::MAX)
    }
}

/// Pure ticks/sec → initial-count math.
///
/// Caps the result at `u32::MAX`; the LAPIC register is 32-bit and a
/// saturated value simply produces the slowest tick the divisor
/// supports, which is acceptable for the scheduler.
///
/// # Errors
///
/// Returns [`CalibrationError::PeriodOutOfRange`] if `period_micros`
/// is `0`.
pub fn compute_initial_count(
    ticks_per_second: u64,
    period_micros: u32,
) -> Result<u32, CalibrationError> {
    if period_micros == 0 {
        return Err(CalibrationError::PeriodOutOfRange);
    }
    // ticks_in_period = ticks_per_second * period_micros / 1_000_000.
    let numerator = ticks_per_second.saturating_mul(u64::from(period_micros));
    let count = numerator / 1_000_000;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Compute PIT reload value for a one-shot delay of `period_micros`.
///
/// The reload register is 16-bit, so the longest delay this expresses
/// is `65535 / 1.193182 MHz ≈ 54.9 ms`. Callers that need longer
/// windows must iterate.
///
/// # Errors
///
/// Returns [`CalibrationError::PeriodOutOfRange`] if the computed
/// reload would exceed `0xFFFF` or be zero.
pub fn compute_pit_reload(period_micros: u32) -> Result<u16, CalibrationError> {
    if period_micros == 0 {
        return Err(CalibrationError::PeriodOutOfRange);
    }
    let reload = (PIT_FREQUENCY_HZ * u64::from(period_micros)) / 1_000_000;
    if reload == 0 || reload > 0xFFFF {
        return Err(CalibrationError::PeriodOutOfRange);
    }
    // SAFETY-INVARIANT: the bound check above proves
    // `reload <= 0xFFFF`, so the u16 conversion is infallible. We use
    // `unwrap_or` rather than `expect` to satisfy the "no expect in
    // production paths" rule without conditionally panicking on a
    // statically-impossible branch.
    Ok(u16::try_from(reload).unwrap_or(u16::MAX))
}

// --- Calibration driver ---------------------------------------------

/// Drive a full PIT-channel-2 calibration window and program the LAPIC
/// timer for the requested periodic period.
///
/// The caller passes:
///
/// * `lapic` — handle to a LAPIC already software-enabled per
///   `Lapic::software_enable`.
/// * `pit` — implementation of [`PortIo`] for the four PIT-relevant
///   ports.
/// * `calibration_window_us` — width of the busy-wait calibration
///   pulse on PIT channel 2 (typical value: 10 000 µs = 10 ms; long
///   enough for a usable sample, short enough to be one PIT reload).
/// * `target_period_us` — desired periodic tick period for the
///   scheduler (typical value: 1 000 µs = 1 ms).
///
/// # Errors
///
/// Returns [`CalibrationError`] if the PIT reload would not fit in
/// 16 bits, the PIT could not time the window ([`PitError`]), or the LAPIC
/// counter or the TSC showed no progress during it.
pub fn calibrate<L: LapicMmio, P: PortIo, T: TscReader>(
    lapic: &mut Lapic<L>,
    pit: &mut P,
    tsc: &mut T,
    calibration_window_us: u32,
    target_period_us: u32,
) -> Result<Calibration, CalibrationError> {
    let reload = compute_pit_reload(calibration_window_us)?;

    // Set LAPIC divisor.
    lapic
        .mmio_mut()
        .write(lapic_reg::TIMER_DIVIDE_CONFIG, LAPIC_TIMER_DIVIDE_16_RAW);
    // Mask the LVT and select one-shot mode for the calibration pass.
    let lvt_masked_oneshot = (1u32 << 16) | timer_mode::ONE_SHOT;
    lapic
        .mmio_mut()
        .write(lapic_reg::TIMER_LVT, lvt_masked_oneshot);

    arm_channel_2(pit, reload);

    // Start the LAPIC counter at its maximum value so we can measure
    // how many ticks pass during the PIT pulse.
    lapic
        .mmio_mut()
        .write(lapic_reg::TIMER_INITIAL_COUNT, u32::MAX);
    let tsc_start = tsc.read();
    let window = await_window(pit, reload);
    let tsc_end = tsc.read();

    // Stop the LAPIC counter by writing 0 to initial-count (SDM
    // §11.5.4: writing 0 to ICR halts the timer).
    let current = lapic.mmio_mut().read(lapic_reg::TIMER_CURRENT_COUNT);
    lapic.mmio_mut().write(lapic_reg::TIMER_INITIAL_COUNT, 0);

    window?;
    confirm_present(pit)?;
    if current == u32::MAX {
        return Err(CalibrationError::NoLapicTickDetected);
    }
    let ticks_per_second = per_window(u64::from(u32::MAX - current), reload);

    let initial_count = compute_initial_count(ticks_per_second, target_period_us)?;

    // TSC sample across the same PIT window. `tsc_end` is observed
    // after `tsc_start` was sampled, so a monotonically-non-decreasing
    // TSC guarantees `tsc_end >= tsc_start`; we use `saturating_sub` to
    // be defensive against an arch port that ever wires up a
    // non-monotonic mock without violating the calibration contract.
    let tsc_observed = tsc_end.saturating_sub(tsc_start);
    if tsc_observed == 0 {
        return Err(CalibrationError::NoTscTickDetected);
    }
    let tsc_per_second = per_window(tsc_observed, reload);

    Ok(Calibration {
        ticks_per_second,
        initial_count,
        period_micros: target_period_us,
        tsc_per_second,
    })
}

/// `ticks` counted across a window of `reload` PIT ticks, per second: the
/// window the PIT actually ran, never the period it was asked for, which a
/// whole number of ticks only approximates.
fn per_window(ticks: u64, reload: u16) -> u64 {
    ticks.saturating_mul(PIT_FREQUENCY_HZ) / u64::from(reload)
}

/// Arms PIT channel 2 one-shot for `reload` ticks, gated on with the speaker
/// it drives left off.
fn arm_channel_2<P: PortIo>(pit: &mut P, reload: u16) {
    let control = pit.inb(PORT_B);
    pit.outb(
        PORT_B,
        (control & !(CHANNEL_2_GATE | SPEAKER_ON)) | CHANNEL_2_GATE,
    );
    pit.outb(PIT_COMMAND, CHANNEL_2_ONE_SHOT);
    let [low, high] = reload.to_le_bytes();
    pit.outb(PIT_CHANNEL_2, low);
    pit.outb(PIT_CHANNEL_2, high);
}

fn channel_2_count<P: PortIo>(pit: &mut P) -> u16 {
    pit.outb(PIT_COMMAND, LATCH_CHANNEL_2);
    let low = pit.inb(PIT_CHANNEL_2);
    let high = pit.inb(PIT_CHANNEL_2);
    u16::from_le_bytes([low, high])
}

/// Waits out a window [`arm_channel_2`] armed for `reload` ticks: until
/// channel 2's output rises as its count runs out, for as long as the count
/// is seen to move. Its bound is the PIT's own progress, so the wait is the
/// same however long a port read takes.
fn await_window<P: PortIo>(pit: &mut P, reload: u16) -> Result<(), PitError> {
    let limit = u32::from(reload) + COUNT_RANGE;
    let mut last = channel_2_count(pit);
    let mut ran: u32 = 0;
    let mut unchanged = 0;
    loop {
        if (0..OUTPUT_READS_PER_SAMPLE).any(|_| pit.inb(PORT_B) & CHANNEL_2_OUTPUT != 0) {
            return Ok(());
        }
        // Those reads followed the last sample, so a count it showed run
        // past the window is one whose output never rose.
        if ran > limit {
            return Err(PitError::OutputOutOfStep);
        }
        let count = channel_2_count(pit);
        let step = last.wrapping_sub(count);
        last = count;
        ran = ran.saturating_add(u32::from(step));
        if step != 0 {
            unchanged = 0;
        } else {
            unchanged += 1;
            if unchanged == STOPPED_SAMPLES {
                return Err(PitError::Stopped);
            }
        }
    }
}

/// Whether an 8254 is what answered: port `0x61` holds the gate and speaker
/// bits it was given, and channel 2 reports the mode it was programmed with.
/// Ports nothing answers at read all ones, an output that is always high, so
/// a window they end is no window at all. Asked after the window, so it
/// costs the measurement nothing.
fn confirm_present<P: PortIo>(pit: &mut P) -> Result<(), PitError> {
    let gated = pit.inb(PORT_B) & (CHANNEL_2_GATE | SPEAKER_ON) == CHANNEL_2_GATE;
    pit.outb(PIT_COMMAND, READ_BACK_STATUS_2);
    let programmed =
        pit.inb(PIT_CHANNEL_2) & STATUS_PROGRAMMING == CHANNEL_2_ONE_SHOT & STATUS_PROGRAMMING;
    if gated && programmed {
        Ok(())
    } else {
        Err(PitError::Absent)
    }
}

/// Spins on PIT channel 2 for at least `us` microseconds, a window of at most
/// its whole count at a time.
///
/// # Errors
///
/// The [`PitError`] of the window that could not be timed.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
pub(crate) fn pit_delay<P: PortIo>(pit: &mut P, us: u32) -> Result<(), PitError> {
    let mut left = (u64::from(us) * PIT_FREQUENCY_HZ).div_ceil(1_000_000);
    while left > 0 {
        let reload = u16::try_from(left).unwrap_or(u16::MAX);
        arm_channel_2(pit, reload);
        await_window(pit, reload)?;
        confirm_present(pit)?;
        left -= u64::from(reload);
    }
    Ok(())
}

/// Program the LAPIC timer in **one-shot** mode and leave it disarmed.
///
/// Sets the divide configuration and the LVT to one-shot delivery on
/// `vector` (the divisor and mode persist across one-shot fires, so the
/// later `crate::preempt::arm_oneshot` only has to rewrite the
/// initial-count), and writes an initial-count of `0` to halt the timer
/// (SDM §11.5.4). TAIRiX is tickless: the CPU's one-shot
/// (`crate::preempt::ONE_SHOTS`) arms the timer to the earlier of a quantum
/// ([`Calibration::quantum_tsc`], rebased onto the LAPIC count as it is
/// armed) and a pending wakeup, and disarms it when owed neither — there is
/// no periodic auto-reload.
///
/// `vector` is the CPU interrupt vector the timer LVT fires on.
pub fn program_oneshot_disarmed<L: LapicMmio>(lapic: &mut Lapic<L>, vector: u8) {
    lapic
        .mmio_mut()
        .write(lapic_reg::TIMER_DIVIDE_CONFIG, LAPIC_TIMER_DIVIDE_16_RAW);
    let lvt = u32::from(vector) | timer_mode::ONE_SHOT;
    lapic.mmio_mut().write(lapic_reg::TIMER_LVT, lvt);
    // Initial-count 0 halts the timer: it stays disarmed until the
    // scheduler arms a one-shot quantum.
    lapic.mmio_mut().write(lapic_reg::TIMER_INITIAL_COUNT, 0);
}

// --- Production PIT impl --------------------------------------------

/// Polled PIT I/O implementation using x86 `in` / `out`. Only available
/// on `target_os = "none"`.
#[cfg(any(target_os = "none", doc))]
#[derive(Debug, Default)]
pub struct PolledPit;

#[cfg(any(target_os = "none", doc))]
impl PortIo for PolledPit {
    fn inb(&mut self, port: u16) -> u8 {
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        {
            // SAFETY: `in` touches no memory and clobbers nothing outside
            // `al`; a port nothing answers at reads all ones, which the
            // PIT window refuses.
            unsafe {
                let value: u8;
                core::arch::asm!(
                    "in al, dx",
                    in("dx") port,
                    out("al") value,
                    options(nomem, nostack, preserves_flags),
                );
                value
            }
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
        {
            // A host build has no port I/O space, and never reaches the
            // production backend — `calibrate`'s tests drive a mock.
            let _ = port;
            0
        }
    }
    fn outb(&mut self, port: u16, value: u8) {
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        {
            // SAFETY: as for `inb`; writes to channel 2 / port 0x61
            // only affect the speaker gate and the timer pulse we own.
            unsafe {
                core::arch::asm!(
                    "out dx, al",
                    in("dx") port,
                    in("al") value,
                    options(nomem, nostack, preserves_flags),
                );
            }
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
        {
            // See `inb`: no port I/O space on a host, and unreached.
            let _ = (port, value);
        }
    }
}

// --- Tests -----------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use crate::apic::tests_support::MockLapicMmio;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::vec::Vec;
    use tairix_abi::time::NANOS_PER_SEC_U64;

    /// What is wrong with a modelled PIT.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        /// Its clock is gated: the count never moves.
        Stopped,
        /// Port `0x61` never shows the output rise.
        OutputUnwired,
        /// Nothing answers at any of the ports: every read is all ones.
        Absent,
        /// Port `0x61` answers, but nothing at channel 2, whose output floats
        /// high.
        ChannelAbsent,
    }

    /// PIT channel 2 as an 8254 counts in mode 0, on a clock every port
    /// access moves on by `ns_per_access`, as a machine that times its guest
    /// by the instructions it runs does.
    struct Pit8254 {
        clock: Rc<Cell<u64>>,
        ns_per_access: u64,
        /// How long after its reload is written the count loads.
        load_ns: u64,
        /// What the count reads before a reload loads.
        stale: u16,
        fault: Fault,
        /// One stall of the clock: the access it comes at, and its length.
        stall: Option<(u64, u64)>,
        accesses: u64,
        port_b: u8,
        outs: Vec<(u16, u8)>,
        programming: u8,
        low: Option<u8>,
        armed: Option<(u16, u64)>,
        latched: Vec<u8>,
    }

    impl Pit8254 {
        fn new(clock: &Rc<Cell<u64>>, ns_per_access: u64) -> Self {
            Self {
                clock: Rc::clone(clock),
                ns_per_access,
                load_ns: 0,
                stale: 0x1234,
                fault: Fault::None,
                stall: None,
                accesses: 0,
                port_b: 0,
                outs: Vec::new(),
                programming: 0,
                low: None,
                armed: None,
                latched: Vec::new(),
            }
        }

        fn access(&mut self) -> u64 {
            self.accesses += 1;
            let stalled = match self.stall {
                Some((at, ns)) if at == self.accesses => ns,
                _ => 0,
            };
            let now = self.clock.get() + self.ns_per_access + stalled;
            self.clock.set(now);
            now
        }

        /// The count and the output at `now`.
        fn at(&self, now: u64) -> (u16, bool) {
            let Some((reload, loads)) = self.armed.filter(|&(_, loads)| now >= loads) else {
                return (self.stale, false);
            };
            let ticks = if self.fault != Fault::Stopped && self.port_b & CHANNEL_2_GATE != 0 {
                (now - loads) * PIT_FREQUENCY_HZ / NANOS_PER_SEC_U64
            } else {
                0
            };
            let wrapped =
                u16::try_from(ticks % u64::from(COUNT_RANGE)).expect("within the count's range");
            (reload.wrapping_sub(wrapped), ticks >= u64::from(reload))
        }
    }

    impl PortIo for Pit8254 {
        fn inb(&mut self, port: u16) -> u8 {
            let now = self.access();
            if self.fault == Fault::Absent {
                return 0xFF;
            }
            match port {
                PORT_B => {
                    let (_, out) = self.at(now);
                    let high = match self.fault {
                        Fault::ChannelAbsent => true,
                        Fault::OutputUnwired => false,
                        _ => out,
                    };
                    self.port_b | if high { CHANNEL_2_OUTPUT } else { 0 }
                }
                PIT_CHANNEL_2 if self.fault == Fault::ChannelAbsent => 0xFF,
                PIT_CHANNEL_2 if !self.latched.is_empty() => self.latched.remove(0),
                _ => 0,
            }
        }

        fn outb(&mut self, port: u16, value: u8) {
            let now = self.access();
            self.outs.push((port, value));
            match (port, value) {
                (PORT_B, _) => self.port_b = value & (CHANNEL_2_GATE | SPEAKER_ON),
                (PIT_COMMAND, CHANNEL_2_ONE_SHOT) => {
                    self.stale = self.at(now).0;
                    self.programming = value & STATUS_PROGRAMMING;
                    self.armed = None;
                    self.low = None;
                }
                (PIT_COMMAND, LATCH_CHANNEL_2) if self.latched.is_empty() => {
                    self.latched = self.at(now).0.to_le_bytes().to_vec();
                }
                (PIT_COMMAND, READ_BACK_STATUS_2) => {
                    let out = if self.at(now).1 { 0x80 } else { 0 };
                    self.latched.insert(0, out | self.programming);
                }
                (PIT_CHANNEL_2, byte) => match self.low.take() {
                    None => self.low = Some(byte),
                    Some(low) => {
                        let reload = u16::from_le_bytes([low, byte]);
                        self.armed = Some((reload, now + self.load_ns));
                    }
                },
                _ => {}
            }
        }
    }

    /// A TSC counting `hz` on the PIT model's clock.
    struct ClockTsc {
        clock: Rc<Cell<u64>>,
        hz: u64,
    }

    impl TscReader for ClockTsc {
        fn read(&mut self) -> u64 {
            let ticks =
                u128::from(self.clock.get()) * u128::from(self.hz) / u128::from(NANOS_PER_SEC_U64);
            u64::try_from(ticks).expect("a TSC reading")
        }
    }

    const TSC_HZ: u64 = 3_000_000_000;
    /// The boot's 10 ms window, and its reload.
    const WINDOW_US: u32 = 10_000;
    const RELOAD: u16 = 11_931;
    /// A window short enough that the interpreter steps a nanosecond port
    /// read through it quickly, and long enough for the old poll budget to
    /// run out inside it.
    const SHORT_WINDOW_US: u32 = 100;

    /// A LAPIC whose counter has run `ticks` down.
    fn lapic_after(ticks: u32) -> Lapic<MockLapicMmio> {
        let mut lapic = Lapic::new(MockLapicMmio::default());
        lapic
            .mmio_mut()
            .regs
            .insert(lapic_reg::TIMER_CURRENT_COUNT, u32::MAX - ticks);
        lapic
    }

    /// A window of `window_us` on `pit`, timing a 3 GHz TSC and a LAPIC that
    /// ran 1 000 ticks.
    fn calibrate_on(pit: &mut Pit8254, window_us: u32) -> Result<Calibration, CalibrationError> {
        let mut tsc = ClockTsc {
            clock: Rc::clone(&pit.clock),
            hz: TSC_HZ,
        };
        calibrate(&mut lapic_after(1_000), pit, &mut tsc, window_us, 1_000)
    }

    fn assert_within_ppm(measured: u64, expected: u64, ppm: u64) {
        let error = measured.abs_diff(expected);
        assert!(
            error * 1_000_000 <= expected * ppm,
            "{measured} is not within {ppm} ppm of {expected}"
        );
    }

    #[test]
    fn compute_initial_count_basic_math() {
        // 1 GHz LAPIC ticks, 1 ms period -> 1_000_000 ticks.
        let n = compute_initial_count(1_000_000_000, 1_000).unwrap();
        assert_eq!(n, 1_000_000);
    }

    #[test]
    fn compute_initial_count_saturates_at_u32_max() {
        let n = compute_initial_count(u64::MAX, 1_000_000).unwrap();
        assert_eq!(n, u32::MAX);
    }

    #[test]
    fn compute_initial_count_rejects_zero_period() {
        assert_eq!(
            compute_initial_count(1_000_000_000, 0).err(),
            Some(CalibrationError::PeriodOutOfRange),
        );
    }

    #[test]
    fn compute_pit_reload_round_trip() {
        // 10 ms -> 11_931 ticks (fits in 16 bits).
        assert_eq!(compute_pit_reload(10_000).unwrap(), 11_931);
    }

    #[test]
    fn compute_pit_reload_rejects_too_long() {
        // 60 ms would overflow the 16-bit reload.
        assert_eq!(
            compute_pit_reload(60_000).err(),
            Some(CalibrationError::PeriodOutOfRange),
        );
    }

    #[test]
    fn calibrate_programs_channel_2_and_rates_the_window_it_ran() {
        let mut pit = Pit8254::new(&Rc::default(), 500);
        let cal = calibrate_on(&mut pit, WINDOW_US).unwrap();
        // Gated on with the speaker off, one-shot, the reload low byte first.
        assert_eq!(
            pit.outs[..4],
            [
                (PORT_B, CHANNEL_2_GATE),
                (PIT_COMMAND, CHANNEL_2_ONE_SHOT),
                (PIT_CHANNEL_2, 0x9B),
                (PIT_CHANNEL_2, 0x2E),
            ]
        );
        // Over the 11 931 ticks the PIT ran, not the 10 ms asked for.
        assert_eq!(
            cal.ticks_per_second,
            1_000 * PIT_FREQUENCY_HZ / u64::from(RELOAD)
        );
        assert_eq!(cal.initial_count, 100);
        assert_eq!(cal.period_micros, 1_000);
        assert_within_ppm(cal.tsc_per_second, TSC_HZ, 250);
    }

    /// The runner's failure: a machine that times its guest by its
    /// instructions gives a port read a nanosecond, and the window must still
    /// be waited out.
    #[test]
    fn calibrate_waits_out_the_window_however_little_time_a_port_read_takes() {
        let mut pit = Pit8254::new(&Rc::default(), 1);
        let cal = calibrate_on(&mut pit, SHORT_WINDOW_US).expect("the window, waited out");
        assert_within_ppm(cal.tsc_per_second, TSC_HZ, 50);
    }

    #[test]
    fn calibrate_rates_the_window_where_a_port_read_is_slow() {
        let mut pit = Pit8254::new(&Rc::default(), 2_000);
        let cal = calibrate_on(&mut pit, WINDOW_US).expect("the window");
        assert_within_ppm(cal.tsc_per_second, TSC_HZ, 1_000);
    }

    /// A first sample can come before the count loads, reading what it held.
    #[test]
    fn calibrate_takes_a_first_sample_from_before_the_count_loaded() {
        for stale in [0, 1, RELOAD, 0x8000, u16::MAX] {
            let mut pit = Pit8254::new(&Rc::default(), 10);
            pit.load_ns = 838;
            pit.stale = stale;
            calibrate_on(&mut pit, SHORT_WINDOW_US)
                .unwrap_or_else(|error| panic!("{stale:#x}: {error:?}"));
        }
    }

    /// A host that takes the CPU away mid-window, as a loaded one running an
    /// emulator does, stretches the measurement but refuses nothing: not
    /// before the first sample, inside it, nor among the output's reads.
    #[test]
    fn calibrate_rides_out_a_long_stall_between_two_port_reads() {
        for at in [6, 7, 9, 100] {
            let mut pit = Pit8254::new(&Rc::default(), 10);
            pit.stall = Some((at, 60_000_000));
            calibrate_on(&mut pit, WINDOW_US)
                .unwrap_or_else(|error| panic!("a stall at access {at}: {error:?}"));
        }
    }

    /// Firmware can gate the PIT's clock: the window then fails closed, its
    /// LAPIC counter stopped, after a bounded wait rather than for ever.
    #[test]
    fn calibrate_fails_closed_on_a_pit_that_never_counts() {
        let mut pit = Pit8254::new(&Rc::default(), 1);
        pit.fault = Fault::Stopped;
        let mut lapic = lapic_after(1_000);
        let mut tsc = ClockTsc {
            clock: Rc::clone(&pit.clock),
            hz: TSC_HZ,
        };
        assert_eq!(
            calibrate(&mut lapic, &mut pit, &mut tsc, 10_000, 1_000).err(),
            Some(CalibrationError::Pit(PitError::Stopped)),
        );
        // Arming, the first sample, then each unchanged one after its reads.
        let per_sample = u64::from(OUTPUT_READS_PER_SAMPLE) + 3;
        assert_eq!(
            pit.accesses,
            5 + 3 + u64::from(STOPPED_SAMPLES) * per_sample
        );
        assert_eq!(
            lapic.mmio_mut().regs.get(&lapic_reg::TIMER_INITIAL_COUNT),
            Some(&0)
        );
    }

    /// Ports nothing answers at read all ones, an output high from the
    /// start; the window they end is refused, never rated.
    #[test]
    fn calibrate_refuses_ports_no_pit_answers_at() {
        let mut nothing = Pit8254::new(&Rc::default(), 1);
        nothing.fault = Fault::Absent;
        assert_eq!(
            calibrate_on(&mut nothing, WINDOW_US).err(),
            Some(CalibrationError::Pit(PitError::Absent))
        );
        let mut no_channel = Pit8254::new(&Rc::default(), 1);
        no_channel.fault = Fault::ChannelAbsent;
        assert_eq!(
            calibrate_on(&mut no_channel, WINDOW_US).err(),
            Some(CalibrationError::Pit(PitError::Absent))
        );
    }

    /// A count that runs while port 0x61 never shows the output rise is
    /// given up once it has run past the window, not waited on for ever.
    #[test]
    fn calibrate_fails_closed_on_an_output_that_never_rises() {
        let mut pit = Pit8254::new(&Rc::default(), 1_000);
        pit.fault = Fault::OutputUnwired;
        assert_eq!(
            calibrate_on(&mut pit, WINDOW_US).err(),
            Some(CalibrationError::Pit(PitError::OutputOutOfStep))
        );
        // Past the window and one range of the count, by under a sample's
        // stride and its reads.
        let ran = pit.clock.get() * PIT_FREQUENCY_HZ / NANOS_PER_SEC_U64;
        let limit = u64::from(RELOAD) + u64::from(COUNT_RANGE);
        assert!((limit..limit + 200).contains(&ran), "{ran} ticks");
    }

    #[test]
    fn calibrate_detects_no_lapic_progress() {
        let mut pit = Pit8254::new(&Rc::default(), 500);
        let mut tsc = ClockTsc {
            clock: Rc::clone(&pit.clock),
            hz: TSC_HZ,
        };
        assert_eq!(
            calibrate(&mut lapic_after(0), &mut pit, &mut tsc, 10_000, 1_000).err(),
            Some(CalibrationError::NoLapicTickDetected),
        );
    }

    #[test]
    fn calibrate_detects_a_tsc_that_never_advances() {
        let mut pit = Pit8254::new(&Rc::default(), 500);
        let mut tsc = ClockTsc {
            clock: Rc::clone(&pit.clock),
            hz: 0,
        };
        assert_eq!(
            calibrate(&mut lapic_after(1_000), &mut pit, &mut tsc, 10_000, 1_000).err(),
            Some(CalibrationError::NoTscTickDetected),
        );
    }

    /// A boot record names the check that refused calibration, so its log
    /// says which one, never just that one did.
    #[test]
    fn every_calibration_refusal_has_its_own_cause() {
        let causes = [
            CalibrationError::PeriodOutOfRange,
            CalibrationError::NoLapicTickDetected,
            CalibrationError::Pit(PitError::Absent),
            CalibrationError::Pit(PitError::Stopped),
            CalibrationError::Pit(PitError::OutputOutOfStep),
            CalibrationError::NoTscTickDetected,
        ]
        .map(CalibrationError::as_str);
        for (seen, cause) in causes.iter().enumerate() {
            assert!(cause.starts_with("timer_calibration_"), "{cause}");
            assert!(!causes[..seen].contains(cause), "{cause} twice");
        }
    }

    /// A delay lasts at least its span, in windows of at most the whole
    /// count; none is no window at all.
    #[test]
    fn a_pit_delay_lasts_at_least_its_span() {
        for us in [0, 1, 200, 10_000, 54_925, 54_926, 120_000] {
            let mut pit = Pit8254::new(&Rc::default(), 5_000);
            pit_delay(&mut pit, us).unwrap();
            assert!(
                pit.clock.get() >= u64::from(us) * 1_000,
                "{us} µs took {} ns",
                pit.clock.get()
            );
            let windows = pit
                .outs
                .iter()
                .filter(|&&out| out == (PIT_COMMAND, CHANNEL_2_ONE_SHOT))
                .count();
            let ticks = (u64::from(us) * PIT_FREQUENCY_HZ).div_ceil(1_000_000);
            assert_eq!(
                u64::try_from(windows).unwrap(),
                ticks.div_ceil(u64::from(u16::MAX)),
                "{us} µs"
            );
        }
    }

    #[test]
    fn a_pit_delay_fails_closed_where_the_pit_cannot_time_it() {
        let mut stopped = Pit8254::new(&Rc::default(), 10);
        stopped.fault = Fault::Stopped;
        assert_eq!(pit_delay(&mut stopped, 10_000), Err(PitError::Stopped));
        let mut absent = Pit8254::new(&Rc::default(), 10);
        absent.fault = Fault::Absent;
        assert_eq!(pit_delay(&mut absent, 10_000), Err(PitError::Absent));
    }

    #[test]
    fn a_quantum_is_rebased_from_lapic_ticks_onto_the_tsc() {
        // 100 LAPIC ticks at 100 kHz is 1 ms, which a 3 GHz TSC counts 3e6 times.
        let cal = Calibration {
            ticks_per_second: 100_000,
            initial_count: 100,
            period_micros: 1_000,
            tsc_per_second: 3_000_000_000,
        };
        assert_eq!(cal.quantum_tsc(), 3_000_000);

        let uncalibrated = Calibration {
            ticks_per_second: 0,
            ..cal
        };
        assert_eq!(
            uncalibrated.quantum_tsc(),
            0,
            "an unknown rate is no quantum"
        );

        let saturating = Calibration {
            ticks_per_second: 1,
            initial_count: u32::MAX,
            tsc_per_second: u64::MAX,
            ..cal
        };
        assert_eq!(saturating.quantum_tsc(), u64::MAX);
    }

    #[test]
    fn program_oneshot_disarmed_writes_expected_sequence() {
        let mut lapic = Lapic::new(MockLapicMmio::default());
        program_oneshot_disarmed(&mut lapic, 0x40);
        let w = &lapic.mmio_mut().writes;
        // Three writes: divide, LVT (one-shot), initial-count 0 (disarmed).
        assert_eq!(w[0].0, lapic_reg::TIMER_DIVIDE_CONFIG);
        assert_eq!(w[0].1, LAPIC_TIMER_DIVIDE_16_RAW);
        assert_eq!(w[1].0, lapic_reg::TIMER_LVT);
        assert_eq!(w[1].1, 0x40 | timer_mode::ONE_SHOT);
        assert_eq!(w[2].0, lapic_reg::TIMER_INITIAL_COUNT);
        assert_eq!(w[2].1, 0, "timer must be left disarmed (initial-count 0)");
    }
}
