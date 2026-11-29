//! Per-CPU pending-preemption latch: the bridge between a timer tick the
//! kernel could not act on immediately and the next point it safely can.
//!
//! The kernel is non-preemptible: a one-shot preemption tick taken while
//! the CPU is in kernel mode (mid-syscall, or in a kernel kthread) must
//! never context-switch away from a half-completed kernel critical
//! section, so the ports' IRQ paths preempt only a tick taken from user
//! mode. Before this latch existed, a quantum that expired *inside* a
//! syscall was silently lost — the fired one-shot was disarmed, nothing
//! recorded that the running task's turn was over, and the task returned
//! to user mode with no timer armed, free to run unpreempted until its
//! next voluntary yield. A task that regularly sat in syscalls (a shell
//! tool walking the filesystem, a process writing the console) could
//! therefore starve every competitor: cooperative scheduling in
//! preemptive clothing.
//!
//! The latch closes that hole with three sites, all on this CPU:
//!
//! * **Set** — the per-tick callback every port's timer IRQ path invokes
//!   on every fired one-shot calls [`note_preempt_tick`]. Latching is
//!   pure accounting (one atomic store), so it is safe on a tick taken
//!   in kernel mode.
//! * **Consume** — when a syscall completes, the production dispatch
//!   hook calls [`take_preempt_pending`]; a latched tick converts the
//!   syscall's ordinary return into the same suspend-back-to-scheduler
//!   path a `yield` syscall takes, so the expired turn is honoured at
//!   the first safe boundary. The running task can now overrun its
//!   quantum by at most the remainder of one bounded syscall, never
//!   indefinitely. The shared return to user mode then looks once more
//!   with interrupts masked ([`settle_before_user`]), so neither latch
//!   set after that decision waits for the next interrupt.
//! * **Retire** — every dispatch decision is made through
//!   [`dispatcher_step`], which retires both latches before the policy
//!   decides: the decision supersedes whatever the outgoing task left, so
//!   a user-mode tick that already preempted it cannot also yield the task
//!   switched in next.
//!
//! A tick is latched whether the one-shot fired for a preemption quantum
//! or for a blocking-wait wakeup: both mean the scheduler may have newly
//! runnable work, and the user-mode path already yields on either (the
//! ports preempt on every user-taken timer tick). The next dispatch
//! re-evaluates and re-arms, so an unnecessary yield costs one bounded
//! scheduler round-trip and is never wrong; a *missed* expiry is the
//! starvation defect this module exists to prevent.
//!
//! # The forced-yield latch (a monopolising lone user task)
//!
//! The tick latch above is competitor-gated: a *lone* runnable user task
//! with no competitor and nothing pending is deliberately left running,
//! because rescheduling to the same sole task only churns the
//! address-space/TLB switch. That is correct for scheduling, but it means
//! a CPU-bound user task that never issues a syscall never returns to the
//! dispatch loop at all: its per-dispatch housekeeping (the deferred-wake
//! and console-transmit drains) and its progress/liveness heartbeats stop,
//! and the task withholds the CPU indefinitely — the monopolisation the
//! charter forbids.
//!
//! A second, *un-gated* latch closes that hole. The lockup watchdog calls
//! [`request_forced_yield`] when it observes an `Active` CPU whose
//! scheduler progress has been stale past a monopoly guard, from both of
//! the per-CPU interrupts that may still be running there: its
//! non-maskable cadence sample and its maskable preemption tick. Either
//! preemption point then honours it by suspending the task back to the
//! dispatcher unconditionally (no competitor required), so the dispatch
//! loop runs one iteration — stamping progress, draining housekeeping —
//! before re-dispatching the task. It arms no new periodic timer: it rides
//! an interrupt already firing on that CPU, so the tickless invariant is
//! untouched.
//!
//! Two request paths are not redundancy for its own sake. The cadence is
//! the only channel that survives a CPU that has stopped taking maskable
//! interrupts; the tick is the only one that survives a CPU whose cadence
//! has died — and a dead cadence also kills the guard that rides it, so
//! without the tick path a core in exactly that state monopolises itself
//! unopposed.
//!
//! A **delivered reschedule IPI** takes the same un-gated latch
//! ([`crate::traps::on_reschedule_ipi`]), because it is not a quantum
//! expiring but a decision another CPU has already taken about this one:
//! work placed on its queue, or the task running on it told to die or to
//! give up its slot. Judging it against "has this CPU a competitor" dropped
//! precisely the case its senders send it for — a lone CPU-bound victim,
//! whose death then waited on the monopoly guard above rather than on the
//! nudge the kill path had already issued for it.
//!
//! # The in-kernel boundary (long in-kernel work)
//!
//! Both latches above are consumed on the way back to *user* mode, so they
//! bound how long a **user** task withholds a CPU. Kernel-side work has no
//! such return: an in-kernel service kthread that drains request after
//! request, and any kernel loop that issues one bounded operation after
//! another (a filesystem read walking a large file span by span), stays
//! inside a single dispatched body for as long as its work lasts. Nothing
//! it does is individually unbounded, and none of it busy-waits: a slow
//! device parks the body and the dispatcher runs. But when the device is
//! *fast* — an emulated virtio queue, an `NVMe` namespace whose completion is
//! already in the ring by the time the driver first polls — no operation
//! ever has to wait, so the body runs to completion without a single return
//! to the dispatch loop. The whole burst then executes with the dispatch
//! loop's housekeeping and heartbeats suspended and every other runnable
//! task on that CPU stalled behind it, which the lockup watchdog reports as
//! an in-kernel stall once the burst outlasts its threshold.
//!
//! [`yield_if_owed`] is the boundary that bounds it: in-kernel code calls it
//! between units of work, and it makes exactly the decision [`preempt_current`]
//! makes at the return-to-user point — both go through the one private
//! `honour_owed`, so the two can never drift apart: honour a forced yield
//! outright, reschedule a tick when this CPU owes a switch, otherwise keep a
//! non-tickless policy's deadline alive.
//! A caller may only place it where suspending is already sound (no spin lock
//! held); at a point the same code path can already park on a slow device, it
//! is sound by construction.
//!
//! # Wakes an interrupt only flagged
//!
//! A device or timer interrupt cannot take the wait-queue or scheduler locks
//! the code it interrupted may hold, so it only flags its wake. Both
//! boundaries perform those wakes first: left for the dispatcher, a completion
//! waited on whatever the interrupted CPU ran — a lone user task on a tickless
//! core, for as long as it ran.

