//! Generic-timer-driven preemption on aarch64.
//!
//! The aarch64 analogue of `kernel/arch/{x86_64,riscv64}::preempt`. It
//! owns the per-CPU preemption surface built on the ARM EL1 *physical*
//! generic timer (`CNTP_*_EL0`) and its GIC private-peripheral interrupt
//! [`TIMER_PPI`]:
//!
//! * The set-once callback ([`set_timer_callback`]) the IRQ path forwards
//!   each tick to, with the CPU's `tairix_arch_api::CpuId`.
//! * `init_local_preempt`, which starts the CPU's one-shot at its tick
//!   interval, enables the timer PPI at the GIC, and leaves the timer
//!   disarmed.
//! * `on_timer_interrupt`, called from the IRQ exception path on the
//!   timer PPI: a started one-shot's fire invokes the callback, and the
//!   timer is re-armed through the absolute `CNTP_CVAL_EL0` to a deadline
//!   still owed or disarmed, which clears the timer condition so the next
//!   `eret` does not immediately re-trap.
//!
//! The kernel-side preemption logic lives in
//! `kernel/sched::Scheduler::on_timer_tick`; this module only wires the
//! aarch64 timer into that architecture-neutral surface (no interface creep).
//!
//! # Host testability
//!
//! The callback storage builds and is unit-tested on the host, the one-shots'
//! keeping in `tairix_arch_api::wakeup`. Only the `CNTP_*_EL0`
//! system-register writes and the GIC programming are gated to the
//! freestanding aarch64 target.

use tairix_arch_api::wakeup::PortOneShots;
use tairix_arch_api::CpuId;
use tairix_sync::FnCell;

/// GIC INTID of the EL1 physical-timer private-peripheral interrupt
/// (ARM Generic Timer: the non-secure EL1 physical timer raises PPI 30).
pub const TIMER_PPI: u32 = 30;

/// `CNTP_CTL_EL0.ENABLE` (bit 0): start the timer counting down.
pub const CNTP_CTL_ENABLE: u64 = 1 << 0;

/// `CNTP_CTL_EL0.IMASK` (bit 1): when set, the timer does not raise its
/// interrupt. Left clear so the timer condition reaches the GIC.
pub const CNTP_CTL_IMASK: u64 = 1 << 1;

/// GIC INTID of the software-generated interrupt (SGI) the directed
/// inter-processor interrupt is delivered on. INTIDs `0..16` are SGIs;
/// INTID 0 is the reschedule IPI [`crate::kernel_arch::Aarch64Arch`]'s
/// `send_ipi` raises through `crate::gic::send_sgi`.
pub const IPI_SGI: u32 = 0;

/// The callback the timer IRQ path forwards each tick to. Swapped in
/// without a lock, so set up before the timer is armed.
static TIMER_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

tairix_sync::global! {
    /// Each CPU's one-shot, indexed by its dense id, armed through this
    /// port's timer.
    pub static ONE_SHOTS: PortOneShots = PortOneShots::new(arm);
}

/// The IPI callback the SGI IRQ path forwards each delivered IPI to.
/// Set up before any IPI is enabled.
static IPI_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

/// The preemption callback the timer IRQ path forwards each tick **taken
/// from EL0** to. Installed by the binary before the timer is armed;
/// absent, the timer tick is pure accounting and
/// nothing is preempted, so an image that arms the timer without wiring
/// preemption simply keeps cooperative scheduling (fail-safe).
///
/// This is the involuntary analogue of the cooperative reschedule the
/// `svc` syscall path drives: a timer interrupt taken while EL0 was
/// running lands on the interrupted task's own kernel stack (the same
/// stack a syscall trap uses), so the installed callback can suspend that
/// task back to the scheduler exactly as `reschedule_current` does for a
/// `yield` syscall. The callback runs **after** the GIC end-of-interrupt
/// handshake (so the line is no longer active across the context switch)
/// and **only** for a tick taken from EL0 — a tick taken in EL1 never
/// preempts (the kernel is non-preemptible watch-out: a
/// half-completed kernel critical section must never be switched away
/// from).
static PREEMPT_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

