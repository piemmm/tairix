//! Supervisor-timer-driven preemption on riscv64.
//!
//! The riscv64 analogue of `kernel/arch/x86_64::preempt`. It owns the
//! per-hart preemption surface:
//!
//! * The set-once callback ([`set_timer_callback`]) the timer trap path
//!   forwards each tick to, with the hart's `tairix_arch_api::CpuId`.
//! * The supervisor-timer enable bit ([`SIE_STIE`]) and the `scause`
//!   code ([`SCAUSE_SUPERVISOR_TIMER`]) the trap handler matches.
//! * `init_local_preempt`, which starts the hart's one-shot at its tick
//!   interval, leaves the SBI timer disarmed, and enables `sie.STIE`.
//! * `on_timer_interrupt`, called from the S-mode trap handler on a
//!   supervisor-timer interrupt: a started one-shot's fire invokes the
//!   callback, and the SBI timer is re-armed to a deadline still owed or
//!   disarmed, which clears the pending `sip.STIP` so `sret` does not
//!   immediately re-trap.
//!
//! The kernel-side preemption logic lives in
//! `kernel/sched::Scheduler::on_timer_tick`; this module only wires the
//! riscv64 timer into that architecture-neutral surface (no interface creep).
//!
//! # Per-hart state (SMP)
//!
//! Each hart's tick interval and deadlines are its one-shot in
//! [`ONE_SHOTS`], indexed by its dense [`CpuId`]: each starts its own in
//! `init_local_preempt` and arms its own SBI timer, and each tick reports the
//! hart it fired on. The tick callback itself is shared (one scheduler
//! entry point), so it stays a single slot.
//!
//! # Inter-processor interrupts
//!
//! A directed reschedule arrives as a supervisor *software* interrupt
//! (the target hart's `sip.SSIP`, raised by the SBI IPI extension —
//! `crate::kernel_arch::RiscvArch::send_ipi`). `on_software_interrupt`
//! acknowledges it (clears `sip.SSIP`) and runs the installed IPI
//! callback with the hart's dense id, mirroring the timer path.
//!
//! # Host testability
//!
//! The callback storage and the `scause` decode build and are unit-tested on
//! the host, the one-shots' keeping in `tairix_arch_api::wakeup`. Only the
//! SBI `set_timer` re-arm and the `sie` CSR writes are gated to the
//! freestanding riscv64 target.

use tairix_arch_api::wakeup::PortOneShots;
use tairix_arch_api::CpuId;
use tairix_sync::FnCell;

/// `sie.STIE` — supervisor timer interrupt enable (bit 5, privileged
/// spec §4.1.3).
pub const SIE_STIE: u64 = 1 << 5;

/// `scause` cause code for a Supervisor Timer Interrupt (privileged
/// spec table 4.2), paired with [`crate::trap::SCAUSE_INTERRUPT_BIT`].
pub const SCAUSE_SUPERVISOR_TIMER: u64 = 5;

/// `sie.SSIE` — supervisor software interrupt enable (bit 1, privileged
/// spec §4.1.3). Enabling it lets the hart take the IPI delivered as a
/// supervisor software interrupt.
pub const SIE_SSIE: u64 = 1 << 1;

/// `scause` cause code for a Supervisor Software Interrupt (privileged
/// spec table 4.2) — the cause an SBI IPI raises on the target hart.
pub const SCAUSE_SUPERVISOR_SOFTWARE: u64 = 1;

/// `sip.SSIP` — supervisor software interrupt pending (bit 1). Cleared
/// to acknowledge a delivered IPI.
pub const SIP_SSIP: u64 = 1 << 1;

/// `true` iff `scause` denotes a supervisor timer interrupt — the
/// interrupt bit is set *and* the cause code is
/// [`SCAUSE_SUPERVISOR_TIMER`].
#[must_use]
pub const fn is_supervisor_timer_interrupt(scause: u64) -> bool {
    (scause & crate::trap::SCAUSE_INTERRUPT_BIT) != 0
        && (scause & !crate::trap::SCAUSE_INTERRUPT_BIT) == SCAUSE_SUPERVISOR_TIMER
}

/// `true` iff `scause` denotes a supervisor software interrupt — the
/// interrupt bit is set *and* the cause code is
/// [`SCAUSE_SUPERVISOR_SOFTWARE`]. This is how a delivered SBI IPI
/// surfaces on the target hart.
#[must_use]
pub const fn is_supervisor_software_interrupt(scause: u64) -> bool {
    (scause & crate::trap::SCAUSE_INTERRUPT_BIT) != 0
        && (scause & !crate::trap::SCAUSE_INTERRUPT_BIT) == SCAUSE_SUPERVISOR_SOFTWARE
}

