//! aarch64 lockup-watchdog cadence timer and cross-CPU recovery.
//!
//! The aarch64 port of the Arch HAL watchdog surface
//! ([`tairix_arch_api::watchdog`]). It drives the architecture-neutral
//! detector in `kernel/core` with a periodic *liveness sample* and raises
//! the cross-CPU recovery signal a detected lockup asks for.
//!
//! # The cadence sample
//!
//! Hard-lockup detection needs a heartbeat that *stops* when a CPU stops
//! taking interrupts, sampled often enough that a multi-second threshold
//! has margin. This module arms the EL1 **virtual** generic timer
//! (`CNTV_*_EL0`, GIC PPI `WATCHDOG_PPI`) as a ~1 Hz one-shot on every
//! online CPU — a channel independent of the physical-timer one-shot the
//! tickless preemption path owns (`crate::preempt`), so the two never
//! interfere. It is programmed through the *relative* down-counter
//! `CNTV_TVAL_EL0`, so it needs no absolute virtual-count offset
//! (`CNTVOFF_EL2`, UNKNOWN at boot) — only "fire this many ticks from
//! now".
//!
//! The sample is delivered as an ordinary **IRQ**, and hard-lockup detection
//! is the cross-CPU *buddy* kind: a CPU that stops taking its watchdog IRQ is
//! observed by another that still takes its own. That is complete wherever
//! Group 0 (FIQ) is the Secure world's, as on a Pi 4's GIC-400. The debug
//! image adds a FIQ self-sample where a boot probe proves Group 0 reaches
//! this kernel, a GICv2 or GICv3 with one Security state
//! ([`crate::watchdog::fiq_support_from_probe`]).
//!
//! The interrupt is dispatched by [`crate::exceptions`]' IRQ path, which
//! recognises `WATCHDOG_PPI`, calls `on_watchdog_interrupt` (re-arm +
//! invoke the installed callback), and runs the GIC end-of-interrupt
//! handshake. The installed callback (a bin-supplied `extern "C"
//! fn(CpuId)`, the layering-clean analogue of the timer callback) reads
//! the interrupted `ELR_EL1`/`SPSR_EL1` through `read_elr_el1` /
//! `read_spsr_el1`, builds the neutral sample, and forwards it to
//! `kernel/core`'s `on_watchdog_tick`.
//!
//! # Recovery
//!
//! `Watchdog` implements [`tairix_arch_api::WatchdogArch`]: a soft
//! lockup is met with a reschedule IPI (the reschedule SGI
//! [`crate::preempt::IPI_SGI`]) so the offending CPU re-enters the
//! scheduler; a hard lockup is met with the same directed SGI as a
//! best-effort attention signal — a CPU that can still take an IRQ
//! recovers, and one that genuinely cannot is left for the loud report
//! the detector already emitted (honest, never a silent no-op).

use core::sync::atomic::{AtomicU64, Ordering};

use tairix_arch_api::{
    CpuId, FeatureSupport, RecoveryOutcome, StuckInterrupt, WatchdogArch, WatchdogKind,
};
use tairix_sync::FnCell;

/// GIC INTID of the EL1 **virtual** generic-timer private-peripheral
/// interrupt (the ARM Generic Timer raises the virtual timer on PPI 27).
/// Distinct from the physical-timer PPI [`crate::preempt::TIMER_PPI`] (30)
/// the preemption path uses, so the watchdog and preemption timers are
/// independent.
pub const WATCHDOG_PPI: u32 = 27;

/// GIC priority byte for the debug watchdog self-sample when it is routed
/// to **Group 0 (FIQ)**.
///
/// A numerically *higher* value than the mid-range `0x80`
/// [`crate::gic::enable_ppi`] gives every other PPI (including the
/// preemption-timer IRQ [`crate::preempt::TIMER_PPI`]), i.e. a strictly
/// *lower* priority. This is load-bearing on a GICv2 CPU interface running
/// with `GICC_CTLR.FIQEn` set: when the highest-priority *pending*
/// interrupt is a Group-0 (FIQ) line and FIQ is masked (`DAIF.F`, e.g.
/// while an EL0 task runs), the interface withholds the FIQ **and** will
/// not signal a lower-or-equal-priority Group-1 IRQ behind it — so an
/// equal-priority watchdog FIQ left pending-and-masked would hold off the
/// preemption-timer IRQ and stall scheduling entirely. Making the
/// observational self-sample strictly lower priority than the timer means a
/// pending, masked watchdog FIQ can never block preemption. It stays below
/// the fully-open `GICC_PMR` (`0xFF`) so it is still delivered, and a
/// Group-0 FIQ is signalled independently of any pending Group-1 IRQ, so
/// the masked-section self-sample still fires in the `DAIF.I`-masked kernel
/// wedge it exists to observe.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
pub const WATCHDOG_FIQ_PRIORITY: u8 = 0xC0;

// Compile-time guard for the invariant WATCHDOG_FIQ_PRIORITY documents: the
// self-sample FIQ must be a strictly lower priority (numerically greater) than
// the mid-range priority the preemption-timer IRQ gets, yet stay below the
// fully-open GICC_PMR (0xFF) so it is still delivered. Regressing the ordering
// (e.g. back to an equal priority) fails the build here rather than silently
// reintroducing the stress-load preemption stall.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
const _: () =
    assert!(WATCHDOG_FIQ_PRIORITY > crate::gic::MID_RANGE_PRIORITY && WATCHDOG_FIQ_PRIORITY < 0xFF);

/// `CNTV_CTL_EL0.ENABLE` (bit 0): start the virtual timer counting down.
pub const CNTV_CTL_ENABLE: u64 = 1 << 0;

/// `CNTV_CTL_EL0.IMASK` (bit 1): when set, the timer does not raise its
/// interrupt. Left clear so the timer condition reaches the GIC.
pub const CNTV_CTL_IMASK: u64 = 1 << 1;

/// The cadence interval in counter ticks (`0` until
/// `init_local_watchdog` records it). Uniform across CPUs — every core
/// shares one `CNTFRQ_EL0` — so one global copy, not a per-CPU slice.
static WATCHDOG_INTERVAL_TICKS: AtomicU64 = AtomicU64::new(0);

/// The callback the watchdog IRQ path forwards each cadence sample to,
/// swapped in without a lock. Set up before the watchdog is armed;
/// absent, the sample is a no-op (the
/// timer still re-arms), so an image that arms the watchdog without wiring
/// the detector simply keeps sampling harmlessly (fail-safe).
static WATCHDOG_CALLBACK_FN: FnCell<WatchdogCallbackFn> = FnCell::empty();