/// Install the timer callback.
///
/// Invoked from the timer IRQ path on every tick with the CPU's
/// [`CpuId`]. Storing a `fn` (not a closure) keeps it safe to call from
/// interrupt context: there is no captured environment to drop
/// mid-flight.
pub fn set_timer_callback(cb: extern "C" fn(CpuId)) {
    TIMER_CALLBACK_FN.install(cb);
}

/// Read the currently-installed timer callback, if any. Test/diagnostic.
#[must_use]
pub fn timer_callback() -> Option<extern "C" fn(CpuId)> {
    TIMER_CALLBACK_FN.load()
}

/// Install the IPI callback the SGI IRQ path forwards each delivered IPI
/// to. Storing a `fn` (not a closure) keeps it safe to call from
/// interrupt context: there is no captured environment to drop
/// mid-flight.
pub fn set_ipi_callback(cb: extern "C" fn(CpuId)) {
    IPI_CALLBACK_FN.install(cb);
}

/// Read the currently-installed IPI callback, if any. Test/diagnostic.
#[must_use]
pub fn ipi_callback() -> Option<extern "C" fn(CpuId)> {
    IPI_CALLBACK_FN.load()
}

/// Install the EL0-preemption callback the timer IRQ path forwards each
/// tick taken from EL0 to (the private `PREEMPT_CALLBACK_FN` slot).
///
/// Storing a `fn` (not a closure) keeps it safe to call from interrupt
/// context: there is no captured environment to drop mid-flight. The
/// binary installs the callback (which suspends the running user task
/// back to the scheduler) before arming the timer.
pub fn set_preempt_callback(cb: extern "C" fn(CpuId)) {
    PREEMPT_CALLBACK_FN.install(cb);
}

/// Read the currently-installed EL0-preemption callback, if any.
/// Test/diagnostic.
#[must_use]
pub fn preempt_callback() -> Option<extern "C" fn(CpuId)> {
    PREEMPT_CALLBACK_FN.load()
}

/// Invoke the installed EL0-preemption callback for `cpu`, if any.
///
/// Called from the IRQ path **only** for a timer tick taken from EL0,
/// **after** the GIC end-of-interrupt handshake (so the timer line is no
/// longer active while the callback context-switches away). A build that
/// armed the timer without installing the callback keeps cooperative
/// scheduling — the tick is pure accounting (fail-safe).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub(crate) fn on_el0_preempt_point(cpu: CpuId) {
    if let Some(cb) = PREEMPT_CALLBACK_FN.load() {
        cb(cpu);
    }
}

