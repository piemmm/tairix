//! LAPIC-timer-driven preemption (Stage 3a (c5)).
//!
//! This module owns the per-CPU preemption surface on x86_64:
//!
//! * The IDT vectors the timer LVT fires on ([`TIMER_VECTOR`]) and the
//!   reschedule IPI is delivered on ([`RESCHEDULE_VECTOR`]).
//! * Their ISR stubs, emitted by [`crate::define_isr`], and the Rust
//!   dispatchers they trampoline into.
//! * A per-CPU init helper (`init_local_preempt`) that installs both ISRs
//!   into the per-CPU IDT and leaves the LAPIC timer one-shot disarmed.
//!
//! The dispatcher, the ISR stub emitted by [`crate::define_isr`], and
//! `init_local_preempt` are gated to `target_os = "none"` because
//! they reach for LAPIC MMIO and naked-asm; rustdoc on the host
//! target therefore does not see them. The bare-metal documentation
//! lives next to those items in the source.
//!
//! The kernel-side preemption logic lives in
//! `kernel/sched::Scheduler::on_timer_tick`; this module merely wires
//! the x86_64 hardware into the architecture-neutral surface. The
//! split keeps (no interface creep) honest — the
//! arch port owns timer state, the scheduler owns the run-queue
//! mutation that follows from a tick.
//!
//! # LAPIC-timer-calibration policy
//!
//! The PIT that [`crate::apic_timer::calibrate`] times against is one
//! global device, so the BSP calibrates once and every CPU arms by that
//! result: `init_local_preempt` publishes its rates on the first CPU and
//! refuses a later one calibrated otherwise, since one deadline would
//! otherwise fire at different instants on different CPUs.

#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
use core::num::NonZeroU64;

// Bare-metal-only imports — host builds carry neither
// `init_local_preempt` nor the timer dispatcher (the static callback
// storage and ISR stub are gated to the freestanding target).
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
use crate::apic::{Lapic, LapicMmio};
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
use crate::apic_timer;
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
use crate::apic_timer::Calibration;
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
use crate::interrupts::{InterruptStackFrame, SavedRegs};
use tairix_arch_api::wakeup::PortOneShots;
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
use tairix_arch_api::{CounterRate, Ratio};
use tairix_sync::FnCell;

/// IDT vector the LAPIC timer fires on.
///
/// `0x20` is the first user-defined vector — vectors `0x00..=0x1F`
/// are reserved for architectural exceptions (Intel SDM Vol 3A
/// §6.3.1). The constant is `pub` so the integration test can
/// cross-check the IDT slot it observes.
pub const TIMER_VECTOR: u8 = 0x20;

/// IDT vector the reschedule IPI is delivered on.
///
/// Its own vector rather than the timer's, so a delivered IPI runs the IPI
/// callback and not the tick path: a directed reschedule is a decision its
/// sender has taken, which a lone task must not swallow as a tick it has no
/// competitor for.
pub const RESCHEDULE_VECTOR: u8 = 0x22;

// --- Callback storage ----------------------------------------------

/// The Rust callback the timer ISR forwards each tick to.
///
/// Stored as an `Option<extern "C" fn(u32)>` packed into a `usize`
/// (the architectural size of a function pointer) so the ISR can
/// swap it in/out with `Relaxed` atomics — the callback table is set
/// up *before* any timer fires and never mutated again in normal
/// operation.
static TIMER_CALLBACK_FN: FnCell<extern "C" fn(u32)> = FnCell::empty();

/// The callback the reschedule-IPI ISR forwards each delivered IPI to,
/// installed before any IPI can be delivered.
static IPI_CALLBACK_FN: FnCell<extern "C" fn(u32)> = FnCell::empty();