/// The signature of the watchdog cadence callback: the sampled CPU's
/// [`CpuId`] and a pointer to the saved exception-register `frame` the trap
/// trampoline built (`x0`..`x30` at indices `0..=30`, plus `ELR`/`SPSR`/
/// `SP_EL0`). The frame lets the callback unwind the *interrupted* context
/// (its `x29`/`ELR`), which the live registers no longer hold once the
/// handler is running — the source of the pre-silence backtrace a
/// hard-lockup report renders. Unsafe to call: the frame is live for the
/// call.
pub type WatchdogCallbackFn = unsafe extern "C" fn(CpuId, *const u64);

/// Install the watchdog cadence callback.
///
/// Invoked from the watchdog IRQ path on every cadence sample with the
/// CPU's [`CpuId`] and the interrupted register `frame`. Storing a `fn`
/// (not a closure) keeps it safe to call from interrupt context: there is
/// no captured environment to drop mid-flight.
pub fn set_watchdog_callback(cb: WatchdogCallbackFn) {
    WATCHDOG_CALLBACK_FN.install(cb);
}

/// Read the currently-installed watchdog callback, if any. Test/diagnostic.
#[must_use]
pub fn watchdog_callback() -> Option<WatchdogCallbackFn> {
    WATCHDOG_CALLBACK_FN.load()
}

/// Maximum frame-pointer links [`capture_sample_backtrace`] follows past
/// the interrupted PC before giving up, independent of the caller's buffer:
/// a hard bound so a corrupt chain can never spin the handler.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
const MAX_BACKTRACE_WALK: usize = 64;

/// Return `true` iff an EL1 load from `addr` would succeed now
/// ([`crate::paging::el1_may_read`]).
///
/// Proves a stack link is mapped, and while PAN is in force not EL0's,
/// *before* [`capture_sample_backtrace`] dereferences it, so the
/// frame-pointer walk can never fault inside the watchdog interrupt handler
/// even when the interrupted context left a non-zero, aligned, yet unmapped
/// or user `x29` (early-boot assembly, a task entry trampoline, a corrupt
/// stack). `AT` only *translates* `addr`; it never reads the memory and
/// cannot fault, and `PAR_EL1` is saved and restored so a translation the
/// interrupted context had in flight is never clobbered by the sample.
/// Fail-closed: any translation fault reports not-readable and the walk
/// stops.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
unsafe fn el1_readable(addr: u64) -> bool {
    crate::paging::el1_may_read(addr)
}

/// The pure frame-pointer walk shared by [`capture_sample_backtrace`] and
/// its host tests. `pc` is recorded verbatim as `out[0]` (the interrupted
/// return PC is always authoritative); each caller's return address is then
/// followed through the AAPCS64 `x29` chain and recorded **only if it
/// passes every validity check**, so a bogus or stale frame record yields a
/// short honest chain rather than a plausible-looking garbage one.
///
/// All access to the interrupted stack is injected so this core is
/// host-testable with a fake stack and carries no `asm!`/linker dependency:
/// `readable(fp)` proves the 16-byte record at `fp` is safe to read;
/// `read_pair(fp)` returns `([fp], [fp+8])` = `(saved_fp, return_addr)`;
/// `in_text(ret)` proves `ret` lands in the kernel's executable text, which
/// is what rejects a stack data word misread as a return address.
///
/// Fail closed, never looping: the walk stops at a frame pointer that is
/// not strictly above `stack_floor` (the exception frame sits at the lowest
/// live stack address; every real caller is higher), a misaligned pointer,
/// an unmapped record, a null or non-text return address, a
/// non-strictly-increasing saved frame pointer, a full `out`, or
/// [`MAX_BACKTRACE_WALK`] links, whichever comes first.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
fn walk_frames(
    pc: u64,
    mut fp: u64,
    stack_floor: u64,
    out: &mut [u64],
    mut readable: impl FnMut(u64) -> bool,
    mut read_pair: impl FnMut(u64) -> (u64, u64),
    in_text: impl Fn(u64) -> bool,
) -> usize {
    if out.is_empty() {
        return 0;
    }
    out[0] = pc;
    let mut n = 1;
    let mut steps = 0;
    while n < out.len() && steps < MAX_BACKTRACE_WALK {
        steps += 1;
        // A genuine frame record sits strictly above the exception frame on
        // the same downward-growing kernel stack and is 16-byte aligned;
        // anything else is a leaf/mid-prologue `x29` or corruption.
        if fp <= stack_floor || (fp & 0xf) != 0 {
            break;
        }
        if !readable(fp) {
            break;
        }
        let (next_fp, ret) = read_pair(fp);
        // A real return address is non-zero and lands in kernel text.
        // Rejecting a non-text word is what stops the walk emitting a stack
        // data slot as if it were a caller — the cause of the old
        // interleaved, untrustworthy chains.
        if ret == 0 || !in_text(ret) {
            break;
        }
        out[n] = ret;
        n += 1;
        // Callers sit at higher addresses; a non-increasing link is corrupt
        // or the stack base.
        if next_fp <= fp {
            break;
        }
        fp = next_fp;
    }
    n
}

// The kernel's executable-text bounds, from the linker-provided
// `__text_start`/`__text_end` symbols the aarch64 linker scripts bracket
// `.text` with. A watchdog backtrace accepts a return address only inside
// this range (see `in_kernel_text`).
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
extern "C" {
    static __text_start: u8;
    static __text_end: u8;
}

/// Return `true` iff `addr` lies within the kernel's executable text.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
fn in_kernel_text(addr: u64) -> bool {
    // SAFETY: taking the address of a linker-defined symbol is always
    // sound; `__text_start`/`__text_end` bracket the `.text` the linker
    // script emitted. They are never dereferenced.
    let start = core::ptr::addr_of!(__text_start) as u64;
    let end = core::ptr::addr_of!(__text_end) as u64;
    addr >= start && addr < end
}