use core::panic::Location;
use core::sync::atomic::Ordering;

use tairix_kernel_sched_api::{CpuId, SchedResult, SchedulerArch, SchedulerPolicy, StepOutcome};
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_sync::once::OnceCell;

use crate::audit::{emit, AuditEvent};
use crate::cpu_state;
use crate::dispatch_slot::RescheduleAction;
use crate::kthread::reschedule_current;
use crate::waitq::{wait_now_ns, LATE_WAKE_NS};

/// Where a preemption boundary is reached: the in-kernel site calling
/// [`yield_if_owed`], or [`None`] on the return to user mode.
type Site = Option<&'static Location<'static>>;

/// A scheduler-backed query the policy-neutral preempt path uses to decide
/// whether a fired tick actually owes a context switch: does `cpu` have a
/// runnable task *other* than the one currently running there — a
/// competitor the running task must be preempted for?
///
/// `kernel/core` is the one place that names the concrete scheduler policy
/// (the modularity contract), so it installs this once at boot over the live
/// scheduler and the preempt path asks through it without naming the policy.
pub trait PreemptCompetitor: Sync {
    /// `true` if `cpu` has at least one runnable task besides the one it is
    /// currently running (an out-of-range `cpu` reports `false`).
    fn has_runnable_competitor(&self, cpu: CpuId) -> bool;

    /// After a fired tick that does not lead to a dispatch, keep a
    /// *non-tickless* policy's fixed-frequency tick alive on `cpu` by
    /// re-arming its quantum. This covers both a lone runnable task with
    /// nothing pending and a failed immediate suspension: neither path
    /// reaches the dispatch that normally arms the next deadline. The CPU
    /// therefore keeps re-checking its run queue at the steady HZ cadence
    /// and promptly picks up work later
    /// enqueued here *without* an IPI — a task drained back from overflow,
    /// a rebalance. Re-arms only the timer; it never reschedules-to-self,
    /// so it incurs none of the address-space/TLB churn a gratuitous
    /// switch would. A *tickless* policy (EEVDF, MLFQ) implements this as
    /// a no-op, so a quiet core still takes no ticks.
    fn keep_periodic_tick(&self, cpu: CpuId);

    /// Mask the calling CPU's interrupts, for the last look at its
    /// reschedule latches before it returns to user mode: a latch set after
    /// that look would otherwise wait for the next interrupt, which a lone
    /// task on a tickless core may not take for a long time. The return to
    /// user mode unmasks them.
    fn mask_interrupts(&self);
}

/// The installed competitor gate, or `None` before the boot path wires it.
///
/// Set once per boot ([`install_competitor_gate`]). Before it is set (host
/// tests, early boot) the preempt path treats every tick as owing a
/// reschedule, preserving the pre-gate always-reschedule behaviour.
static COMPETITOR_GATE: OnceCell<&'static dyn PreemptCompetitor> = OnceCell::new();

/// Install the scheduler-backed [`PreemptCompetitor`] gate. Idempotent by
/// policy: the boot path installs exactly one; a later call is a benign
/// no-op.
pub fn install_competitor_gate(gate: &'static dyn PreemptCompetitor) {
    let _ = COMPETITOR_GATE.set(gate);
}

/// The competitor gate the preempt path currently consults.
///
/// In production this is the boot-installed [`COMPETITOR_GATE`]. Under
/// `cfg(test)` a per-thread override (installed by a test that must
/// observe gate routing) takes precedence, so the process-wide set-once
/// gate a *parallel* boot-phase test may have installed cannot mask the
/// gate the current test is exercising. The override is thread-local, so
/// it never perturbs a gate any other test thread is using.
fn active_gate() -> Option<&'static dyn PreemptCompetitor> {
    #[cfg(test)]
    if let Some(gate) = tests::test_gate() {
        return Some(gate);
    }
    COMPETITOR_GATE.get().ok().flatten().copied()
}

/// Whether `cpu` currently owes a reschedule when a tick fires: a runnable
/// competitor exists, or interrupt-context work (a device-IRQ deferred
/// wake, a queued foreground signal) is waiting for the dispatch loop to
/// drain it. Absent the gate, defaults to `true` (always reschedule).
fn reschedule_owed(cpu: CpuId) -> bool {
    let competitor = active_gate().is_none_or(|gate| gate.has_runnable_competitor(cpu));
    competitor
        || crate::waitq::has_pending_deferred_wake()
        || crate::waitq::timed_wake_due()
        || crate::procsignal::has_pending_foreground()
}

/// Keep a non-tickless policy's periodic tick alive on `cpu` after a
/// fired tick that did not owe a switch (see
/// [`PreemptCompetitor::keep_periodic_tick`]). Routed through the
/// installed gate so the preempt path never names the concrete policy; a
/// no-op before the gate is wired (early boot / host tests), where the
/// dispatch loop still re-arms on its next step.
fn keep_periodic_tick(cpu: CpuId) {
    if let Some(gate) = active_gate() {
        gate.keep_periodic_tick(cpu);
    }
}

/// Record that `cpu`'s one-shot timer fired, so the task running there
/// owes the scheduler a reschedule at its next preemption point.
///
/// Called from the ports' per-tick timer callbacks on **every** fired
/// one-shot, regardless of the interrupted privilege level. Pure
/// accounting — it never context-switches — so it is safe from interrupt
/// context with the kernel mid-operation. An out-of-range `cpu` is
/// dropped rather than indexing out of bounds (fail closed).
pub fn note_preempt_tick(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state.preempt_pending.store(true, Ordering::Release);
    }
    // Piggy-back the live-core-frequency estimator on this per-CPU periodic
    // point: it reads the calling CPU's core/reference counters and divides
    // the deltas since the previous tick (pure accounting, no blocking). Off
    // the context-switch hot path and taken only when the port drives a
    // core-clock source.
    crate::cpufreq::sample(cpu);
}