/// Arm this CPU's physical one-shot to the absolute deadline `due`, or
/// disarm it for none. Inert off the freestanding target.
fn arm(due: Option<u64>) {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    match due {
        // The absolute 64-bit compare: a far-future wakeup would truncate
        // through the 32-bit `CNTP_TVAL_EL0` (see [`arm_oneshot_at`]).
        Some(abs) => arm_oneshot_at(abs),
        None => disarm(),
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    let _ = due;
}

#[cfg(test)]
fn clear_for_tests() {
    TIMER_CALLBACK_FN.clear();
    IPI_CALLBACK_FN.clear();
    PREEMPT_CALLBACK_FN.clear();
}

// --- Freestanding timer programming -------------------------------

/// Arm the EL1 physical generic timer **one-shot** to fire once when the
/// physical count reaches the absolute `deadline` (a `CNTPCT_EL0` value),
/// then stop until armed again.
///
/// Programs the 64-bit **compare value** `CNTP_CVAL_EL0` directly, rather
/// than the 32-bit down-counter `CNTP_TVAL_EL0`: `TVAL` is a *signed
/// 32-bit* view (`CVAL = CNTPCT + SignExtend(TVAL[31:0])`), so a relative
/// interval beyond ~2^31 ticks — a blocking-wait timeout more than ~34 s
/// ahead at a 62.5 MHz counter — would truncate to a negative offset and
/// arm a deadline in the *past*, making the timer assert immediately and
/// re-fire on every re-arm (an interrupt livelock that starves the very
/// dispatch loop that must run the timed-wake sweep). The absolute 64-bit
/// compare has no such limit, so a far-future deadline is honoured exactly.
///
/// A `deadline` already at or behind the current count arms the soonest
/// possible interrupt (the compare is immediately satisfied), which is the
/// correct behaviour for a genuinely-due wakeup. There is **no** periodic
/// re-arm: once it fires, the next fire happens only if the scheduler arms
/// it again via [`crate::kernel_arch::Aarch64Arch`]'s `set_preemption` /
/// `set_wakeup` (tickless / `NO_HZ`). The GIC PPI must already be enabled
/// (done by [`init_local_preempt`]).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn arm_oneshot_at(deadline: u64) {
    // SAFETY: `CNTP_CVAL_EL0` is writable at EL1; it sets the absolute
    // compare value and has no other side effect. Enabling
    // `CNTP_CTL_EL0.ENABLE` with `IMASK` clear starts the comparison and
    // lets the timer raise PPI 30 once `CNTPCT_EL0 >= CVAL`; no memory
    // side effects beyond the system registers.
    unsafe {
        core::arch::asm!(
            "msr CNTP_CVAL_EL0, {deadline}",
            "msr CNTP_CTL_EL0, {ctl}",
            deadline = in(reg) deadline,
            ctl = in(reg) CNTP_CTL_ENABLE,
            options(nomem, nostack),
        );
    }
}

/// Arm the EL1 physical generic timer **one-shot** to fire once after
/// `ticks_from_now` counter ticks, then stop until armed again.
///
/// A thin convenience over [`arm_oneshot_at`] for callers that hold a
/// *relative* interval (the fixed per-quantum tick of the preemption
/// verticals) rather than an absolute deadline: it reads the live
/// `CNTPCT_EL0` and arms the absolute compare `now + ticks_from_now`
/// (clamped to at least one tick so a degenerate `0` cannot arm the
/// current instant with no forward progress). Programming the 64-bit
/// compare means even a large relative interval never truncates (see
/// [`arm_oneshot_at`]).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn arm_oneshot(ticks_from_now: u64) {
    let now = crate::kernel_arch::read_cntpct();
    arm_oneshot_at(now.saturating_add(ticks_from_now.max(1)));
}

/// Disarm the EL1 physical generic timer so no further interrupt fires
/// until it is next armed.
///
/// Clears `CNTP_CTL_EL0` (both `ENABLE` and `IMASK`): the timer stops and
/// raises no interrupt, so a CPU running a sole runnable task takes no
/// timer ticks at all. Disarming an
/// already-stopped timer is a harmless no-op.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn disarm() {
    // SAFETY: clearing `CNTP_CTL_EL0` disables the timer and masks its
    // interrupt; no memory side effects beyond the system register.
    unsafe {
        core::arch::asm!("msr CNTP_CTL_EL0, {}", in(reg) 0u64, options(nomem, nostack));
    }
}