/// Unwind the AAPCS64 frame-pointer chain of the context the saved `frame`
/// interrupted into `out` (innermost first: the interrupted PC, then each
/// validated caller's return address), returning how many entries were
/// written.
///
/// Runs on the sampled CPU, over the kernel stack the interrupted context
/// was executing on. The interrupted PC (`ELR_EL1`) is recorded verbatim; a
/// caller frame is followed only while it is mapped (`AT S1E1R`), aligned,
/// strictly above the exception frame and the frame before it, with a return
/// address inside the kernel's text, so the walk is bounded, never faults
/// inside the interrupt handler, and never reports a stack data word as a
/// caller.
///
/// # Safety
///
/// `frame` must be the live `[u64; …]` saved register frame `vectors.s`
/// built for this exception (so [`crate::exceptions::ELR_FRAME_INDEX`] and
/// [`crate::exceptions::FP_FRAME_INDEX`] are in range), and the caller must
/// only pass a frame whose interrupted context ran on *this* CPU's stack.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
pub unsafe fn capture_sample_backtrace(frame: *const u64, out: &mut [u64]) -> usize {
    if out.is_empty() || frame.is_null() {
        return 0;
    }
    // SAFETY: the caller guarantees `frame` is the live saved register
    // frame, so these indices are in range.
    let (pc, fp) = unsafe {
        (
            *frame.add(crate::exceptions::ELR_FRAME_INDEX),
            *frame.add(crate::exceptions::FP_FRAME_INDEX),
        )
    };
    // The saved exception frame sits at the lowest in-use address of this
    // CPU's kernel stack; every genuine caller frame is above it (the stack
    // grows down), so `frame` is the walk's stack floor.
    let stack_floor = frame as u64;
    walk_frames(
        pc,
        fp,
        stack_floor,
        out,
        // SAFETY: `el1_readable` only translates `addr` (`AT`); it never
        // reads the memory and cannot fault.
        |addr| unsafe { el1_readable(addr) },
        // SAFETY: `walk_frames` calls this only after the `readable` seam
        // above proved `addr` mapped and readable at EL1, and `addr` is
        // 16-aligned, so `[addr]`/`[addr+8]` lie within its page and cannot
        // fault. AAPCS64 stores the caller's saved `x29` at `[addr]` and
        // the return address at `[addr+8]`.
        |addr| unsafe {
            let p = addr as *const u64;
            (*p, *p.add(1))
        },
        in_kernel_text,
    )
}

/// The recorded cadence interval in counter ticks (`0` if unset).
/// Test/diagnostic observer.
#[must_use]
pub fn watchdog_interval_ticks() -> u64 {
    WATCHDOG_INTERVAL_TICKS.load(Ordering::Relaxed)
}

/// `true` iff a saved `SPSR_EL1` describes an interrupted **kernel**
/// (EL1) context rather than an EL0 user task.
///
/// `SPSR_EL1.M[3:2]` holds the exception level of the interrupted state;
/// `0b00` is EL0. Any higher value means the sample interrupted kernel
/// code, which owes the scheduler progress even when it is the only
/// runnable context — the distinction the soft-lockup check needs to avoid
/// flagging a legitimate lone user task.
#[must_use]
pub const fn spsr_in_kernel(spsr: u64) -> bool {
    ((spsr >> 2) & 0b11) != 0
}

// --- Freestanding timer programming + dispatch ---------------------

/// Read the interrupted return PC `ELR_EL1` (valid throughout an
/// exception handler, until the `eret`).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn read_elr_el1() -> u64 {
    let elr: u64;
    // SAFETY: reading `ELR_EL1` has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, ELR_EL1", out(reg) elr, options(nomem, nostack, preserves_flags));
    }
    elr
}

/// Read the interrupted processor state `SPSR_EL1` (valid throughout an
/// exception handler, until the `eret`).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn read_spsr_el1() -> u64 {
    let spsr: u64;
    // SAFETY: reading `SPSR_EL1` has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, SPSR_EL1", out(reg) spsr, options(nomem, nostack, preserves_flags));
    }
    spsr
}

/// Arm the virtual timer one-shot to fire `interval` counter ticks from
/// now (relative `CNTV_TVAL_EL0`), with its interrupt unmasked.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
fn arm(interval: u64) {
    // SAFETY: `CNTV_TVAL_EL0`/`CNTV_CTL_EL0` are writable at EL1; setting
    // the relative down-counter and enabling the timer (IMASK clear) has
    // no effect beyond the system registers. The interval is clamped to at
    // least one tick so a degenerate `0` cannot arm the current instant
    // with no forward progress.
    unsafe {
        core::arch::asm!(
            "msr CNTV_TVAL_EL0, {interval}",
            "msr CNTV_CTL_EL0, {ctl}",
            interval = in(reg) interval.max(1),
            ctl = in(reg) CNTV_CTL_ENABLE,
            options(nomem, nostack),
        );
    }
}

/// Initialise the lockup watchdog on the calling CPU: record the cadence
/// `interval_ticks`, enable the virtual-timer PPI at the GIC, and arm the
/// first one-shot.
///
/// Unlike the tickless preemption timer this stays armed for the CPU's
/// lifetime — each sample re-arms the next (`on_watchdog_interrupt`) —
/// so every online CPU keeps a fresh liveness heartbeat and runs the
/// cross-CPU scan even when idle. The ~1 Hz cadence costs one timer
/// interrupt per second per core, negligible against normal execution.
///
/// # Safety
///
/// * `interval_ticks` must be the counter-tick count for the cadence
///   (`CNTFRQ_EL0` for ~1 s).
/// * The GIC must be initialised ([`crate::gic::init`]) and the vector
///   table installed ([`crate::exceptions::init_vectors`]); the caller
///   unmasks IRQs separately ([`crate::exceptions::enable_irq`]).
/// * The watchdog callback should be installed ([`set_watchdog_callback`])
///   first, though an absent callback is a fail-safe no-op.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub unsafe fn init_local_watchdog(interval_ticks: u64) {
    WATCHDOG_INTERVAL_TICKS.store(interval_ticks.max(1), Ordering::Relaxed);
    // SAFETY: the GIC distributor is enabled by the caller's contract;
    // enabling the virtual-timer PPI lets the armed one-shot reach the CPU.
    unsafe {
        crate::gic::enable_ppi(WATCHDOG_PPI);
    }
    arm(interval_ticks);
    // Only once the probe proved FIQ is the kernel's to take is this CPU's
    // cadence a Group 0 FIQ and its `DAIF.F` clear: where Group 0 is the
    // Secure world's, an unmasked FIQ is one this kernel cannot service.
    #[cfg(feature = "watchdog-diagnostics")]
    arm_local_fiq(&LocalPe, fiq_cadence_enabled());
}