/// Consume `cpu`'s pending-preemption latch: `true` exactly once per
/// latched tick.
///
/// Called by the syscall dispatch hook after a syscall completes; a
/// `true` return obliges the caller to suspend the current task back to
/// the scheduler (the involuntary analogue of a `yield` syscall) before
/// returning to user mode. An out-of-range `cpu` reports `false`
/// (fail closed: no phantom reschedule for a CPU with no slot).
#[must_use]
pub fn take_preempt_pending(cpu: CpuId) -> bool {
    cpu_state::get(cpu).is_some_and(|state| state.preempt_pending.swap(false, Ordering::AcqRel))
}

/// Request a **forced** yield-to-scheduler for the task currently running
/// on `cpu`, even when it is the only runnable task there.
///
/// Two issuers. The watchdog calls it for an `Active` CPU that has withheld
/// itself from the scheduler past the monopoly-guard window, from both of the
/// per-CPU interrupt paths that can still be running there (its non-maskable
/// cadence sample and its maskable preemption tick). A delivered reschedule
/// IPI ([`crate::traps::on_reschedule_ipi`]) calls it because its sender has
/// already decided this CPU must re-enter its dispatcher — new work on its
/// queue, or the task running here told to die or to release its slot.
///
/// Unlike [`note_preempt_tick`], the yield this requests is **not** gated on a
/// runnable competitor: its purpose is precisely to return a lone
/// CPU-bound task to the dispatcher so the dispatch loop's housekeeping
/// (deferred-wake drain, console-transmit drain) and its progress/liveness
/// heartbeats run again — the guarantee that a runnable task can never
/// monopolise a CPU by refusing to yield. It arms no new timer; it rides
/// an interrupt already firing on the CPU, so the tickless invariant is
/// preserved. Pure accounting (one atomic store); an out-of-range `cpu` is
/// dropped (fail closed).
///
/// The request is only *latched* here. It is acted on at the next
/// preemption point the CPU reaches — the port's return-to-user callback
/// ([`preempt_current`]) or an in-kernel boundary ([`yield_if_owed`]) — so
/// the kernel is never preempted mid-operation.
pub fn request_forced_yield(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state.force_yield.store(true, Ordering::Release);
    }
}

/// Consume `cpu`'s forced-yield latch: `true` exactly once per request.
#[must_use]
fn take_forced_yield(cpu: CpuId) -> bool {
    cpu_state::get(cpu).is_some_and(|state| state.force_yield.swap(false, Ordering::AcqRel))
}

/// Count one involuntary preemption against `cpu`. An out-of-range `cpu`
/// is dropped, so no phantom count lands for a CPU with no slot.
fn count_preemption(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state.preemptions.fetch_add(1, Ordering::Relaxed);
    }
}

/// Act on a tick already consumed from `cpu`'s latch: suspend the task
/// running there back to the scheduler when a switch is owed, else keep a
/// non-tickless policy's periodic deadline alive.
///
/// The single definition of what a latched tick *means*, shared by the
/// ports' return-to-user preempt point ([`preempt_current`]) and the
/// in-kernel boundary ([`yield_if_owed`]) so the two can never drift into
/// different preemption policies.
///
/// A fired tick owes a context switch only when it would change what runs:
/// a runnable competitor to switch to, or interrupt-context work (a
/// device-IRQ deferred wake, a queued foreground signal) waiting for the
/// dispatch loop to drain it. A lone runnable task with nothing pending is
/// left running — the periodic tick still fired, but rescheduling to the
/// *same* sole task every quantum has no scheduling effect and only churns
/// the per-dispatch user-address-space switch, which starves the task's own
/// forward progress: a tick preempts only when a competitor should run.
///
/// Where no switch happens, a non-tickless policy's periodic deadline is
/// re-armed: without it a CPU whose lone task keeps running would fall
/// silent and strand work later enqueued there (a task drained back from
/// overflow, a rebalance) until an IPI arrived. Re-arming only the timer
/// avoids the reschedule-to-self address-space/TLB churn; a tickless policy
/// no-ops, so a quiet core keeps taking no ticks.
///
/// Returns `true` if a task was suspended (and the preemption counted).
#[must_use]
fn honour_latched_tick(cpu: CpuId, site: Site) -> bool {
    if !reschedule_owed(cpu) {
        keep_periodic_tick(cpu);
        return false;
    }
    if !yield_cpu(cpu, site) {
        // The fired one-shot was consumed, but no dispatcher ran to arm a
        // replacement quantum. Restore a non-tickless policy's periodic
        // deadline before returning; otherwise this CPU can resume a busy
        // task with no future preemption interrupt.
        keep_periodic_tick(cpu);
        return false;
    }
    count_preemption(cpu);
    true
}

/// Honour the running CPU's pending-preemption latch from **in-kernel**
/// code, at a boundary between units of work where suspending is sound.
///
/// The in-kernel counterpart of [`preempt_current`]: same latches, same
/// `honour_latches` policy, a different safe point. An in-kernel
/// body never passes through a return-to-user preempt point, so without
/// this a kernel loop that issues one bounded operation after another —
/// a service kthread draining its request queue, a filesystem read walking
/// a large file — holds its CPU for as long as its work lasts whenever the
/// device is fast enough that no operation has to wait. Calling this
/// between units caps that at one unit: the dispatcher regains the CPU,
/// stamps its heartbeats, drains its housekeeping, and runs whatever else
/// is runnable before the body resumes where it left off.
///
/// It is *not* a busy-yield: nothing is given up unless this CPU's quantum
/// tick has already fired and the CPU owes a switch, or the watchdog has
/// forced a yield, so an uncontended burst costs two atomic swaps per unit
/// and never a context switch.
///
/// Honouring the forced yield here is what covers a body that never
/// returns to user mode: an in-kernel loop passes no return-to-user preempt
/// point, so this is the only boundary at which a monopoly it has taken can
/// be broken.
///
/// The CPU is resolved here rather than passed in, because the only CPU an
/// in-kernel body can yield is the one it is running on; a call before the
/// scheduler hook exists (early boot, host tests) reports `false` and
/// suspends nothing.
///
/// The **caller** owns placement: suspend only where no spin lock is held.
/// A point on a path that can already park waiting for a slow device is
/// sound by construction, because that park suspends the same body in the
/// same place.
///
/// Returns `true` if the body was suspended and has since been resumed,
/// `false` if nothing was owed or no resumable task is published (the
/// fail-closed [`reschedule_current`] return — early boot, or a stray call
/// from a context the dispatcher does not own).
///
/// A body resumed a quarter of a second or more after it yielded is recorded
/// ([`AuditEvent::KernelYieldLate`]) under the site that called this.
#[must_use]
#[track_caller]
pub fn yield_if_owed() -> bool {
    let site = Location::caller();
    current_cpu().is_some_and(|cpu| honour_owed(cpu, Some(site)))
}