/// The preemption callback the timer ISR forwards each tick **taken from
/// ring 3** to, packed into a `usize`. Installed by the binary before the
/// timer is armed; absent (`0`) the tick is pure accounting and nothing is
/// preempted, so an image that arms the timer without wiring preemption
/// simply keeps cooperative scheduling (fail-safe).
///
/// This is the x86_64 sibling of the aarch64/riscv64 `PREEMPT_CALLBACK_FN`
/// (the same shape over the Arch HAL): the involuntary
/// analogue of the cooperative reschedule the `syscall` path drives. A
/// timer interrupt taken while ring 3 was running is delivered through the
/// IDT interrupt gate onto the interrupted task's own kernel stack (the
/// `TSS.RSP0` the resume hook repoints per task), so the installed callback
/// can suspend that task back to the scheduler exactly as
/// `reschedule_current` does for a `yield` syscall.
///
/// The callback runs **after** the LAPIC EOI (so the in-service bit is
/// released before the context switch strands it) and **only** for a tick
/// taken from ring 3 — a tick taken in ring 0 never preempts (the kernel is
/// non-preemptible watch-out: a half-completed kernel
/// critical section must never be switched away from). In production the
/// kernel runs with `RFLAGS.IF == 0`, so a maskable timer IRQ is *taken*
/// only while ring 3 runs (which `crate::userentry` enters with `IF` set);
/// the explicit ring gate is defence-in-depth so a future in-kernel `sti`
/// can never accidentally preempt the kernel.
static PREEMPT_CALLBACK_FN: FnCell<extern "C" fn(u32)> = FnCell::empty();

/// The rates the one-shot combiner reasons by. The free-running TSC is its
/// absolute clock (the LAPIC counter restarts on each arm), so a deadline in
/// monotonic nanoseconds becomes a TSC reading, and a TSC span the LAPIC
/// count it is armed to.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rates {
    tsc: CounterRate,
    tsc_to_lapic: Ratio,
}

#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
impl Rates {
    /// `calibration`'s rates, or `None` where it measured no tick of either.
    fn of(calibration: Calibration) -> Option<Self> {
        let tsc_hz = NonZeroU64::new(calibration.tsc_per_second)?;
        (calibration.ticks_per_second != 0).then(|| Self {
            tsc: CounterRate::new(tsc_hz.get()),
            tsc_to_lapic: Ratio::new(calibration.ticks_per_second, tsc_hz),
        })
    }
}

/// The rates every CPU's one-shot runs on, published by the first
/// [`init_local_preempt`]; the combiner arms nothing before them.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
static RATES: tairix_sync::once::OnceCell<Rates> = tairix_sync::once::OnceCell::new();

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
fn rates() -> Option<&'static Rates> {
    RATES.get().ok().flatten()
}

tairix_sync::global! {
    /// Each CPU's one-shot, indexed by its dense id: its quantum in TSC ticks
    /// and its deadlines as absolute TSC ticks, armed through this port's
    /// LAPIC timer.
    pub static ONE_SHOTS: PortOneShots = PortOneShots::new(arm);
}

/// Install the per-CPU timer callback.
///
/// The callback is invoked from the timer ISR on every tick with the
/// calling CPU's `tairix_arch_api::CpuId` (the LAPIC ID as
/// determined by the `id` register read at install time of the BSP's
/// scheduler, mapped to a dense `CpuId` by the binary; the callback
/// receives the `CpuId` directly because the ISR cannot afford to
/// re-derive it on every tick).
///
/// Called exactly once during BSP boot; subsequent calls overwrite
/// the slot atomically and are documented as "test-helper only" — the
/// production binary installs its scheduler-tick callback before any
/// AP comes up.
///
/// Storing a `fn` (not a closure) keeps the callback safe to invoke
/// from interrupt context: there is no captured environment that
/// could be `Drop`-ped while the ISR is mid-flight.
pub fn set_timer_callback(cb: extern "C" fn(u32)) {
    // `fn` pointers are `usize`-sized, so `as usize` is lossless.
    TIMER_CALLBACK_FN.install(cb);
}

/// Read the currently-installed timer callback, if any.
/// Test/diagnostic observer.
#[must_use]
pub fn timer_callback() -> Option<extern "C" fn(u32)> {
    TIMER_CALLBACK_FN.load()
}

/// Install the callback the reschedule-IPI ISR forwards each delivered IPI
/// to. A `fn`, not a closure, so there is no captured environment to drop
/// mid-flight.
pub fn set_ipi_callback(cb: extern "C" fn(u32)) {
    IPI_CALLBACK_FN.install(cb);
}