/// The processor controls the FIQ self-sample's set-up sequences, behind a
/// seam so the order is host-tested.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
trait FiqPe {
    /// `DAIF`.
    fn daif(&self) -> u64;
    /// Write `DAIF`.
    fn set_daif(&self, daif: u64);
    /// Make this CPU's cadence a Group 0 FIQ.
    fn route_cadence(&self);
}

/// Make this CPU's cadence a FIQ and take FIQs, only once the probe proved
/// delivery: where Group 0 is the Secure world's, an unmasked FIQ is one
/// this kernel cannot service.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
fn arm_local_fiq(pe: &impl FiqPe, proven: bool) {
    if proven {
        pe.route_cadence();
        pe.set_daif(pe.daif() & !crate::exceptions::daif::REGISTER_F);
    }
}

/// Run `wait` with IRQs masked and FIQs taken, then put `DAIF` back as it
/// was, so a probe that saw no FIQ leaves FIQ masked.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
fn in_fiq_window(pe: &impl FiqPe, wait: impl FnOnce() -> bool) -> bool {
    let saved = pe.daif();
    pe.set_daif(
        (saved | crate::exceptions::daif::REGISTER_I) & !crate::exceptions::daif::REGISTER_F,
    );
    let delivered = wait();
    pe.set_daif(saved);
    delivered
}

/// This CPU's own controls.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
struct LocalPe;

#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
impl FiqPe for LocalPe {
    fn daif(&self) -> u64 {
        let daif: u64;
        // SAFETY: reading `DAIF` touches no memory.
        unsafe {
            core::arch::asm!("mrs {0}, daif", out(reg) daif, options(nomem, nostack, preserves_flags));
        }
        daif
    }

    fn set_daif(&self, daif: u64) {
        // SAFETY: writing `DAIF` changes only this CPU's exception masks; the
        // vector table is installed before any FIQ set-up runs.
        unsafe {
            core::arch::asm!("msr daif, {0}", in(reg) daif, options(nostack, preserves_flags));
        }
    }

    fn route_cadence(&self) {
        // SAFETY: called only from the set-up paths above, which run after
        // this CPU's GIC interface and vector table are up.
        unsafe {
            route_watchdog_group0();
        }
    }
}

/// Handle a virtual-timer watchdog interrupt on `cpu`: re-arm the next
/// one-shot and invoke the installed cadence callback.
///
/// Called only from [`crate::exceptions`]' IRQ path on [`WATCHDOG_PPI`],
/// with interrupts masked (the PE masked them on exception entry) and
/// before the GIC end-of-interrupt handshake. Re-arming first guarantees
/// the cadence continues even if the callback path is heavy. An absent
/// callback re-arms and returns (fail-safe).
///
/// # Safety
///
/// `frame` is the live saved register frame the trap trampoline built for
/// this interrupt.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub(crate) unsafe fn on_watchdog_interrupt(cpu: CpuId, frame: *const u64) {
    arm(WATCHDOG_INTERVAL_TICKS.load(Ordering::Relaxed));
    if let Some(cb) = WATCHDOG_CALLBACK_FN.load() {
        // SAFETY: the caller's contract makes `frame` live for the call.
        unsafe { cb(cpu, frame) };
    }
}

// --- Debug-only non-maskable FIQ masked-section self-sample -------------
//
// The buddy detector below is the shippable, complete design. For the debug
// image (`watchdog-diagnostics`) only, a non-maskable FIQ self-sample is
// added beside it to observe a core wedged in a `DAIF.I`-masked section the
// maskable IRQ cadence cannot see (the D13 `stress --cpu N` class,
// `plans/OPEN-DEFECTS.md`). Whether Group 0 / FIQ actually reaches the
// non-secure kernel is platform/firmware-owned — deliverable on a
// single-Security-state GIC (measured: QEMU `virt` with `secure=off`, the
// board default), secure on a two-Security-state GIC (QEMU `virt,secure=on`
// or a real Pi 4 GIC-400, where Group 0 belongs to the secure world) — so
// it is decided by an *empirical, fail-closed* boot probe and reported
// through the Arch-HAL capability honesty vocabulary
// (`plans/FIX-HARDWARE-FEATURES.md`). The watchdog is a consumer that
// chooses the FIQ cadence over the buddy detector from it.

/// Map the empirical FIQ-deliverability probe's outcome to the Arch-HAL
/// capability vocabulary. `delivered` is whether an FIQ was actually taken
/// in the deliberately `DAIF.I`-masked probe window.
///
/// A `true` outcome is [`FeatureSupport::Supported`]: Group 0 / FIQ reaches
/// the non-secure kernel, so the watchdog delivers its cadence as a
/// non-maskable self-sample. A `false` outcome is
/// [`FeatureSupport::Unsupported`] with the reason — on a two-Security-state
/// GIC that keeps Group 0 (FIQ) in the secure world (QEMU `virt,secure=on`
/// or a real Raspberry Pi 4 GIC-400) a non-secure kernel genuinely has no
/// such source, so the watchdog stays on the complete cross-CPU buddy
/// detector with no broken channel (fail closed). A single-Security-state
/// GIC (measured: the QEMU `virt` default, `secure=off`) delivers it, so the
/// probe returns `Supported` there and the debug image self-samples.
///
/// This decision is pure and always compiled (host-tested); the metal
/// probe that produces `delivered` is debug-only.
#[must_use]
pub const fn fiq_support_from_probe(delivered: bool) -> FeatureSupport {
    if delivered {
        FeatureSupport::Supported
    } else {
        FeatureSupport::Unsupported(
            "non-secure FIQ (Group 0) is not delivered to EL1 on this GIC; \
             the cross-CPU buddy watchdog is used instead",
        )
    }
}

/// The cadence PPI is delivered as a non-maskable FIQ only once this many
/// microarchitectural readings confirm delivery; the boot probe reads it.
/// `false` until an FIQ is actually taken (the deliverability probe clears
/// it, arms a Group-0 cadence, and waits on it).
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
static FIQ_TAKEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Cached FIQ-deliverability capability: `0` unprobed, `1` deliverable
/// (Supported), `2` not deliverable (Unsupported). Read by
/// [`fiq_deliverability`] / [`fiq_cadence_enabled`] after the boot probe.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
static FIQ_DELIVERABLE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Record that an FIQ was actually taken on this CPU. Called from the FIQ
/// dispatcher arm ([`crate::exceptions`]) for every FIQ, so the boot
/// deliverability probe observes delivery. One relaxed store.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
pub(crate) fn note_fiq_taken() {
    FIQ_TAKEN.store(true, Ordering::Relaxed);
}