/// The callback the timer trap path forwards each tick to. Swapped in
/// without a lock, so set up before the timer is armed.
static TIMER_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

tairix_sync::global! {
    /// Each hart's one-shot, indexed by its dense id, armed through this
    /// port's timer.
    pub static ONE_SHOTS: PortOneShots = PortOneShots::new(arm);
}

/// The IPI callback the software-interrupt path forwards each delivered
/// IPI to. Set up before any IPI is enabled.
static IPI_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

/// The preemption callback the timer trap path forwards each tick **taken
/// from U-mode** to. Installed by the binary before the timer is armed;
/// absent, the timer tick is pure accounting and
/// nothing is preempted, so an image that arms the timer without wiring
/// preemption simply keeps cooperative scheduling (fail-safe).
///
/// This is the involuntary analogue of the cooperative reschedule the
/// `ecall` syscall path drives: a supervisor-timer interrupt taken while
/// U-mode was running lands on the interrupted task's own kernel stack
/// (the same stack an `ecall` trap uses, via the `sscratch` swap in
/// `trap.s`), so the installed callback can suspend that task back to the
/// scheduler exactly as the cooperative `yield` path does. The callback is
/// invoked **only** for a tick taken from U-mode — a tick taken in S-mode
/// never preempts (the kernel is non-preemptible watch-out:
/// a half-completed kernel critical section must never be switched away
/// from). Syscall bodies run with `sstatus.SIE` enabled (the trap handler
/// unmasks S-mode interrupts around the `ecall` dispatch so a long,
/// non-blocking syscall cannot monopolise the hart), so a supervisor
/// interrupt genuinely *can* be taken in S-mode; the explicit saved-`SPP`
/// gate is therefore load-bearing, not merely defence-in-depth — it is
/// what keeps such a tick from switching the non-preemptible kernel away
/// mid-critical-section. Its reschedule is latched instead and honoured at
/// the interrupted syscall's return-to-user.
static PREEMPT_CALLBACK_FN: FnCell<extern "C" fn(CpuId)> = FnCell::empty();

/// Install the per-hart timer callback.
///
/// Invoked from the timer trap path on every tick with the hart's
/// [`CpuId`]. Storing a `fn` (not a closure) keeps it safe to call from
/// trap context: there is no captured environment to drop mid-flight.
pub fn set_timer_callback(cb: extern "C" fn(CpuId)) {
    TIMER_CALLBACK_FN.install(cb);
}

/// Read the currently-installed timer callback, if any. Test/diagnostic.
#[must_use]
pub fn timer_callback() -> Option<extern "C" fn(CpuId)> {
    TIMER_CALLBACK_FN.load()
}

/// Install the IPI callback the software-interrupt path forwards each
/// delivered IPI to. Storing a `fn` (not a closure) keeps it safe to
/// call from trap context.
pub fn set_ipi_callback(cb: extern "C" fn(CpuId)) {
    IPI_CALLBACK_FN.install(cb);
}

/// Read the currently-installed IPI callback, if any. Test/diagnostic.
#[must_use]
pub fn ipi_callback() -> Option<extern "C" fn(CpuId)> {
    IPI_CALLBACK_FN.load()
}

/// Install the U-mode-preemption callback the timer trap path forwards
/// each tick taken from U-mode to (the private `PREEMPT_CALLBACK_FN`
/// slot).
///
/// Storing a `fn` (not a closure) keeps it safe to call from trap
/// context: there is no captured environment to drop mid-flight. The
/// binary installs the callback (which suspends the running user task
/// back to the scheduler) before arming the timer.
pub fn set_preempt_callback(cb: extern "C" fn(CpuId)) {
    PREEMPT_CALLBACK_FN.install(cb);
}

/// Read the currently-installed U-mode-preemption callback, if any.
/// Test/diagnostic.
#[must_use]
pub fn preempt_callback() -> Option<extern "C" fn(CpuId)> {
    PREEMPT_CALLBACK_FN.load()
}