/// Read the currently-installed IPI callback, if any. Test/diagnostic
/// observer.
#[must_use]
pub fn ipi_callback() -> Option<extern "C" fn(u32)> {
    IPI_CALLBACK_FN.load()
}

/// Install the per-CPU ring-3-preemption callback the timer ISR forwards
/// each tick taken from ring 3 to (the private `PREEMPT_CALLBACK_FN`
/// slot).
///
/// The binary installs the callback (which suspends the running user task
/// back to the scheduler via `reschedule_current`) before arming the
/// timer. Storing a `fn` (not a closure) keeps it safe to invoke from
/// interrupt context: there is no captured environment that could be
/// `Drop`-ped while the ISR is mid-flight.
pub fn set_preempt_callback(cb: extern "C" fn(u32)) {
    PREEMPT_CALLBACK_FN.install(cb);
}

/// Read the currently-installed ring-3-preemption callback, if any.
/// Test/diagnostic observer.
#[must_use]
pub fn preempt_callback() -> Option<extern "C" fn(u32)> {
    PREEMPT_CALLBACK_FN.load()
}

/// `true` iff the code-segment selector `cs` of an interrupted context
/// has requestor privilege level (RPL, the low two bits) 3 — i.e. the
/// interrupt was taken from ring 3 (user mode).
///
/// The CPU pushes the full ring-3 `CS` (RPL 3) on a privilege-raising
/// interrupt and the kernel `CS` (RPL 0) on a ring-0 interrupt, so the RPL
/// is the authoritative origin (Intel SDM Vol 3A §6.12.1). Pure and
/// host-testable; the freestanding dispatcher reads `cs` from the saved
/// [`crate::interrupts::InterruptStackFrame`] and consults this.
#[must_use]
pub const fn cs_is_ring3(cs: u64) -> bool {
    (cs & 0b11) == 3
}

// --- Per-CPU ID hook ------------------------------------------------

/// The dense id of the CPU whose APIC id is `lapic_id`, or [`u32::MAX`] for
/// one the published [`crate::cpumap::ApicMap`] does not hold: no CPU, or
/// any before the arch handle publishes the map.
#[must_use]
pub fn cpu_id_for_lapic(lapic_id: u32) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        crate::cpumap::published()
            .and_then(|map| map.cpu_of(lapic_id))
            .unwrap_or(u32::MAX)
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = lapic_id;
        u32::MAX
    }
}

// --- Timer dispatcher (called from the ISR stub) -------------------

/// Rust trampoline called by the timer ISR stub emitted via
/// `define_isr!`.
///
/// `regs` is the [`SavedRegs`] block the stub pushed; the dispatcher reads
/// the CPU-pushed [`InterruptStackFrame`] that sits immediately above it to
/// recover the interrupted context's `CS`, which decides whether the tick
/// preempts (ring 3) or merely accounts (ring 0).
///
/// Steps (in order):
///
/// 1. Read the dense `CpuId` from this CPU's GS block.
/// 2. Invoke the installed tick callback (if any) with that `CpuId`.
/// 3. Write `0` to the LAPIC EOI register, releasing the in-service bit
///    for the timer vector so the next tick can be delivered — done
///    **before** any preemptive context switch so the switch cannot strand
///    the in-service bit while another task runs.
/// 4. If the tick was taken from **ring 3** and a ring-3-preemption
///    callback is installed, invoke it (it suspends the running user task
///    back to the scheduler).
///
/// A tick taken in ring 0 never preempts: the kernel is non-preemptible. The callback runs with interrupts disabled (the CPU
/// clears `IF` on interrupt-gate delivery), so the dispatcher is
/// non-re-entrant by construction.
///
/// # Safety
///
/// Only callable from the ISR stub, with `regs` the live saved-regs block
/// at the current `%rsp`. Invoking it from arbitrary Rust is undefined
/// behaviour: the EOI write assumes the LAPIC's in-service bit is set, and
/// the `InterruptStackFrame` read assumes the CPU-pushed frame sits above
/// `regs`.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[no_mangle]
unsafe extern "C" fn tairix_arch_x86_64_timer_dispatch(regs: *mut SavedRegs) {
    let cpu_id = crate::percpu::current_cpu();

    // A ring-3 tick re-arms a fresh quantum through the preempt callback's
    // reschedule below.
    if ONE_SHOTS.fire(cpu_id, crate::tsc::read_tsc()) {
        if let Some(cb) = TIMER_CALLBACK_FN.load() {
            cb(cpu_id);
        }
    }

    // Before the preemptive switch below, so the in-service bit is released
    // and a later resumed task can be preempted again.
    crate::apic::local_eoi();

    // SAFETY: `regs` is the live saved-regs block the stub passed at the
    // current `%rsp`, and `define_isr!` stubs push nothing else before it.
    unsafe { preempt_ring3_above(regs, cpu_id) };
}