/// The FIQ-deliverability capability decided by the boot probe, reported
/// through the Arch-HAL honesty vocabulary. [`FeatureSupport::Pending`]
/// before the probe has run.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
#[must_use]
pub fn fiq_deliverability() -> FeatureSupport {
    match FIQ_DELIVERABLE.load(Ordering::Relaxed) {
        1 => fiq_support_from_probe(true),
        2 => fiq_support_from_probe(false),
        _ => FeatureSupport::Pending("non-secure FIQ deliverability not yet probed"),
    }
}

/// `true` iff the boot probe *proved* a non-maskable FIQ is deliverable to
/// the non-secure kernel on this hardware (`FIQ_DELIVERABLE == 1`).
///
/// This is the single predicate that gates the debug build's entire
/// `DAIF.F`-unmask discipline, and it must be consulted at **run time**, not
/// approximated by the compile-time feature. Three consumers ask it:
/// [`init_local_watchdog`] (whether to route the cadence PPI to Group 0),
/// the syscall/fault handler (whether to leave `DAIF.F` clear for the
/// self-sample), and the `IrqSafeSpinLock` critical-section mask (likewise).
///
/// The feature being compiled in means the self-sample *code* exists; it does
/// **not** mean FIQ is the kernel's to take. On a two-Security-state GIC-400
/// (a Raspberry Pi 4, where Group 0 belongs to the secure world) the probe
/// returns `Unsupported` and this stays `false`, so the kernel keeps FIQ
/// masked exactly like a shippable build rather than exposing itself to
/// secure-world Group-0 FIQs it cannot service (fail closed). `false` until
/// the probe has run.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
pub fn fiq_cadence_enabled() -> bool {
    FIQ_DELIVERABLE.load(Ordering::Relaxed) == 1
}

/// Read the physical count `CNTPCT_EL0` (a free-running monotonic counter,
/// unaffected by `DAIF` masking) for the probe's bounded spin deadline.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
fn read_cntpct() -> u64 {
    let cnt: u64;
    // SAFETY: reading `CNTPCT_EL0` has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, CNTPCT_EL0", out(reg) cnt, options(nomem, nostack, preserves_flags));
    }
    cnt
}

/// Route the watchdog cadence PPI to interrupt **Group 0** on the calling
/// CPU, so its sample is delivered as a non-maskable FIQ.
///
/// The interrupt-group word `GICD_IGROUPR0` and the CPU-interface control
/// `GICC_CTLR` are both **banked per CPU**, so every online core routes its
/// own; the distributor's global Group-0 enable is set once by the boot
/// probe. Called from [`init_local_watchdog`] only when
/// [`fiq_cadence_enabled`] (the probe confirmed delivery).
///
/// # Safety
///
/// The GIC must be initialised and the calling CPU's interface enabled
/// ([`crate::gic::init`]); the fixed windows are mapped and owned by the
/// kernel.
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
unsafe fn route_watchdog_group0() {
    // SAFETY: GIC up per this fn's contract; this moves every interrupt
    // but the cadence PPI into Group 1 (IRQ), leaves the cadence PPI in
    // Group 0, and enables both groups + AckCtl + FIQEn on this CPU. Only
    // the cadence PPI is then delivered as an FIQ; the preemption timer and
    // device SPIs stay ordinary IRQs (without this the global FIQEn would
    // route them all to the unserviced FIQ vector and storm the core).
    unsafe {
        // The probe routed the boot CPU already, so a refusal here is a CPU
        // that lost its interface, whose cadence then stays an IRQ.
        let _ = crate::gic::route_selfsample_fiq(WATCHDOG_PPI);
        crate::gic::set_ppi_priority(WATCHDOG_PPI, WATCHDOG_FIQ_PRIORITY);
    }
}

/// What bounds [`await_fiq`].
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
#[derive(Copy, Clone)]
struct FiqWait {
    /// Ticks an interrupt the GIC holds may stay untaken.
    grace: u64,
    /// Ticks in all, for a timer that never fires.
    limit: u64,
    /// Looks in all, for a counter that stands still.
    looks: u64,
}

/// Wait for the probe's FIQ: whether one was `taken`.
///
/// An interrupt the GIC has held `pending` untaken for the bound's grace is one this
/// CPU is never given. It is asked, not timed from the start, since an emulator raises
/// the interrupt on a thread its host may run late.
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_os = "none",
        feature = "watchdog-diagnostics"
    )
))]
fn await_fiq(
    taken: impl Fn() -> bool,
    pending: impl Fn() -> bool,
    now: impl Fn() -> u64,
    bound: FiqWait,
) -> bool {
    let start = now();
    let mut held_since = None;
    for _ in 0..bound.looks {
        if taken() {
            return true;
        }
        let at = now();
        if held_since.is_none() && pending() {
            held_since = Some(at);
        }
        let refused = held_since.is_some_and(|since| at.wrapping_sub(since) >= bound.grace);
        if refused || at.wrapping_sub(start) >= bound.limit {
            break;
        }
        core::hint::spin_loop();
    }
    taken()
}