/// Initialise generic-timer preemption on `cpu`.
///
/// Records the CPU and the per-quantum `interval_ticks` (the value the
/// scheduler's one-shot is later armed to) and enables the timer PPI at
/// the GIC, but **leaves the timer disarmed**: TAIRiX is tickless, so the
/// timer is armed only to a deadline the CPU's one-shot is owed, through
/// [`crate::kernel_arch::Aarch64Arch`]'s `set_preemption` and `set_wakeup`
/// (`NO_HZ`). It does **not** unmask
/// interrupts at the PE (`DAIF`); the caller does that via
/// [`crate::exceptions::enable_irq`] once it is ready to take ticks —
/// matching the riscv64 `init_local_preempt` / `sstatus.SIE` split.
///
/// # Errors
///
/// [`NoOneShot`](tairix_arch_api::wakeup::NoOneShot) where the CPU has no published one-shot, its timer left
/// untouched.
///
/// # Safety
///
/// * `cpu` must be the calling CPU's `CpuId`.
/// * The timer callback must already be installed via
///   [`set_timer_callback`] and the vector table via
///   [`crate::exceptions::init_vectors`].
/// * The GIC must be initialised ([`crate::gic::init`]).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub unsafe fn init_local_preempt(
    cpu: CpuId,
    interval_ticks: u64,
) -> Result<(), tairix_arch_api::wakeup::NoOneShot> {
    ONE_SHOTS.start(cpu, interval_ticks)?;

    // SAFETY: the GIC distributor is enabled by the caller's contract;
    // enabling the timer PPI lets a later-armed one-shot reach the CPU.
    unsafe {
        crate::gic::enable_ppi(TIMER_PPI);
    }

    // Leave the timer disarmed: the scheduler arms the first one-shot when
    // it dispatches a task onto a contended CPU (tickless).
    disarm();
    Ok(())
}

/// Handle a generic-timer interrupt: consume the fired quantum, re-point
/// the one-shot at any deadline still pending, and dispatch the
/// (observation-only) scheduler-tick callback.
///
/// TAIRiX is tickless: the timer was armed **one-shot** by the scheduler,
/// so this handler never re-arms a *quantum* — the next one comes from the
/// scheduler's next dispatch, through `set_preemption`. It does re-point the
/// one-shot at the CPU's recorded blocking-wait deadline, which outlives
/// the quantum that fired and would otherwise be left unarmed
/// ([`PortOneShots::fire`]); that also clears the now-asserted timer
/// condition so the IRQ does not immediately re-trap. The *preemption* of
/// the running EL0 task is driven separately by [`on_el0_preempt_point`],
/// called from the IRQ path after the GIC end-of-interrupt handshake.
///
/// Called only from [`crate::exceptions`]' IRQ path, with interrupts
/// masked (the PE masked them on exception entry).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub(crate) fn on_timer_interrupt(cpu: CpuId) {
    use tairix_arch_api::Timer;

    if ONE_SHOTS.fire(cpu, crate::kernel_arch::read_cntpct()) {
        // Through the HAL timer surface, so the callback is invoked in one
        // place.
        crate::timer_hal::TimerHal::new().dispatch_tick(cpu);
    }
}

/// Enable the inter-processor-interrupt SGI ([`IPI_SGI`]) at the GIC on
/// the calling CPU so a directed IPI raised by
/// [`crate::kernel_arch::Aarch64Arch`]'s `send_ipi` traps to this CPU's
/// IRQ path.
///
/// Like [`init_local_preempt`], this does **not** unmask interrupts at
/// the PE (`DAIF`); the caller enables IRQs via
/// [`crate::exceptions::enable_irq`] once ready — matching the riscv64
/// `enable_ipi` / `sstatus.SIE` split.
///
/// # Safety
///
/// The GIC must be initialised ([`crate::gic::init`]); enabling the SGI
/// lets a delivered IPI reach the CPU. The caller must have installed
/// the vector table ([`crate::exceptions::init_vectors`]) and the IPI
/// callback ([`set_ipi_callback`]) first.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub unsafe fn enable_ipi() {
    // SAFETY: the GIC distributor is enabled by the caller's contract;
    // enabling the IPI SGI's distributor bit lets a directed SGI reach
    // this CPU. `enable_ppi` programs the priority + set-enable bit for
    // the INTID, which is valid for an SGI as well as a PPI.
    unsafe {
        crate::gic::enable_ppi(IPI_SGI);
    }
}