/// Invoke the installed U-mode-preemption callback for `cpu`, if any.
///
/// Called from the trap path for **any** interrupt taken from U-mode (the
/// saved `sstatus.SPP == 0`) — a timer tick, a directed reschedule IPI, or
/// a device (external) interrupt — **after** its source's handler has
/// acknowledged the pending bit (or re-armed the SBI timer), so no
/// interrupt line is pending while the callback context-switches away. The
/// installed callback consults the per-hart need-resched latch and only
/// switches away when a reschedule is actually owed. A build that armed
/// the timer without installing the callback keeps cooperative scheduling
/// — the tick is pure accounting (fail-safe).
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub(crate) fn on_u_mode_preempt_point(cpu: CpuId) {
    if let Some(cb) = PREEMPT_CALLBACK_FN.load() {
        cb(cpu);
    }
}

/// Arm this hart's SBI timer to the absolute deadline `due`, or disarm it
/// for none. The SBI timer compares against an absolute `time`, so a deadline
/// already passed fires at once. Inert off the freestanding target.
fn arm(due: Option<u64>) {
    #[cfg(all(target_arch = "riscv64", target_os = "none"))]
    crate::sbi::set_timer(due.unwrap_or(u64::MAX));
    #[cfg(not(all(target_arch = "riscv64", target_os = "none")))]
    let _ = due;
}

#[cfg(test)]
fn clear_for_tests() {
    TIMER_CALLBACK_FN.clear();
    IPI_CALLBACK_FN.clear();
    PREEMPT_CALLBACK_FN.clear();
}

/// Arm the supervisor timer **one-shot** to fire once `ticks_from_now`
/// `time`-CSR ticks ahead, then leave it effectively unarmed.
///
/// Programs the absolute SBI timer at `read_time() + ticks_from_now`
/// (clamped to at least one tick), with **no** periodic re-arm: the Arch HAL
/// timer's relative arm. The scheduler arms through the hart's one-shot
/// ([`ONE_SHOTS`]) instead. `sie.STIE` must already be enabled (done by
/// [`init_local_preempt`]).
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub fn arm_oneshot(ticks_from_now: u64) {
    let deadline = crate::kernel_arch::read_time().wrapping_add(ticks_from_now.max(1));
    crate::sbi::set_timer(deadline);
}

/// Disarm the supervisor timer so no further interrupt fires until it is
/// next armed.
///
/// RISC-V has no "stop the timer" SBI call; setting the deadline to
/// `u64::MAX` clears the pending `sip.STIP` (the SBI `set_timer`
/// side-effect) and schedules the next interrupt so far out it never
/// arrives in any realistic uptime — so a CPU running a sole runnable
/// task takes no timer ticks. `sie.STIE`
/// stays enabled so a subsequent [`arm_oneshot`] fires normally.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub fn disarm() {
    crate::sbi::set_timer(u64::MAX);
}

/// Initialise supervisor-timer preemption on the calling hart.
///
/// Records the hart `cpu` and the per-quantum `interval_ticks` (the value
/// the scheduler's one-shot is later armed to) and enables `sie.STIE`,
/// but **leaves the timer disarmed** (`set_timer(u64::MAX)`): TAIRiX is
/// tickless, so the timer is armed only to a deadline the hart's one-shot is
/// owed, through [`crate::kernel_arch::RiscvArch`]'s `set_preemption` and
/// `set_wakeup` (`NO_HZ`). The function does **not**
/// set `sstatus.SIE`; the caller enables global interrupts (via
/// [`crate::trap::init_traps`]) once it is ready to take ticks — matching
/// the x86_64 `init_local_preempt` / `sti` split.
///
/// # Errors
///
/// [`NoOneShot`](tairix_arch_api::wakeup::NoOneShot) where the hart has no published one-shot, its timer left
/// untouched.
///
/// # Safety
///
/// * `cpu` must be the calling hart's `CpuId`.
/// * The timer callback must already be installed via
///   [`set_timer_callback`].
/// * Setting `sie.STIE` makes the hart take supervisor timer interrupts;
///   the caller must have installed the trap vector first.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub unsafe fn init_local_preempt(
    cpu: CpuId,
    interval_ticks: u64,
) -> Result<(), tairix_arch_api::wakeup::NoOneShot> {
    ONE_SHOTS.start(cpu, interval_ticks)?;
    // Leave the timer disarmed; the scheduler arms the first one-shot on
    // its next dispatch onto a contended CPU (tickless).
    disarm();
    // SAFETY: setting `sie.STIE` enables supervisor timer interrupts;
    // it has no memory side effects beyond the named CSR. The caller's
    // contract guarantees the trap vector and callback are installed.
    unsafe {
        core::arch::asm!("csrs sie, {}", in(reg) SIE_STIE, options(nostack));
    }
    Ok(())
}