/// Probe, once on the boot CPU, whether the watchdog cadence can be
/// delivered as a **non-maskable FIQ** to the non-secure kernel, caching
/// and returning the capability.
///
/// A GIC that keeps Group 0 for the Secure world says so, and is not waited
/// on. Whether any other delivers one here is the platform's and its firmware's
/// to decide, so it is *measured*: the cadence PPI is routed to Group 0, a short
/// one-shot armed, `DAIF.I` masked with `DAIF.F` clear so that only an FIQ can
/// arrive, and an FIQ waited for: a millisecond past the GIC holding one, and a
/// second at the most.
///
/// **Fail closed:** where none arrives, the groups and enables it changed are
/// put back *verbatim* and the capability is [`FeatureSupport::Unsupported`],
/// leaving the complete cross-CPU buddy detector in place with no broken
/// channel. Idempotent: a second call returns the cached capability.
///
/// # Safety
///
/// Must be called on the boot CPU during bring-up, after the GIC is up
/// ([`crate::gic::init`]) and the vector table is installed
/// ([`crate::exceptions::init_vectors`]), while the kernel still runs with
/// IRQs masked. `counter_hz` is `CNTFRQ_EL0` (used to size the short arm
/// and the deadline).
#[cfg(all(
    target_arch = "aarch64",
    target_os = "none",
    feature = "watchdog-diagnostics"
))]
pub unsafe fn probe_fiq_deliverability(counter_hz: u64) -> FeatureSupport {
    // Idempotent: only probe once (the boot CPU).
    if FIQ_DELIVERABLE.load(Ordering::Relaxed) != 0 {
        return fiq_deliverability();
    }
    // A degenerate counter cannot size the probe window; fail closed.
    if counter_hz == 0 {
        FIQ_DELIVERABLE.store(2, Ordering::Relaxed);
        return fiq_deliverability();
    }
    // SAFETY: GIC up per this fn's contract.
    if !unsafe { crate::gic::selfsample_fiq_reachable(WATCHDOG_PPI) } {
        FIQ_DELIVERABLE.store(2, Ordering::Relaxed);
        return fiq_deliverability();
    }
    // Record the cadence interval first, so an FIQ taken during the probe
    // re-arms the one-shot to ~1 s rather than a zero-tick storm.
    WATCHDOG_INTERVAL_TICKS.store(counter_hz, Ordering::Relaxed);

    // SAFETY: GIC up per this fn's contract.
    let saved = unsafe { crate::gic::selfsample_route() };

    // SAFETY: GIC up, and its Group 0 controls this level's to change.
    let routed = unsafe {
        crate::gic::enable_ppi(WATCHDOG_PPI);
        crate::gic::set_ppi_priority(WATCHDOG_PPI, WATCHDOG_FIQ_PRIORITY);
        crate::gic::route_selfsample_fiq(WATCHDOG_PPI).is_ok()
    };
    if !routed {
        FIQ_DELIVERABLE.store(2, Ordering::Relaxed);
        return fiq_deliverability();
    }

    FIQ_TAKEN.store(false, Ordering::Relaxed);
    let millisecond = (counter_hz / 1000).max(1);
    arm(millisecond);
    let delivered = in_fiq_window(&LocalPe, || {
        await_fiq(
            || FIQ_TAKEN.load(Ordering::Relaxed),
            || crate::gic::GicOps::is_pending(&crate::gic::ActiveGic, WATCHDOG_PPI),
            read_cntpct,
            FiqWait {
                grace: millisecond,
                limit: counter_hz,
                looks: 10_000_000,
            },
        )
    });
    if delivered {
        FIQ_DELIVERABLE.store(1, Ordering::Relaxed);
    } else {
        // SAFETY: GIC up; this puts back the state saved before the route.
        // A restore the GIC refused leaves the cadence in Group 0 with FIQ
        // masked again, which delivers nothing.
        let _ = unsafe { crate::gic::restore_selfsample(WATCHDOG_PPI, saved) };
        FIQ_DELIVERABLE.store(2, Ordering::Relaxed);
    }
    fiq_deliverability()
}

// --- Cross-CPU recovery -------------------------------------------

/// The aarch64 [`WatchdogArch`] recovery handle.
///
/// A zero-sized handle (the recovery mechanism is the GIC SGI path, which
/// holds no per-instance state), so it lives in a `static`
/// ([`AARCH64_WATCHDOG`]) the kernel installs by reference.
pub struct Watchdog;

/// The installed-by-reference recovery handle
/// ([`crate::kernel_arch::Aarch64Arch`] returns it to `kernel/core`).
pub static AARCH64_WATCHDOG: Watchdog = Watchdog;

impl WatchdogArch for Watchdog {
    fn request_recovery(&self, target: CpuId, kind: WatchdogKind) -> RecoveryOutcome {
        // Both a soft and a hard lockup are met with the directed
        // reschedule SGI: for a soft lockup it forces the offending CPU
        // back into the scheduler; for a hard lockup it is a best-effort
        // attention signal — a CPU still able to take an IRQ recovers, and
        // one that genuinely cannot is left for the loud report already
        // emitted (never a silent no-op). On a GICv2 non-secure kernel
        // there is no non-maskable channel to force a wedged core — that is
        // inherent to the hardware, and the loud cross-CPU report is the
        // complete answer for it (`plans/WATCHDOG.md`).
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        if crate::gic::send_sgi(target).is_err() {
            return RecoveryOutcome::Unsupported;
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            let _ = target;
        }
        match kind {
            WatchdogKind::Soft => RecoveryOutcome::Rescheduled,
            WatchdogKind::Hard => RecoveryOutcome::AttentionRaised,
        }
    }