/// The reschedule-IPI ISR's Rust half: a stop request parks this CPU for
/// good; otherwise the IPI callback runs and a ring-3 task owing the
/// reschedule is preempted.
///
/// # Safety
///
/// Only callable from its ISR stub, with `regs` the live saved-regs block at
/// the current `%rsp`.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[no_mangle]
unsafe extern "C" fn tairix_arch_x86_64_reschedule_dispatch(regs: *mut SavedRegs) {
    let cpu_id = crate::percpu::current_cpu();
    // Two callers stop peers: the pre-boot Supervisor's whole-RAM takeover and
    // a fatal kernel report. The machine does not resume either way, so the
    // CPU leaves the APIC clean, acknowledges, and never returns. The stop
    // coordinator comes with `sched-arch`; a consumer without it has no peers.
    #[cfg(feature = "sched-arch")]
    if tairix_arch_api::quiesce_stop_requested(cpu_id) {
        crate::apic::local_eoi();
        tairix_arch_api::quiesce_acknowledge(cpu_id);
        crate::kernel_arch::halt();
    }
    if let Some(cb) = IPI_CALLBACK_FN.load() {
        cb(cpu_id);
    }
    crate::apic::local_eoi();
    // SAFETY: as `tairix_arch_x86_64_timer_dispatch`'s.
    unsafe { preempt_ring3_above(regs, cpu_id) };
}

/// [`preempt_ring3_if_pending`] for a `define_isr!` stub, whose CPU-pushed
/// interrupt frame sits immediately above the saved registers. Called after
/// the EOI, so the in-service bit is released before any context switch.
///
/// # Safety
///
/// `regs` must be the live saved-regs block a `define_isr!` stub passed.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
unsafe fn preempt_ring3_above(regs: *mut SavedRegs, cpu_id: u32) {
    let frame = (regs as usize + core::mem::size_of::<SavedRegs>()) as *const InterruptStackFrame;
    // SAFETY: the caller passed a `define_isr!` stub's block, so `frame` is
    // the live CPU-pushed frame.
    unsafe { preempt_ring3_if_pending(frame, cpu_id) };
}

/// Drive the installed ring-3 preemption callback iff the interrupted
/// context was ring 3.
///
/// The single "check `need_resched` on interrupt-return-to-ring-3" site,
/// shared by the LAPIC-timer ISR (a quantum expiry), the reschedule-IPI ISR
/// and the external-IRQ ISR (a device interrupt that woke a
/// higher-priority task), so the logic lives in exactly one place. The
/// installed callback (`tairix_kernel_core::on_user_preempt_point`) self-gates
/// on the per-CPU need-resched latch, so an interrupt that woke nothing returns
/// straight to ring 3 with no context switch. A tick taken in ring 0 never
/// preempts — the kernel is non-preemptible — and its reschedule is
/// latched and honoured at the interrupted syscall's completion; an absent
/// callback keeps the system cooperative (fail-safe).
///
/// # Safety
///
/// Must be called from an ISR **after** the LAPIC EOI write, with `frame`
/// pointing at the CPU-pushed [`InterruptStackFrame`] for the interrupted
/// context (whichever stack offset the calling stub placed it at — the
/// timer stub places it immediately above [`SavedRegs`], the external-IRQ
/// stub one qword higher because it also pushed the vector). `cpu_id` is
/// the running CPU's dense id.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub(crate) unsafe fn preempt_ring3_if_pending(frame: *const InterruptStackFrame, cpu_id: u32) {
    let Some(cb) = PREEMPT_CALLBACK_FN.load() else {
        return;
    };
    // The caller located `frame` for its own stub, because the stubs push
    // different amounts before the CPU frame: a wrong slot read as `CS` (the
    // D7 triple fault) would preempt the kernel itself.
    // SAFETY: `frame` is the live CPU-pushed interrupt frame per the
    // function's contract; reading its `cs` is in bounds.
    let from_ring3 = unsafe { cs_is_ring3((*frame).cs) };
    if from_ring3 {
        cb(cpu_id);
    }
}