/// Make one dispatch decision on `cpu`: retire both reschedule latches the
/// outgoing task left, then step `scheduler`.
///
/// Retiring first means a latch set before the decision cannot yield the task
/// it switches in — that task starts its quantum, and its monopoly-guard
/// window, clean — while one set after it is honoured: a wake placed here, or
/// a quantum the policy armed inside the step that expires before the task
/// reaches user mode. Retiring any later, in the task shim, would erase
/// exactly those. The kernel's dispatch loop makes every decision through
/// here, as must any harness loop standing in for it.
///
/// # Errors
/// Whatever the policy's [`SchedulerPolicy::step`] reports.
pub fn dispatcher_step<A, P>(scheduler: &P, cpu: CpuId) -> SchedResult<StepOutcome>
where
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
{
    retire_reschedule_latches(cpu);
    scheduler.step(cpu)
}

/// Retire both of `cpu`'s reschedule latches. An out-of-range `cpu` is a
/// no-op.
fn retire_reschedule_latches(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state.preempt_pending.store(false, Ordering::Release);
        state.force_yield.store(false, Ordering::Release);
    }
}

/// Honour `cpu`'s pending-preemption latch by suspending the user task
/// currently running there back to the scheduler, counting the
/// preemption when one is performed.
///
/// This is the single definition of the involuntary-preemption action
/// every architecture's return-to-user preempt callback invokes, so the
/// "consult the latch, reschedule if owed, count it" logic lives in one
/// place rather than duplicated per port. It reschedules **only** when
/// this CPU owes one ([`take_preempt_pending`] is set): an interrupt that
/// woke nothing returns straight to user mode with no gratuitous context
/// switch. When a reschedule is owed it suspends the running task with
/// [`RescheduleAction::Yield`] — the involuntary analogue of a `yield`
/// syscall — so the scheduler picks the next runnable task (giving
/// EEVDF-ordered time-slicing and running the woken-work drain).
///
/// Returns `true` if a task was preempted (and the counter advanced),
/// `false` if nothing was owed or no resumable user task is published on
/// `cpu` (the fail-closed [`reschedule_current`] return, e.g. a stray
/// invocation with none switched in). The counter advances only on a real
/// suspension, never on a spurious call.
#[must_use]
pub fn preempt_current(cpu: CpuId) -> bool {
    honour_before_user(cpu)
}

/// Honour the calling CPU's reschedule latches before it enters user mode —
/// returning from a syscall or a resolved fault, or a thread's first entry —
/// leaving its interrupts masked for the entry.
///
/// A syscall body runs with interrupts on, so a reschedule IPI — a wake
/// placed here, a stop or kill of this task — is latched while it runs and
/// only a look made with interrupts masked is sure to see the last of them.
/// Missed, it waits for the next interrupt, which a lone task on a tickless
/// core may not take for a long time.
pub fn settle_before_user() {
    mask_interrupts();
    if let Some(cpu) = current_cpu() {
        let _ = honour_before_user(cpu);
    }
}

/// Honour what `cpu` owes until nothing is, masking interrupts again after
/// each switch back in — which may resume the task on another CPU, and with
/// them on — so the last look is made masked. Returns whether a task was
/// suspended.
fn honour_before_user(mut cpu: CpuId) -> bool {
    let mut suspended = false;
    while honour_owed(cpu, None) {
        suspended = true;
        mask_interrupts();
        match current_cpu() {
            Some(now) => cpu = now,
            None => break,
        }
    }
    suspended
}

fn mask_interrupts() {
    if let Some(gate) = active_gate() {
        gate.mask_interrupts();
    }
}

/// The calling CPU, once the wait hook that names it is installed.
pub(crate) fn current_cpu() -> Option<CpuId> {
    crate::waitq::wait_arch().and_then(crate::waitq::WaitQueueArch::current_cpu)
}

/// Perform the wakes interrupts only flagged, then act on `cpu`'s latches:
/// the one decision both preemption boundaries make, reached at `site`.
/// Returns whether the task was suspended.
fn honour_owed(cpu: CpuId, site: Site) -> bool {
    gives_way_to_interrupt_work(cpu, drain_flagged_wakes(), site) || honour_latches(cpu, site)
}

/// Give `cpu` up when the wakes just performed (`woke`) left it a competitor,
/// or a foreground signal waits for the dispatcher to deliver it.
///
/// Neither waits for a tick: a lone task on a tickless core may not take one
/// for seconds, and until then the woken task, or the `^C` aimed at this one,
/// waited behind it.
fn gives_way_to_interrupt_work(cpu: CpuId, woke: bool, site: Site) -> bool {
    let owed = (woke && active_gate().is_none_or(|gate| gate.has_runnable_competitor(cpu)))
        || crate::procsignal::has_pending_foreground();
    if !owed || !yield_cpu(cpu, site) {
        return false;
    }
    count_preemption(cpu);
    true
}