/// Handle a delivered IPI (the reschedule SGI [`IPI_SGI`]): invoke the
/// installed IPI callback with the running CPU's id.
///
/// Called only from [`crate::exceptions`]' IRQ path, with interrupts
/// masked (the PE masked them on exception entry). The GIC
/// end-of-interrupt handshake stays in the IRQ path, so this handler
/// only dispatches the callback — mirroring riscv64's
/// `on_software_interrupt`.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub(crate) fn on_ipi_interrupt(cpu: CpuId) {
    // A cross-CPU stop request turns this delivered IPI into a one-way halt.
    // Two callers latch it: the pre-boot Supervisor's whole-RAM takeover,
    // which needs every other core down before it flattens paging, and a
    // fatal kernel report, whose dying core must not leave peers running over
    // state it abandoned. Acknowledge so the requester's bounded handshake
    // sees this core is down, then park masked and memory-free forever —
    // never returning to kernel code, and never EOI-ing, since the machine
    // does not resume either way. The reschedule callback below is skipped: a
    // stopping core must not touch the scheduler.
    if tairix_arch_api::quiesce_stop_requested(cpu) {
        tairix_arch_api::quiesce_acknowledge(cpu);
        crate::kernel_arch::halt_current_cpu();
    }
    if let Some(cb) = IPI_CALLBACK_FN.load() {
        cb(cpu);
    }
}

/// Serialises the host tests that touch this module's process-wide statics:
/// the preempt suite, which clears the callback slots and registered per-CPU
/// slices, and any test driving them through the port, such as the timer
/// HAL's conformance vertical. Lives outside the test module so both share one
/// lock (no flaky tests).
#[cfg(test)]
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquire the shared host-test serialisation lock. A panicking sibling leaves
/// the statics defined, and each test resets them on entry, so a poisoned
/// lock is recovered.
#[cfg(test)]
pub(crate) fn test_state_lock() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn host_cb(_cpu: CpuId) {}

    #[test]
    fn timer_ppi_and_ctl_bits_match_arm_spec() {
        assert_eq!(TIMER_PPI, 30);
        assert_eq!(CNTP_CTL_ENABLE, 0b01);
        assert_eq!(CNTP_CTL_IMASK, 0b10);
    }

    #[test]
    fn callback_round_trips_through_the_slot() {
        let _guard = test_state_lock();
        clear_for_tests();
        assert!(timer_callback().is_none());
        // Coerce once: the slot is compared against *this* pointer
        // value, because two coercions of one `fn` item are not
        // guaranteed to share an address.
        let cb: extern "C" fn(CpuId) = host_cb;
        set_timer_callback(cb);
        let got = timer_callback().expect("callback installed");
        assert_eq!(got as *const (), cb as *const ());
        clear_for_tests();
    }

    #[test]
    fn ipi_callback_round_trips_through_its_own_slot() {
        let _guard = test_state_lock();
        clear_for_tests();
        assert!(ipi_callback().is_none());
        let cb: extern "C" fn(CpuId) = host_cb;
        set_ipi_callback(cb);
        let got = ipi_callback().expect("ipi callback installed");
        assert_eq!(got as *const (), cb as *const ());
        // The timer slot is independent of the IPI slot.
        assert!(timer_callback().is_none());
        clear_for_tests();
    }

    #[test]
    fn preempt_callback_round_trips_through_its_own_slot() {
        let _guard = test_state_lock();
        clear_for_tests();
        assert!(preempt_callback().is_none());
        let cb: extern "C" fn(CpuId) = host_cb;
        set_preempt_callback(cb);
        let got = preempt_callback().expect("preempt callback installed");
        assert_eq!(got as *const (), cb as *const ());
        // The preempt slot is independent of the timer and IPI slots, so
        // arming preemption never disturbs the tick/IPI dispatch.
        assert!(timer_callback().is_none());
        assert!(ipi_callback().is_none());
        clear_for_tests();
    }

    #[test]
    fn ipi_sgi_is_a_software_generated_interrupt() {
        // INTIDs 0..16 are SGIs (GICv2 §2.2.1); the IPI uses INTID 0.
        const _: () = assert!(IPI_SGI < 16, "the IPI INTID must be an SGI");
        assert_eq!(IPI_SGI, 0);
    }
}