// Emit the actual ISR stub the IDT vector points at. The macro's
// `unsafe(naked)` attribute is gated to the freestanding target, so host
// builds carry no stub.
crate::define_isr!(tairix_arch_x86_64_isr_timer => tairix_arch_x86_64_timer_dispatch);
crate::define_isr!(tairix_arch_x86_64_isr_reschedule => tairix_arch_x86_64_reschedule_dispatch);

/// Return the linear address of the timer ISR stub for IDT
/// installation. Only meaningful on the freestanding target.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub fn timer_isr_addr() -> u64 {
    tairix_arch_x86_64_isr_timer as *const () as usize as u64
}

/// Linear address of the reschedule-IPI ISR stub for IDT installation. Only
/// meaningful on the freestanding target.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub fn reschedule_isr_addr() -> u64 {
    tairix_arch_x86_64_isr_reschedule as *const () as usize as u64
}

// --- One-shot arming (scheduler context) ---------------------------

/// Arm the calling CPU's LAPIC timer **one-shot** to fire once after
/// `ticks_from_now` LAPIC ticks (clamped to one tick).
///
/// Writes the calling CPU's LAPIC initial-count register; the
/// scheduler-context arming path holds no `Lapic<M>` driver. The LVT was set
/// to one-shot mode + [`TIMER_VECTOR`]
/// by [`init_local_preempt`] and persists, so writing the initial-count
/// (re)starts the one-shot countdown. There is no periodic re-arm; the
/// next fire happens only if the scheduler arms again.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub fn arm_oneshot(ticks_from_now: u64) {
    // The LAPIC initial-count register is 32-bit; clamp to the register
    // width and to at least one tick.
    let count = u32::try_from(ticks_from_now).unwrap_or(u32::MAX).max(1);
    // Any write (re)starts the one-shot countdown (Intel SDM §11.5.4).
    crate::apic::local_write(crate::apic::lapic_reg::TIMER_INITIAL_COUNT, count);
}

/// Disarm the calling CPU's LAPIC timer so no further interrupt fires
/// until the next [`arm_oneshot`].
///
/// Writing `0` to the initial-count register halts the timer (Intel SDM
/// §11.5.4), so a CPU running a sole runnable task takes no timer ticks. Disarming an already-stopped timer is a
/// harmless no-op.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub fn disarm() {
    crate::apic::local_write(crate::apic::lapic_reg::TIMER_INITIAL_COUNT, 0);
}

/// The calibrated TSC frequency, or `0` before calibration.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub fn tsc_hz() -> u64 {
    rates().map_or(0, |rates| rates.tsc.hz())
}

/// The TSC reading at monotonic nanosecond `ns`, or `None` before
/// calibration.
#[cfg(all(target_arch = "x86_64", target_os = "none", feature = "sched-arch"))]
#[must_use]
pub(crate) fn ns_to_tsc(ns: u64) -> Option<u64> {
    rates().map(|rates| rates.tsc.ns_to_ticks(ns))
}

/// Arm this CPU's LAPIC one-shot to the absolute TSC deadline `due`, or
/// disarm it for none. The LAPIC counts an interval down rather than
/// comparing a free-running count, so the deadline is rebased onto it.
/// Inert off the freestanding target.
fn arm(due: Option<u64>) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    match (due, rates()) {
        // Uncalibrated, a count would be nonsense that could wedge the CPU.
        (Some(abs), Some(rates)) => {
            let rel_tsc = abs.saturating_sub(crate::tsc::read_tsc());
            // `arm_oneshot` clamps to the register's width and to one tick.
            arm_oneshot(rates.tsc_to_lapic.scale(rel_tsc));
        }
        _ => disarm(),
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    let _ = due;
}