/// Yield the task running on `cpu` to its dispatcher, recording a kernel
/// body at `site` resumed [`LATE_WAKE_NS`] or more later. The clock is read
/// only on this path, never on a boundary that owes nothing.
fn yield_cpu(cpu: CpuId, site: Site) -> bool {
    let Some(site) = site else {
        return reschedule_current(cpu, RescheduleAction::Yield);
    };
    let yielded_at = wait_now_ns();
    let yielded = reschedule_current(cpu, RescheduleAction::Yield);
    if let (true, Some(yielded_at), Some(now)) = (yielded, yielded_at, wait_now_ns()) {
        report_late_yield(
            crate::audit::kernel_sink(),
            site,
            now.saturating_sub(yielded_at),
        );
    }
    yielded
}

/// Record a kernel body at `site` resumed `late_ns` after yielding, when that
/// is [`LATE_WAKE_NS`] or more.
fn report_late_yield(sink: Option<&dyn Sink>, site: &'static Location<'static>, late_ns: u64) {
    let Some(sink) = sink.filter(|_| late_ns >= LATE_WAKE_NS) else {
        return;
    };
    emit(
        sink,
        Level::Warn,
        AuditEvent::KernelYieldLate,
        &[
            Field {
                key: "site",
                value: FieldValue::Str(site.file()),
            },
            Field {
                key: "line",
                value: FieldValue::UnsignedInt(u64::from(site.line())),
            },
            Field {
                key: "late_ms",
                value: FieldValue::UnsignedInt(late_ns / 1_000_000),
            },
        ],
    );
}

/// Perform the wakes device and timer interrupts flagged. A task at either
/// boundary holds no spin lock, so this is as sound a point as the dispatcher.
fn drain_flagged_wakes() -> bool {
    #[cfg(test)]
    {
        tests::scripted_drain()
    }
    #[cfg(not(test))]
    {
        crate::waitq::drain_pending_wakes()
    }
}

/// Consume both of `cpu`'s reschedule latches and act on whichever is set.
///
/// The single definition of what the two latches *mean*, shared by the
/// return-to-user preempt point ([`preempt_current`]) and the in-kernel
/// boundary ([`yield_if_owed`]), so a monopoly is broken at whichever
/// boundary the CPU reaches first and the two can never drift into
/// different policies. Both are consumed on every visit so neither lingers
/// to fire a spurious switch on a later, unrelated preempt point.
///
/// A forced yield is *not* gated on a competitor: it exists precisely to
/// return a lone CPU-bound task to the dispatcher (so the dispatch loop's
/// housekeeping and its progress/liveness heartbeats run again), which a
/// competitor-gated tick would skip. It rides an interrupt already firing
/// on this CPU, so it arms no new timer. A plain tick takes the shared
/// competitor-gated decision.
///
/// Returns `true` if a task was suspended (and the preemption counted).
#[must_use]
fn honour_latches(cpu: CpuId, site: Site) -> bool {
    let tick_pending = take_preempt_pending(cpu);
    if take_forced_yield(cpu) {
        if !yield_cpu(cpu, site) {
            keep_periodic_tick(cpu);
            return false;
        }
        count_preemption(cpu);
        return true;
    }
    tick_pending && honour_latched_tick(cpu, site)
}

/// The number of involuntary preemptions performed on `cpu` since boot.
///
/// An out-of-range `cpu` reports `0` (fail closed: no phantom count for a
/// CPU with no slot).
#[must_use]
pub fn preemption_count(cpu: CpuId) -> u64 {
    cpu_state::get(cpu).map_or(0, |state| state.preemptions.load(Ordering::Relaxed))
}

/// Count one timer interrupt taken on `cpu`.
pub(crate) fn count_tick(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state.ticks.fetch_add(1, Ordering::Relaxed);
    }
}

/// The timer interrupts `cpu` has taken: none while a tickless CPU runs a lone
/// task, which nothing could be switched in for.
#[must_use]
pub fn tick_count(cpu: CpuId) -> u64 {
    cpu_state::get(cpu).map_or(0, |state| state.ticks.load(Ordering::Relaxed))
}