    fn stuck_interrupt(&self) -> Option<StuckInterrupt> {
        // The observer reads the distributor's globally-shared status: a
        // device SPI stuck active (its handler never completing, or the
        // line storming) is the "why" the hard-locked CPU's own stale
        // sample cannot give. SGIs/PPIs are banked per CPU and so are not
        // observable from here — only shared SPIs. Only a line that can
        // still reach a CPU is reported (active, or enabled-and-pending); a
        // masked line is skipped, since it cannot be the wedge. The reply's
        // active flag tells a live storm from an asserted-but-untaken line.
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            crate::gic::stuck_spi()
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            None
        }
    }

    fn in_flight_interrupt(&self, target: CpuId) -> tairix_arch_api::InFlightInterrupt {
        // The banked-line counterpart of `stuck_interrupt`'s shared-line
        // read: `GICD_ISACTIVER0` is banked per CPU, so an observer reading
        // it sees its *own* SGI/PPI state, never the wedged core's — and a
        // never-completed SGI or PPI is exactly what leaves that core's
        // interface running priority raised. The victim publishes what it
        // acknowledged at interrupt entry, so this reads it back.
        tairix_arch_api::watchdog::in_flight::read(target)
    }

    fn remote_pc_sample(&self, target: CpuId) -> tairix_arch_api::RemotePcSample {
        // The *code*-side "why" the stale pre-silence sample cannot give: a
        // read of the wedged core's PC over its discovered CoreSight
        // external-debug component (`EDPCSR`), which the victim cannot mask
        // and which does not halt it. Fails closed to `Unsupported` when no
        // debug base was discovered for `target` (the common case on a tree
        // that does not describe the debug components), so the detector keeps
        // the stale sample rather than a fabricated PC. The read is a pure
        // MMIO sequence (no lock, no block), safe from the sample path.
        crate::coresight::remote_pc_sample(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_ppi_is_the_virtual_timer_and_distinct_from_preemption() {
        assert_eq!(WATCHDOG_PPI, 27);
        assert_ne!(WATCHDOG_PPI, crate::preempt::TIMER_PPI);
    }

    #[test]
    fn cntv_ctl_bits_match_the_arm_spec() {
        assert_eq!(CNTV_CTL_ENABLE, 0b01);
        assert_eq!(CNTV_CTL_IMASK, 0b10);
    }

    #[test]
    fn spsr_el0_is_user_and_el1_is_kernel() {
        // SPSR_EL1.M[3:0]: 0b0000 = EL0t (user); 0b0101 = EL1h (kernel).
        assert!(!spsr_in_kernel(0b0000));
        assert!(spsr_in_kernel(0b0101));
        assert!(spsr_in_kernel(0b0100));
        // The mask/condition bits above M do not affect the verdict.
        assert!(!spsr_in_kernel(0x6000_0000));
        assert!(spsr_in_kernel(0x6000_0005));
    }

    #[test]
    fn callback_round_trips_through_the_slot() {
        extern "C" fn host_cb(_cpu: CpuId, _frame: *const u64) {}
        // Coerce once: the slot is compared against *this* pointer
        // value, because two coercions of one `fn` item are not
        // guaranteed to share an address.
        let cb: WatchdogCallbackFn = host_cb;
        set_watchdog_callback(cb);
        let got = watchdog_callback().expect("callback installed");
        assert_eq!(got as *const (), cb as *const ());
        WATCHDOG_CALLBACK_FN.clear();
    }

    #[test]
    fn recovery_reports_the_signal_it_raised() {
        // On the host the SGI send is compiled out; the outcome still names
        // what a real send would have done for each kind.
        assert_eq!(
            AARCH64_WATCHDOG.request_recovery(1, WatchdogKind::Soft),
            RecoveryOutcome::Rescheduled
        );
        assert_eq!(
            AARCH64_WATCHDOG.request_recovery(1, WatchdogKind::Hard),
            RecoveryOutcome::AttentionRaised
        );
    }

    #[test]
    fn recovery_passes_the_arch_hal_conformance_vertical() {
        assert_eq!(
            tairix_arch_api::watchdog::conformance::run_all(&AARCH64_WATCHDOG, 0),
            Ok(())
        );
    }

    #[test]
    fn stuck_interrupt_is_none_off_metal() {
        // The distributor read is metal-only (it touches real GIC MMIO);
        // on the host the handle honestly reports no stuck line rather than
        // fabricating one, exactly as the recovery SGI compiles out.
        assert_eq!(AARCH64_WATCHDOG.stuck_interrupt(), None);
    }

    #[test]
    fn fiq_support_maps_the_probe_outcome_honestly() {
        // Delivered → Supported (release-ready), so the watchdog uses the
        // non-maskable FIQ cadence.
        assert_eq!(fiq_support_from_probe(true), FeatureSupport::Supported);
        assert!(fiq_support_from_probe(true).is_release_ready());
        // Not delivered → a justified Unsupported (release-ready, never
        // Pending): the port genuinely has no such source (secure-world
        // Group 0), and the buddy detector is used. The reason is non-empty.
        let no = fiq_support_from_probe(false);
        assert!(matches!(no, FeatureSupport::Unsupported(_)));
        assert!(no.is_release_ready());
        assert!(!no.is_pending());
        assert!(no.detail().is_some_and(|r| !r.trim().is_empty()));
    }

    // --- `walk_frames` (the pure backtrace core) --------------------------

    /// A fake kernel-text window for the tests: return addresses inside it
    /// are accepted, those outside (stack data words) are rejected.
    const TEXT_LO: u64 = 0x0040_0000;
    const TEXT_HI: u64 = 0x0050_0000;

    /// Build the `readable`/`read_pair` seams over a fake stack described as
    /// `(frame_addr, saved_fp, return_addr)` records. A frame pointer is
    /// "mapped" iff it names a record; reading it yields that record's
    /// `(saved_fp, return_addr)`.
    fn fake_stack(
        records: &[(u64, u64, u64)],
    ) -> (impl Fn(u64) -> bool + '_, impl Fn(u64) -> (u64, u64) + '_) {
        let readable = move |fp: u64| records.iter().any(|&(a, _, _)| a == fp);
        let read_pair = move |fp: u64| {
            records
                .iter()
                .find(|&&(a, _, _)| a == fp)
                .map_or((0, 0), |&(_, nf, ret)| (nf, ret))
        };
        (readable, read_pair)
    }

    #[test]
    fn walk_frames_records_pc_then_follows_a_valid_chain() {
        let records = [
            (0x1040_u64, 0x1080_u64, 0x0040_0100_u64),
            (0x1080, 0x10c0, 0x0040_0200),
            // Terminal frame: saved_fp == 0 stops the walk after its return
            // address is recorded.
            (0x10c0, 0x0, 0x0040_0300),
        ];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1040,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 4);
        assert_eq!(
            &out[..n],
            &[0x0040_0050, 0x0040_0100, 0x0040_0200, 0x0040_0300]
        );
    }

    #[test]
    fn walk_frames_rejects_a_non_text_return_address() {
        // The heart of the reliability fix: a mapped frame record whose
        // `[fp+8]` is a stack data word (not a code address) is *not*
        // emitted as a caller — the walk stops at the interrupted PC.
        let records = [(0x1040_u64, 0x1080_u64, 0x0000_2000_u64)];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1040,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 1);
        assert_eq!(&out[..n], &[0x0040_0050]);
    }

    #[test]
    fn walk_frames_stops_at_or_below_the_stack_floor() {
        // A frame pointer that is not strictly above the exception frame is
        // impossible on a downward-growing stack (a leaf/mid-prologue x29):
        // only the PC is recorded.
        let records = [(0x1000_u64, 0x1080_u64, 0x0040_0100_u64)];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1000,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 1);
    }

    #[test]
    fn walk_frames_stops_at_a_misaligned_frame_pointer() {
        let records = [(0x1044_u64, 0x1080_u64, 0x0040_0100_u64)];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1044,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 1);
    }

    #[test]
    fn walk_frames_stops_at_an_unmapped_record() {
        // No records: the first frame pointer is unmapped, so the walk
        // stops rather than dereferencing it (fail closed).
        let (readable, read_pair) = fake_stack(&[]);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1040,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 1);
    }

    #[test]
    fn walk_frames_records_one_frame_then_stops_on_a_non_increasing_link() {
        // A self-referential saved_fp cannot loop: the return address is
        // recorded once, then the non-increasing link stops the walk.
        let records = [(0x1080_u64, 0x1080_u64, 0x0040_0100_u64)];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 8];
        let n = walk_frames(
            0x0040_0050,
            0x1080,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 2);
        assert_eq!(&out[..n], &[0x0040_0050, 0x0040_0100]);
    }

    #[test]
    fn walk_frames_is_bounded_by_the_output_buffer() {
        let records = [
            (0x1040_u64, 0x1080_u64, 0x0040_0100_u64),
            (0x1080, 0x10c0, 0x0040_0200),
            (0x10c0, 0x0, 0x0040_0300),
        ];
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; 2];
        let n = walk_frames(
            0x0040_0050,
            0x1040,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, 2);
        assert_eq!(&out[..n], &[0x0040_0050, 0x0040_0100]);
    }

    #[test]
    fn walk_frames_empty_output_returns_zero() {
        let (readable, read_pair) = fake_stack(&[]);
        let mut out: [u64; 0] = [];
        let n = walk_frames(
            0x0040_0050,
            0x1040,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |_| true,
        );
        assert_eq!(n, 0);
    }

    #[test]
    fn walk_frames_is_hard_bounded_against_a_long_chain() {
        // A chain longer than `MAX_BACKTRACE_WALK` with strictly-increasing,
        // in-text frames is capped by the step bound (never spins), so the
        // buffer never overflows regardless of how deep the stack claims to
        // be.
        let mut records = [(0u64, 0u64, 0u64); MAX_BACKTRACE_WALK + 8];
        for (i, rec) in records.iter_mut().enumerate() {
            let addr = 0x1000 + 16 * (i as u64 + 1);
            *rec = (addr, addr + 16, TEXT_LO + 16 * i as u64);
        }
        let (readable, read_pair) = fake_stack(&records);
        let mut out = [0u64; MAX_BACKTRACE_WALK + 16];
        let n = walk_frames(
            0x0040_0050,
            records[0].0,
            0x1000,
            &mut out,
            readable,
            read_pair,
            |a| (TEXT_LO..TEXT_HI).contains(&a),
        );
        assert_eq!(n, MAX_BACKTRACE_WALK + 1);
    }

    /// A processor whose `DAIF` writes and cadence routes are recorded.
    struct RecordingPe {
        daif: core::cell::Cell<u64>,
        writes: core::cell::RefCell<std::vec::Vec<u64>>,
        routed: core::cell::Cell<bool>,
    }

    impl RecordingPe {
        fn masked() -> Self {
            Self {
                daif: core::cell::Cell::new(
                    crate::exceptions::daif::REGISTER_F | crate::exceptions::daif::REGISTER_I,
                ),
                writes: core::cell::RefCell::new(std::vec::Vec::new()),
                routed: core::cell::Cell::new(false),
            }
        }
    }

    impl FiqPe for RecordingPe {
        fn daif(&self) -> u64 {
            self.daif.get()
        }
        fn set_daif(&self, daif: u64) {
            self.writes.borrow_mut().push(daif);
            self.daif.set(daif);
        }
        fn route_cadence(&self) {
            self.routed.set(true);
        }
    }

    #[test]
    fn a_cpu_whose_fiq_was_never_proven_keeps_fiq_masked_and_its_cadence_an_irq() {
        let pe = RecordingPe::masked();
        arm_local_fiq(&pe, false);
        assert!(!pe.routed.get());
        assert!(pe.writes.borrow().is_empty());
    }

    #[test]
    fn a_proven_cpu_routes_its_cadence_and_takes_fiqs() {
        let pe = RecordingPe::masked();
        arm_local_fiq(&pe, true);
        assert!(pe.routed.get());
        assert_eq!(pe.daif() & crate::exceptions::daif::REGISTER_F, 0);
        assert_ne!(pe.daif() & crate::exceptions::daif::REGISTER_I, 0);
    }

    #[test]
    fn a_probe_that_saw_no_fiq_leaves_fiq_masked_as_it_found_it() {
        let pe = RecordingPe::masked();
        let before = pe.daif();
        let mut during = 0;
        let delivered = in_fiq_window(&pe, || {
            during = pe.daif();
            false
        });
        assert!(!delivered);
        assert_eq!(during & crate::exceptions::daif::REGISTER_F, 0);
        assert_ne!(during & crate::exceptions::daif::REGISTER_I, 0);
        assert_eq!(pe.daif(), before);
    }

    /// Runs [`await_fiq`] over a counter that moves one tick at each reading: the
    /// answer, and the tick it came at.
    fn awaited(taken_at: Option<u64>, pending_at: Option<u64>) -> (bool, u64) {
        const BOUND: FiqWait = FiqWait {
            grace: 10,
            limit: 1_000,
            looks: 2_000,
        };
        let clock = core::cell::Cell::new(0);
        let reached = |at: Option<u64>| at.is_some_and(|at| clock.get() >= at);
        let answer = await_fiq(
            || reached(taken_at),
            || reached(pending_at),
            || {
                clock.set(clock.get() + 1);
                clock.get()
            },
            BOUND,
        );
        (answer, clock.get())
    }

    /// However late the interrupt is raised, it is told from one this CPU is never
    /// given, and that one is not waited on.
    #[test]
    fn a_probe_gives_up_on_an_fiq_held_from_it_and_not_on_a_late_one() {
        assert_eq!(awaited(Some(1), Some(1)), (true, 1));
        assert_eq!(awaited(Some(900), Some(900)), (true, 900));
        assert_eq!(awaited(None, Some(5)), (false, 15), "held from it");
        assert_eq!(awaited(None, Some(700)), (false, 710));
        assert_eq!(awaited(None, None), (false, 1_001), "no timer");
    }

    /// A counter that stands still bounds nothing, so the looks are counted.
    #[test]
    fn a_probe_over_a_stopped_counter_still_ends() {
        let looks = core::cell::Cell::new(0u64);
        let taken = || {
            looks.set(looks.get() + 1);
            false
        };
        let bound = FiqWait {
            grace: 10,
            limit: 1_000,
            looks: 50,
        };
        assert!(!await_fiq(taken, || false, || 7, bound));
        assert_eq!(looks.get(), bound.looks + 1);
    }

    #[test]
    fn a_probe_that_saw_a_fiq_still_puts_the_masks_back() {
        let pe = RecordingPe::masked();
        let before = pe.daif();
        assert!(in_fiq_window(&pe, || true));
        assert_eq!(pe.daif(), before);
    }
}