// --- Per-CPU init --------------------------------------------------

/// Initialise LAPIC-timer-driven preemption on the calling CPU.
///
/// Steps performed:
///
/// 1. Install the timer ISR stub in the calling CPU's per-CPU IDT at
///    [`TIMER_VECTOR`].
/// 2. Program the LAPIC timer in **one-shot** mode and leave it disarmed
///    (tickless), and start the CPU's one-shot with the calibrated quantum
///    for the scheduler to arm.
///
/// The function does *not* enable interrupts — the caller is
/// responsible for `sti` once it is ready to accept ticks. This split
/// matches the AP-bring-up sequence in `scheduler_stress_qemu`:
/// `percpu::init` → `init_local_preempt` → `sti` → step loop.
///
/// # Errors
///
/// * [`crate::percpu::InitError::Calibration`] if `calibration` measured
///   no tick of the LAPIC timer or the TSC, or differs from the one a CPU
///   already runs on.
/// * [`crate::percpu::InitError::CpuIndexOutOfRange`] if `cpu_index`
///   is outside the registered [`crate::percpu::PerCpuStorage`] or has no
///   published one-shot in [`ONE_SHOTS`].
/// * [`crate::percpu::InitError::NotInitialised`] if
///   [`crate::percpu::init`] has not yet run for `cpu_index`.
///
/// # Safety
///
/// * `cpu_index` must be the index passed to
///   [`crate::percpu::init`] on *this* CPU. Passing another CPU's
///   index would install the timer vector into the wrong IDT.
/// * Interrupts on the calling CPU must be disabled.
/// * `lapic` must be the calling CPU's `Lapic` — the function
///   programs the LVT and initial-count registers of whatever LAPIC
///   the driver wraps.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub unsafe fn init_local_preempt<M: LapicMmio>(
    cpu_index: usize,
    lapic: &mut Lapic<M>,
    calibration: Calibration,
) -> Result<(), crate::percpu::InitError> {
    // Every CPU arms by one set of rates, or a deadline would fire at
    // different instants on different CPUs.
    let rates = Rates::of(calibration).ok_or(crate::percpu::InitError::Calibration)?;
    let published = RATES
        .get_or_try_init(|| Ok::<_, core::convert::Infallible>(rates))
        .map_err(|_| crate::percpu::InitError::Calibration)?;
    if *published != rates {
        return Err(crate::percpu::InitError::Calibration);
    }

    // A CPU with no one-shot would take ticks dispatched to no one.
    let started = tairix_arch_api::CpuId::try_from(cpu_index)
        .is_ok_and(|cpu| ONE_SHOTS.start(cpu, calibration.quantum_tsc()).is_ok());
    if !started {
        return Err(crate::percpu::InitError::CpuIndexOutOfRange);
    }

    // 1. Install the timer and reschedule-IPI ISRs in this CPU's IDT.
    // SAFETY: caller's contract guarantees this is the CPU whose
    // index was passed to `percpu::init`, and interrupts are
    // disabled.
    unsafe {
        crate::percpu::install_vector(cpu_index, TIMER_VECTOR, timer_isr_addr())?;
        crate::percpu::install_vector(cpu_index, RESCHEDULE_VECTOR, reschedule_isr_addr())?;
    }

    // 2. Program the LAPIC timer one-shot and leave it disarmed (tickless:
    //    no periodic auto-reload).
    apic_timer::program_oneshot_disarmed(lapic, TIMER_VECTOR);

    Ok(())
}