/// The sum of [`preemption_count`] across every CPU slot.
#[must_use]
pub fn total_preemption_count() -> u64 {
    cpu_state::total_preemptions()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicU64;

    /// The calling test, as the in-kernel site reaching a boundary.
    #[track_caller]
    fn here() -> &'static Location<'static> {
        Location::caller()
    }

    struct TestCompetitorGate {
        periodic_rearms: [AtomicU64; crate::cpu_state::TEST_CPUS],
        competitor_queries: [AtomicU64; crate::cpu_state::TEST_CPUS],
    }

    impl TestCompetitorGate {
        const fn new() -> Self {
            Self {
                periodic_rearms: [const { AtomicU64::new(0) }; crate::cpu_state::TEST_CPUS],
                competitor_queries: [const { AtomicU64::new(0) }; crate::cpu_state::TEST_CPUS],
            }
        }

        fn periodic_rearms(&self, cpu: CpuId) -> u64 {
            self.periodic_rearms[cpu as usize].load(Ordering::Relaxed)
        }

        fn competitor_queries(&self, cpu: CpuId) -> u64 {
            self.competitor_queries[cpu as usize].load(Ordering::Relaxed)
        }
    }

    impl PreemptCompetitor for TestCompetitorGate {
        fn has_runnable_competitor(&self, cpu: CpuId) -> bool {
            self.competitor_queries[cpu as usize].fetch_add(1, Ordering::Relaxed);
            true
        }

        fn keep_periodic_tick(&self, cpu: CpuId) {
            self.periodic_rearms[cpu as usize].fetch_add(1, Ordering::Relaxed);
        }

        fn mask_interrupts(&self) {
            MASKS.with(|masks| masks.set(masks.get() + 1));
        }
    }

    static TEST_COMPETITOR_GATE: TestCompetitorGate = TestCompetitorGate::new();

    std::thread_local! {
        /// How many times this test thread's preempt path masked interrupts.
        static MASKS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    }

    // Per-thread competitor-gate override. The process-wide
    // `COMPETITOR_GATE` is set-once, so a parallel boot-phase test that
    // installs the real gate would otherwise make a later
    // `install_competitor_gate` here a no-op and leave this test observing
    // the wrong gate. A thread-local override, consulted first by
    // `active_gate`, isolates each test thread's gate from every other's.
    std::thread_local! {
        static TEST_GATE: core::cell::Cell<Option<&'static dyn PreemptCompetitor>> =
            const { core::cell::Cell::new(None) };
    }

    /// The current thread's competitor-gate override, if one was installed
    /// by [`set_test_gate`]. Read by [`super::active_gate`].
    pub(super) fn test_gate() -> Option<&'static dyn PreemptCompetitor> {
        TEST_GATE.with(core::cell::Cell::get)
    }

    /// Install a competitor gate for the current test thread only.
    fn set_test_gate(gate: &'static dyn PreemptCompetitor) {
        TEST_GATE.with(|g| g.set(Some(gate)));
    }

    // The real drain consumes process-wide flags another test thread may be
    // asserting on, so on the host the boundaries drain a per-thread script.
    std::thread_local! {
        /// Whether this thread's drain reports a wake, and how often it ran.
        static DRAIN: core::cell::Cell<(bool, u32)> = const { core::cell::Cell::new((false, 0)) };
    }

    /// The boundaries' drain on the host: the scripted answer, counted.
    pub(super) fn scripted_drain() -> bool {
        DRAIN.with(|drain| {
            let (woke, runs) = drain.get();
            drain.set((woke, runs + 1));
            woke
        })
    }

    fn script_drain(woke: bool) {
        DRAIN.with(|drain| drain.set((woke, drain.get().1)));
    }

    fn drain_runs() -> u32 {
        DRAIN.with(|drain| drain.get().1)
    }

    #[test]
    fn only_the_timer_counts_a_tick() {
        let cpu = crate::test_boot::claim_cpu();
        let before = tick_count(cpu);
        note_preempt_tick(cpu);
        assert_eq!(tick_count(cpu), before, "a device wake is no tick");
        crate::traps::on_timer_tick(cpu);
        assert_eq!(tick_count(cpu), before + 1);
    }

    #[test]
    fn a_latched_tick_is_consumed_exactly_once() {
        let cpu = crate::test_boot::claim_cpu();
        assert!(!take_preempt_pending(cpu));
        note_preempt_tick(cpu);
        assert!(take_preempt_pending(cpu));
        // Consumed: a second take sees nothing.
        assert!(!take_preempt_pending(cpu));
    }

    #[test]
    fn repeated_ticks_before_the_preemption_point_coalesce() {
        let cpu = crate::test_boot::claim_cpu();
        note_preempt_tick(cpu);
        note_preempt_tick(cpu);
        assert!(take_preempt_pending(cpu));
        assert!(!take_preempt_pending(cpu));
    }

    #[test]
    fn retiring_supersedes_a_latched_tick() {
        let cpu = crate::test_boot::claim_cpu();
        note_preempt_tick(cpu);
        retire_reschedule_latches(cpu);
        assert!(!take_preempt_pending(cpu));
    }

    #[test]
    fn each_cpu_has_its_own_latch() {
        let cpu_a = crate::test_boot::claim_cpu();
        let cpu_b = crate::test_boot::claim_cpu();
        note_preempt_tick(cpu_a);
        assert!(!take_preempt_pending(cpu_b));
        assert!(take_preempt_pending(cpu_a));
    }

    #[test]
    fn an_out_of_range_cpu_fails_closed() {
        let beyond = u32::try_from(crate::cpu_state::TEST_CPUS).expect("test CPU count fits u32");
        note_preempt_tick(beyond);
        assert!(!take_preempt_pending(beyond));
        retire_reschedule_latches(beyond);
        note_preempt_tick(u32::MAX);
        assert!(!take_preempt_pending(u32::MAX));
    }

    /// With no latch set, [`preempt_current`] is a no-op: it neither
    /// reschedules nor advances the count. (In a host test no user
    /// resume handle is published, so even a latched call cannot switch
    /// — the counting-under-real-preemption path is exercised by the
    /// aarch64 QEMU preemption vertical.)
    #[test]
    fn preempt_current_without_a_latch_does_nothing() {
        let cpu = crate::test_boot::claim_cpu();
        assert_eq!(preemption_count(cpu), 0);
        assert!(!preempt_current(cpu));
        assert_eq!(preemption_count(cpu), 0);
    }

    /// A latched tick with no published user task fails closed through
    /// [`reschedule_current`] and does **not** advance the count: the
    /// counter tracks real suspensions only, never a spurious call. CFQ's
    /// periodic tick is restored because no dispatch occurred to arm the
    /// next quantum; otherwise a busy user task could run indefinitely
    /// after this failed suspension.
    #[test]
    fn failed_suspension_keeps_the_periodic_tick_alive() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let rearms_before = TEST_COMPETITOR_GATE.periodic_rearms(cpu);
        note_preempt_tick(cpu);
        assert!(!preempt_current(cpu));
        assert_eq!(preemption_count(cpu), 0);
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
        // The latch was taken even though no switch happened.
        assert!(!take_preempt_pending(cpu));
    }

    #[test]
    fn preemption_count_out_of_range_cpu_reports_zero() {
        assert_eq!(preemption_count(u32::MAX), 0);
    }

    /// The settle before a return to user mode masks interrupts before it
    /// looks and consumes both latches, so a reschedule IPI latched while a
    /// syscall ran — a wake, a stop, a kill — is honoured there rather than
    /// left waiting for the next interrupt.
    #[test]
    fn the_settle_before_user_masks_then_honours_both_latches() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let masked_before = MASKS.with(core::cell::Cell::get);
        crate::traps::on_reschedule_ipi(cpu);
        note_preempt_tick(cpu);

        mask_interrupts();
        assert!(
            !honour_before_user(cpu),
            "no user task to suspend on the host"
        );

        assert_eq!(MASKS.with(core::cell::Cell::get), masked_before + 1);
        assert!(!take_forced_yield(cpu), "the IPI's yield was honoured");
        assert!(!take_preempt_pending(cpu), "and the tick");
    }

    /// A forced yield is consumed exactly once and needs no competitor
    /// gate: it exists precisely to preempt a *lone* task. In a host test
    /// no user resume handle is published, so the suspension fails closed
    /// (the counting-under-real-preemption path is the aarch64 QEMU
    /// vertical), but the latch is still consumed and no phantom count is
    /// recorded.
    #[test]
    fn a_forced_yield_is_consumed_and_needs_no_competitor() {
        let cpu = crate::test_boot::claim_cpu();
        assert!(!take_forced_yield(cpu));
        request_forced_yield(cpu);
        assert!(!preempt_current(cpu));
        assert!(!take_forced_yield(cpu));
        assert_eq!(preemption_count(cpu), 0);
    }

    /// A delivered reschedule IPI takes the **un-gated** latch, never the
    /// competitor-gated tick: its sender has already decided this CPU must
    /// re-enter its dispatcher, so a lone runnable task here must not be
    /// allowed to swallow it. Latching it as a tick left a CPU-bound victim
    /// the kill path had just nudged running until the monopoly guard fired.
    #[test]
    fn a_delivered_reschedule_ipi_requests_an_ungated_yield() {
        let cpu = crate::test_boot::claim_cpu();
        crate::traps::on_reschedule_ipi(cpu);
        assert!(
            !take_preempt_pending(cpu),
            "a directed IPI is not a quantum expiring"
        );
        assert!(
            take_forced_yield(cpu),
            "a directed IPI must request an un-gated yield"
        );
    }

    #[test]
    fn retiring_supersedes_a_forced_yield() {
        let cpu = crate::test_boot::claim_cpu();
        request_forced_yield(cpu);
        retire_reschedule_latches(cpu);
        assert!(!take_forced_yield(cpu));
    }

    fn scheduler_on(cpu: CpuId) -> crate::sched::Scheduler<crate::test_arch::TestArch> {
        let arch = std::sync::Arc::new(crate::test_arch::TestArch::on_cpu(cpu));
        crate::sched::Scheduler::new(crate::sched::SchedulerConfig::defaults_for(cpu + 1), arch)
            .expect("scheduler builds")
    }

    /// The regression for a harness loop that stepped the policy without
    /// retiring: an IPI taken while the CPU idled force-yielded the next task
    /// it dispatched, so a stream of them kept a task from ever reaching user
    /// mode.
    #[test]
    fn a_dispatch_decision_retires_the_latches_left_before_it() {
        let cpu = crate::test_boot::claim_cpu();
        let scheduler = scheduler_on(cpu);
        let inherited = std::sync::Arc::new(core::sync::atomic::AtomicBool::new(true));
        let seen = std::sync::Arc::clone(&inherited);
        scheduler
            .spawn(cpu, crate::sched::Priority::Normal, move |_| {
                let forced = take_forced_yield(cpu);
                let tick = take_preempt_pending(cpu);
                seen.store(forced || tick, Ordering::SeqCst);
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("task admitted");
        note_preempt_tick(cpu);
        request_forced_yield(cpu);
        assert!(matches!(
            dispatcher_step(&scheduler, cpu),
            Ok(StepOutcome::Ran(_))
        ));
        assert!(
            !inherited.load(Ordering::SeqCst),
            "the task switched in must not inherit either latch"
        );
    }

    #[test]
    fn a_latch_set_after_the_decision_is_honoured() {
        let cpu = crate::test_boot::claim_cpu();
        let scheduler = scheduler_on(cpu);
        scheduler
            .spawn(cpu, crate::sched::Priority::Normal, move |_| {
                request_forced_yield(cpu);
                note_preempt_tick(cpu);
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("task admitted");
        assert!(matches!(
            dispatcher_step(&scheduler, cpu),
            Ok(StepOutcome::Ran(_))
        ));
        assert!(take_forced_yield(cpu));
        assert!(take_preempt_pending(cpu));
    }

    /// A forced yield fires even with no competitor and no latched tick —
    /// the whole point is to preempt a lone task the competitor gate would
    /// otherwise leave running.
    #[test]
    fn a_forced_yield_alone_reaches_the_reschedule_path() {
        let cpu = crate::test_boot::claim_cpu();
        // No tick latched, no competitor: without the forced latch this
        // would short-circuit to `false` before any reschedule attempt.
        assert!(!take_preempt_pending(cpu));
        request_forced_yield(cpu);
        // Reaches the (host: fail-closed) reschedule path and consumes the
        // latch; returns false only because no user task is published here.
        assert!(!preempt_current(cpu));
        assert!(!take_forced_yield(cpu));
    }

    /// The in-kernel boundary is free when nothing is owed: an in-kernel loop
    /// that calls it between units of work with no tick latched suspends
    /// nothing and does not disturb the CPU's timer, so an uncontended burst
    /// pays no context switch.
    #[test]
    fn the_in_kernel_boundary_is_free_when_no_tick_is_latched() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let rearms_before = TEST_COMPETITOR_GATE.periodic_rearms(cpu);
        assert!(!take_preempt_pending(cpu));
        assert!(!honour_latches(cpu, Some(here())));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before);
        assert_eq!(preemption_count(cpu), 0);
    }

    /// A tick latched while in-kernel code runs is honoured *at* the
    /// boundary: the latch is consumed there and the reschedule is attempted
    /// through the same policy the return-to-user point applies. Without this
    /// boundary an in-kernel body held its CPU for its whole burst, because
    /// only a return to user mode consumed the latch. In a host test no
    /// resumable task is published, so the suspension fails closed and CFQ's
    /// periodic deadline is restored instead (the real suspension is the
    /// aarch64 QEMU preemption vertical).
    #[test]
    fn a_tick_latched_in_kernel_is_honoured_at_the_boundary() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let rearms_before = TEST_COMPETITOR_GATE.periodic_rearms(cpu);
        note_preempt_tick(cpu);
        assert!(!honour_latches(cpu, Some(here())));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
        // Consumed at the boundary, so the next unit of work starts clean and
        // a single tick cannot yield twice.
        assert!(!take_preempt_pending(cpu));
        assert!(!honour_latches(cpu, Some(here())));
        assert_eq!(preemption_count(cpu), 0);
    }

    /// The boundary yields only the CPU it is called for: a tick latched on
    /// one CPU is never consumed by another CPU's in-kernel loop.
    #[test]
    fn the_in_kernel_boundary_is_per_cpu() {
        let cpu_a = crate::test_boot::claim_cpu();
        let cpu_b = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        note_preempt_tick(cpu_a);
        assert!(!honour_latches(cpu_b, Some(here())));
        assert!(take_preempt_pending(cpu_a));
    }

    /// An out-of-range CPU fails closed: no phantom yield, no rearm.
    #[test]
    fn the_in_kernel_boundary_fails_closed_for_an_unknown_cpu() {
        assert!(!honour_latches(u32::MAX, Some(here())));
    }

    /// A CPU whose scheduler progress has aged past the monopoly guard is
    /// pushed to the reschedule path from the *timer-tick* channel, with no
    /// competitor and no latched tick. This is the wedge the cadence-driven
    /// guard cannot break, because on such a CPU the cadence has stopped
    /// too; the tick is the only issuer left.
    #[test]
    fn an_overdue_cpu_is_forced_to_yield_from_the_tick_channel() {
        const STAMPED_NS: u64 = 1_000;
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let rearms_before = TEST_COMPETITOR_GATE.periodic_rearms(cpu);
        crate::watchdog::set_activity(cpu, crate::watchdog::WatchdogActivity::Active);
        crate::watchdog::note_progress(cpu, STAMPED_NS);
        crate::watchdog::check_stall_at(
            cpu,
            STAMPED_NS + crate::watchdog::DEFAULT_MONOPOLY_YIELD_THRESHOLD_NS,
        );
        // No tick was latched, so reaching the (host: fail-closed) reschedule
        // path — which restores the periodic deadline — is only possible via
        // the forced latch the stall check just set.
        assert!(!take_preempt_pending(cpu));
        assert!(!preempt_current(cpu));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
        // Consumed exactly once: a second visit reaches nothing.
        assert!(!preempt_current(cpu));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
    }

    /// The same forced yield is honoured at the **in-kernel** boundary. A
    /// task wedged in kernel mode never reaches a return-to-user preempt
    /// point, so without this the monopoly could only be broken on a path
    /// it never takes.
    #[test]
    fn a_forced_yield_alone_reaches_the_reschedule_path_in_kernel() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let rearms_before = TEST_COMPETITOR_GATE.periodic_rearms(cpu);
        assert!(!take_preempt_pending(cpu));
        request_forced_yield(cpu);
        // Reaches the (host: fail-closed) reschedule path, which restores the
        // periodic deadline, and consumes the latch exactly once.
        assert!(!honour_latches(cpu, Some(here())));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
        assert!(!honour_latches(cpu, Some(here())));
        assert_eq!(TEST_COMPETITOR_GATE.periodic_rearms(cpu), rearms_before + 1);
    }

    /// A wake an interrupt only flagged is performed on the way back to user
    /// mode with no tick latched, and asks whether it left this CPU a
    /// competitor. Before, it waited on the interrupted task's next syscall
    /// or tick. On the host no task is published, so nothing suspends.
    #[test]
    fn the_return_to_user_performs_a_flagged_wake_without_a_tick() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let queries_before = TEST_COMPETITOR_GATE.competitor_queries(cpu);
        let runs_before = drain_runs();
        script_drain(true);
        assert!(!take_preempt_pending(cpu));
        assert!(!preempt_current(cpu), "no user task to suspend on the host");
        script_drain(false);
        assert_eq!(
            drain_runs(),
            runs_before + 1,
            "the flagged wakes were performed"
        );
        assert_eq!(
            TEST_COMPETITOR_GATE.competitor_queries(cpu),
            queries_before + 1
        );
        assert_eq!(preemption_count(cpu), 0);
    }

    /// The in-kernel boundary performs them through the same decision.
    #[test]
    fn the_in_kernel_boundary_performs_a_flagged_wake() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let queries_before = TEST_COMPETITOR_GATE.competitor_queries(cpu);
        let runs_before = drain_runs();
        script_drain(true);
        assert!(!honour_owed(cpu, Some(here())));
        script_drain(false);
        assert_eq!(drain_runs(), runs_before + 1);
        assert_eq!(
            TEST_COMPETITOR_GATE.competitor_queries(cpu),
            queries_before + 1
        );
    }

    /// A drain that woke nothing asks the scheduler nothing, so an interrupt
    /// with no flagged wake costs the boundary no query.
    #[test]
    fn a_drain_that_woke_nothing_asks_nothing() {
        let cpu = crate::test_boot::claim_cpu();
        set_test_gate(&TEST_COMPETITOR_GATE);
        let queries_before = TEST_COMPETITOR_GATE.competitor_queries(cpu);
        script_drain(false);
        assert!(!honour_owed(cpu, Some(here())));
        assert_eq!(TEST_COMPETITOR_GATE.competitor_queries(cpu), queries_before);
    }

    /// A kernel body resumed at the late-wake bar or later is recorded with
    /// its site; one resumed sooner is not.
    #[test]
    fn a_kernel_yield_resumed_late_is_recorded_and_a_prompt_one_is_not() {
        use crate::test_sink::{with_log_level, TestSink};
        use alloc::string::ToString;

        let sink = TestSink::new();
        let site = here();
        with_log_level(Level::Trace, || {
            report_late_yield(Some(&sink), site, LATE_WAKE_NS - 1);
            report_late_yield(Some(&sink), site, LATE_WAKE_NS);
            report_late_yield(None, site, LATE_WAKE_NS);
        });
        let events = sink.snapshot();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].id, AuditEvent::KernelYieldLate.id());
        assert_eq!(events[0].level, Level::Warn);
        assert_eq!(
            events[0].fields,
            [
                ("site".to_string(), site.file().to_string()),
                ("line".to_string(), site.line().to_string()),
                ("late_ms".to_string(), "250".to_string()),
            ]
        );
    }
}