/// Handle a supervisor timer interrupt: acknowledge it (clearing the
/// pending `sip.STIP`) and dispatch the (observation-only) scheduler-tick
/// callback.
///
/// TAIRiX is tickless: the CPU's one-shot spends the quantum and any wakeup
/// the fire satisfied, and re-arms the timer to a later wakeup still owed or
/// disarms it (`set_timer(u64::MAX)`), either of which clears `sip.STIP` so
/// the trap does not re-fire at once. The scheduler arms the next quantum on
/// its next dispatch. The *preemption* of the running U-mode task is driven
/// separately by [`on_u_mode_preempt_point`].
///
/// Called only from [`crate::trap`]'s S-mode handler, with interrupts
/// disabled (hardware cleared `sstatus.SIE` on trap entry).
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub(crate) fn on_timer_interrupt(cpu: CpuId) {
    use tairix_arch_api::Timer;
    // Re-arming the deadline still owed also clears the pending `sip.STIP`,
    // so the trap deasserts; the scheduler arms the next quantum on its own
    // next dispatch.
    if ONE_SHOTS.fire(cpu, crate::kernel_arch::read_time()) {
        // Through the HAL timer surface, so the callback is invoked in one
        // place.
        crate::timer_hal::TimerHal::new().dispatch_tick(cpu);
    }
}

/// Enable supervisor software interrupts (`sie.SSIE`) on the calling
/// hart so a delivered SBI IPI traps here.
///
/// Like [`init_local_preempt`], this does **not** set `sstatus.SIE`; the
/// caller enables global interrupts once ready.
///
/// # Safety
///
/// Setting `sie.SSIE` makes the hart take supervisor software
/// interrupts; the caller must have installed the trap vector
/// ([`crate::trap::init_traps`]) and the IPI callback
/// ([`set_ipi_callback`]) first.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub unsafe fn enable_ipi() {
    // SAFETY: setting `sie.SSIE` enables supervisor software interrupts;
    // it has no memory side effects beyond the named CSR.
    unsafe {
        core::arch::asm!("csrs sie, {}", in(reg) SIE_SSIE, options(nostack));
    }
}

/// Handle a delivered IPI (a supervisor software interrupt) on hart `cpu`:
/// acknowledge it by clearing `sip.SSIP`, then invoke the installed IPI
/// callback.
///
/// Called only from [`crate::trap`]'s S-mode handler, with interrupts
/// disabled. The acknowledge happens first so a fresh IPI arriving
/// during the callback re-pends `SSIP` and is serviced on the next trap
/// rather than being lost.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub(crate) fn on_software_interrupt(cpu: CpuId) {
    // SAFETY: clearing `sip.SSIP` acknowledges the pending IPI; the CSR
    // write has no other memory side effects. (`set_timer` clears
    // `sip.STIP` for the timer; the software bit must be cleared
    // explicitly because no SBI call does it.)
    unsafe {
        core::arch::asm!("csrc sip, {}", in(reg) SIP_SSIP, options(nomem, nostack));
    }
    // A cross-CPU stop request turns this delivered IPI into a one-way halt.
    // Two callers latch it: the pre-boot Supervisor's whole-RAM takeover,
    // which needs every other hart down before it parks on the boot root and
    // sweeps memory, and a fatal kernel report, whose dying hart must not leave
    // peers running over state it abandoned. `SSIP` was just cleared above, so
    // the software interrupt is hardware-acknowledged; acknowledge to the
    // requester's bounded handshake that this hart is down, then park masked
    // (`sstatus.SIE = 0`) and memory-free forever, never returning to run the
    // scheduler again.
    if tairix_arch_api::quiesce_stop_requested(cpu) {
        tairix_arch_api::quiesce_acknowledge(cpu);
        crate::kernel_arch::halt_current_hart();
    }
    if let Some(cb) = IPI_CALLBACK_FN.load() {
        cb(cpu);
    }
}

/// Serialises the host tests that touch this module's process-global slots:
/// the preempt suite, which writes the calling hart's, and any test reading
/// them through the port, such as the Arch HAL conformance vertical's
/// quantum. Lives here so both files share one lock (no flaky tests).
#[cfg(test)]
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquire the shared host-test serialisation lock. A panicking sibling must
/// not wedge the rest, so a poisoned lock is recovered.
#[cfg(test)]
pub(crate) fn test_state_lock() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
#[path = "preempt_tests.rs"]
mod tests;