// --- Tests ---------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A LAPIC count and a TSC deadline come out at the calibration's rates,
    /// and a calibration missing either rate has none to arm by.
    #[test]
    fn the_rates_are_the_calibrations_or_none() {
        let calibration = Calibration {
            ticks_per_second: 100_000_000,
            initial_count: 100,
            period_micros: 1_000,
            tsc_per_second: 3_000_000_000,
        };
        let rates = Rates::of(calibration).expect("both rates measured");
        assert_eq!(rates.tsc.hz(), 3_000_000_000);
        assert_eq!(rates.tsc.ns_to_ticks(1_000), 3_000);
        assert_eq!(rates.tsc_to_lapic.scale(3_000), 100);
        assert_eq!(rates.tsc_to_lapic.scale(2_999), 99);
        for missing in [
            Calibration {
                tsc_per_second: 0,
                ..calibration
            },
            Calibration {
                ticks_per_second: 0,
                ..calibration
            },
        ] {
            assert_eq!(Rates::of(missing), None);
        }
    }

    #[test]
    fn timer_vector_is_first_user_vector() {
        // 0x00..=0x1F are reserved architectural exceptions; the timer
        // is the first user-installable vector.
        assert_eq!(TIMER_VECTOR, 0x20);
    }

    /// The callback slots are live on the host exactly as the aarch64 and
    /// riscv64 ports' are, so the kernel binary's wiring step can pin what
    /// it installed under `cargo test`.
    #[test]
    fn the_timer_callback_round_trips() {
        extern "C" fn host_cb(_cpu: u32) {}
        // Coerce once: the slot is compared against *this* pointer value,
        // because two coercions of one `fn` item are not guaranteed to
        // share an address.
        let cb: extern "C" fn(u32) = host_cb;
        set_timer_callback(cb);
        let got = timer_callback().expect("the installed timer callback reads back");
        assert!(core::ptr::fn_addr_eq(got, cb));
    }

    /// The reschedule IPI must not share the timer's vector, whose tick path
    /// leaves a lone task running, nor fall outside the LAPIC-internal block.
    #[test]
    fn the_reschedule_vector_is_its_own() {
        let lapic_internal = TIMER_VECTOR..crate::irq::EXTERNAL_VECTOR_FIRST;
        assert!(lapic_internal.contains(&RESCHEDULE_VECTOR));
        assert_ne!(RESCHEDULE_VECTOR, TIMER_VECTOR);
        assert_ne!(
            RESCHEDULE_VECTOR,
            crate::tlb_shootdown::TLB_SHOOTDOWN_VECTOR
        );
    }

    #[test]
    fn the_ipi_callback_round_trips() {
        extern "C" fn host_cb(_cpu: u32) {}
        // Coerce once: the slot is compared against *this* pointer value,
        // because two coercions of one `fn` item are not guaranteed to
        // share an address.
        let cb: extern "C" fn(u32) = host_cb;
        set_ipi_callback(cb);
        let got = ipi_callback().expect("the installed IPI callback reads back");
        assert!(core::ptr::fn_addr_eq(got, cb));
        assert!(timer_callback().is_none_or(|timer| !core::ptr::fn_addr_eq(timer, cb)));
    }

    #[test]
    fn a_host_build_maps_no_apic_id() {
        assert_eq!(cpu_id_for_lapic(0), u32::MAX);
    }

    #[test]
    fn the_preempt_callback_round_trips() {
        extern "C" fn host_cb(_cpu: u32) {}
        // Coerce once: the slot is compared against *this* pointer value,
        // because two coercions of one `fn` item are not guaranteed to
        // share an address.
        let cb: extern "C" fn(u32) = host_cb;
        set_preempt_callback(cb);
        let got = preempt_callback().expect("the installed preempt callback reads back");
        assert!(core::ptr::fn_addr_eq(got, cb));
    }

    #[test]
    fn cs_is_ring3_reads_the_selector_rpl() {
        // Kernel CS (RPL 0) is not ring 3; a ring-3 selector (RPL 3) is.
        assert!(!cs_is_ring3(0x08)); // kernel CS, RPL 0
        assert!(!cs_is_ring3(0x00));
        // User 64-bit CS at GDT index 5 with RPL 3 (`(5 << 3) | 3 = 0x2B`).
        assert!(cs_is_ring3(0x2B));
        // Only the low two bits matter — RPL 1/2 are not ring 3.
        assert!(!cs_is_ring3(0x29)); // ...01
        assert!(!cs_is_ring3(0x2A)); // ...10
        assert!(cs_is_ring3(0x2B)); // ...11
    }
}
