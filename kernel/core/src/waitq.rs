//! Generic blocking wait-queue with true park + timed wake (Design D P-2,
//! `plans/PI.md`).
//!
//! A reusable kernel wait primitive: a task registers on a [`WaitQueue`]
//! and *parks* (`RescheduleAction::Park`, off the run queue — no busy
//! yield), and is woken either by an **explicit event**
//! ([`WaitQueue::wake_all`]) or, when it registered with a finite deadline,
//! by the **timed wake** the architecture one-shot drives
//! ([`WaitQueue::sweep`], fed by the per-tick sweep the arch timer ISR
//! runs). The first consumer is the `hw_tree_wait` syscall, whose waiters
//! the [`HW_TREE_WAITQ`] holds and the [`crate::HwTreeSource`] store wakes
//! when the discovered hardware tree changes.
//!
//! # No lost wake-ups
//!
//! The park/unpark race — a wake delivered *after* the waiter last checked
//! its condition but *before* it commits to park — is closed in the
//! scheduler itself: `Scheduler::unpark` of a not-yet-parked task
//! records a wake-pending token that the dispatch loop's `Park` commit
//! consumes, re-readying the task instead of sleeping it. A waiter
//! therefore only ever sleeps through a wake it has *not* yet observed, and
//! always re-checks its condition after every wake, so a finished or
//! timed-out wait returns rather than parks forever.
//!
//! # A registration can be refused
//!
//! Filing a waiter takes the room every index needs before it files anything,
//! so a heap with none refuses the registration ([`WaitRefused`]) with nothing
//! filed and the waiter fails its wait rather than the kernel aborting.
//! Re-arming a filed row, sweeping its deadline and handing a choice on move it
//! in the room it was filed with, so no path that cannot fail needs the heap.
//!
//! # Why an installed arch hook
//!
//! Waking a parked waiter needs the scheduler's `unpark`, the timed sweep
//! needs the monotonic clock, and arming the one-shot needs the arch timer
//! — none of which a global (`'static`) wait-queue can name without
//! depending on the concrete `Scheduler<A>` / arch port. The boot path
//! installs one [`WaitQueueArch`] adapter over the leaked `Scheduler` + arch,
//! and every wake/sweep routes through it; until then the explicit-wake /
//! timed-wake helpers are fail-safe no-ops.
//!
//! A host test build keeps no installed hook: [`wait_arch`] answers each
//! thread from its own claim (`test_boot`), so parallel tests never share
//! one, and a task of a test's `HostBoot` parks through the scheduler's own
//! handshake, blocking until a wake ends the park.

use alloc::sync::Arc;
use core::ops::Bound;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};

use tairix_abi::{Errno, NoticeTopic, ProcId};
use tairix_collections::{OrderedMap, OrderedSet, TryReserveError};
use tairix_inline::ArrayVec;
use tairix_kernel_irq::{Silence, SilenceCause};
use tairix_kernel_sched_api::{CpuId, TaskId};
use tairix_kernel_sec::captable::CapTable;
use tairix_kernel_sec::ProcessId;
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_sync::once::OnceCell;
use tairix_sync::{RwLock, SpinLock};

use crate::aspace::AddressSpaceRegistry;
use crate::audit::{emit, AuditEvent};
use crate::sleeplock::LineRow;

/// Waiters released per acquisition of the queue lock.
///
/// Not a capacity — every wake below loops until its set is exhausted — but
/// the granule that keeps the wake paths allocation-free. Collecting into a
/// `Vec` allocated on every wake, *while holding the queue's spinlock*: it
/// takes the kernel heap's own lock inside this one, and exhaustion aborts
/// through `handle_alloc_error` rather than returning. A wake is exactly the
/// path that must still work when memory is scarce, so it now borrows a
/// stack array instead, sized so a realistic waiter set clears in one round
/// while the lock hold and the stack footprint stay bounded.
const WAKE_BATCH: usize = 32;

/// One batch of waiters to release once the lock is dropped.
///
/// Registrations rather than bare ids, so a wake that does not land can reap
/// the exact row it was taken about — never a later park by the same task.
type WakeBatch = ArrayVec<Registration, WAKE_BATCH>;

/// Sentinel deadline meaning "no timeout": a waiter registered with this
/// value is only ever released by an explicit [`WaitQueue::wake_all`], never
/// by the timed [`WaitQueue::sweep`], and contributes no
/// [`WaitQueue::earliest_deadline`] arming (the one-shot
/// is armed only for a real pending deadline).
pub const NO_DEADLINE: u64 = u64::MAX;

/// How late a woken or yielding task may run before the kernel records it: a
/// healthy kernel runs one in microseconds.
pub(crate) const LATE_WAKE_NS: u64 = 250_000_000;

/// A wait the kernel heap had no room to register: nothing was filed, so the
/// waiter fails its wait rather than park where no wake could find it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WaitRefused;

impl From<TryReserveError> for WaitRefused {
    fn from(_: TryReserveError) -> Self {
        Self
    }
}

impl From<WaitRefused> for Errno {
    fn from(_: WaitRefused) -> Self {
        Self::OutOfMemory
    }
}

/// An insertion into room taken before the change began, which therefore
/// cannot fail.
pub(crate) fn filed<T>(inserted: Result<T, TryReserveError>) {
    let refused = inserted.err();
    debug_assert!(
        refused.is_none(),
        "an insertion outran the room taken for it"
    );
}

/// The kernel-installed hook a [`WaitQueue`] uses to wake a parked waiter,
/// read the monotonic clock, and arm the timed-wake one-shot, without the
/// (global, `'static`) wait-queue naming the concrete `Scheduler<A>` / arch
/// port.
pub trait WaitQueueArch: Sync {
    /// Make the parked task `id` runnable again — the scheduler's
    /// cancellation-safe `Scheduler::unpark`, which records a
    /// wake-pending token if the task has not committed to park yet, so no
    /// wake is lost.
    ///
    /// Returns whether the wake landed. `false` means the task can never run
    /// again (terminal, or an id the scheduler does not know), so a caller
    /// that was *transferring* something to it — a [`SleepLock`] ownership
    /// handoff — must pick another target instead of waiting on a resume that
    /// will not come.
    ///
    /// [`SleepLock`]: crate::SleepLock
    fn unpark(&self, id: TaskId) -> bool;

    /// Monotonic nanoseconds on the calling CPU (the same clock the
    /// `clock_get` syscall and the wait deadlines use).
    fn now_ns(&self) -> u64;

    /// Arm (or clear, with `None`) the calling CPU's timed-wake one-shot to
    /// the nearest pending deadline (`tairix_arch_api::SchedulerArch::set_wakeup`).
    fn set_wakeup(&self, deadline_ns: Option<u64>);

    /// The scheduler task currently switched in on `cpu`, or [`None`] if no
    /// task is running there (or `cpu` is out of range). Used by a blocking
    /// syscall handler that must register the *current* caller on a
    /// [`WaitQueue`] before parking it but is not itself handed the caller's
    /// id (the console-read backing, `crate::console::BlockingConsoleRead`).
    /// The default returns [`None`] so an uninstalled hook (host tests of
    /// unrelated paths) fails closed rather than parking an unknown task.
    fn current_task(&self, cpu: CpuId) -> Option<TaskId> {
        let _ = cpu;
        None
    }

    /// The CPU the caller is currently running on, or [`None`] before a hook
    /// is installed. A blocking primitive that is **not** handed a CPU id
    /// (the [`SleepLock`](crate::SleepLock), reached through a fixed-signature
    /// method that carries no caller context) resolves the current CPU here
    /// to then look up [`current_task`](Self::current_task) and park it. The
    /// default returns [`None`] so an uninstalled hook fails closed rather
    /// than acting on a guessed CPU.
    fn current_cpu(&self) -> Option<CpuId> {
        None
    }

    /// The row the task running on `cpu` stands in a sleeping lock's line
    /// with, made with its thread so a contended acquire never needs the heap,
    /// or [`None`] where no such task runs. The default answers [`None`], so an
    /// uninstalled hook fails closed.
    fn line_row(&self, cpu: CpuId) -> Option<Arc<LineRow>> {
        let _ = cpu;
        None
    }

    /// Stop the task `id` for job control — the scheduler's `stop` — reporting
    /// whether it could. A thread owing a stop at the edge of a kernel body
    /// stops itself through this. The default stops nothing, so an
    /// uninstalled hook fails closed.
    fn stop(&self, id: TaskId) -> bool {
        let _ = id;
        false
    }

    /// End a job-control stop of `id` — the scheduler's `resume` — reporting
    /// whether it could; the default resumes nothing.
    fn resume(&self, id: TaskId) -> bool {
        let _ = id;
        false
    }
}

/// Which condition on a queue a waiter is registered against.
///
/// A queue whose event releases *everyone* on it — a shared latch resolving, a
/// device line firing that every waiter re-checks — leaves every waiter on
/// [`WakeKey::NONE`] and wakes with [`WaitQueue::wake_all`]. A queue that holds
/// waiters of many independent objects instead keys each one, so
/// [`WaitQueue::wake_key`] releases only the waiters an event actually concerns
/// and unrelated objects' waiters stay parked: that is what keeps one shared
/// queue (one deadline index, one timed sweep) from becoming a machine-wide
/// thundering herd.
///
/// Keys are minted inside this crate, never supplied by a caller: from a
/// monotonic counter, or on a queue that holds one kind of object from that
/// object's own kernel identity, so two live objects can never collide on one.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct WakeKey(u64);

impl WakeKey {
    /// The unkeyed condition: the whole queue.
    pub const NONE: Self = Self(0);

    /// A keyed condition from a minted, never-reused identity.
    pub(crate) const fn new(id: u64) -> Self {
        Self(id)
    }
}

/// One registered waiter's bookkeeping: its FIFO arrival sequence and the
/// absolute monotonic-ns deadline at which the timed sweep releases it
/// ([`NO_DEADLINE`] = never by timeout).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Waiter {
    /// Monotonic arrival order. The oldest waiter (smallest `seq`) is the
    /// FIFO head that [`WaitQueue::wake_one`] releases, so repeated
    /// contention can never move an older task behind newer arrivals.
    seq: u64,
    deadline_ns: u64,
    /// A first wake on its key chose it ([`WaitQueue::wake_key_first`]) and
    /// it has not passed the wake on: one that finds nothing for it does
    /// ([`WaitQueue::hand_on`]).
    chosen: bool,
    /// Filed in room a pledge kept ([`WaitQueue::register_pledged`]).
    pledged: bool,
}

/// A registered waiter's identity: the condition it waits on and the task
/// waiting. Key-major, so one key's waiters are a contiguous range.
type WaiterId = (WakeKey, TaskId);

/// One waiter's *registration*, identified well enough that a decision taken
/// about it cannot be applied to a later one.
///
/// A task id alone does not do that: a waiter released by one event may
/// deregister, re-register and park again before a caller acting on the first
/// row gets to it, and the two parks are then indistinguishable. The arrival
/// `seq` is what separates them — it is minted from a monotonic counter,
/// preserved across a re-`register` of a row that is still present, and never
/// reused once a row is removed.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Registration {
    id: WaiterId,
    seq: u64,
}

impl Registration {
    /// The waiting task.
    const fn task(&self) -> TaskId {
        self.id.1
    }
}

/// Where a waiter a first wake chose stood on its key, kept as it leaves so
/// the wake can pass on from there ([`WaitQueue::pass_on`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Chosen {
    key: WakeKey,
    seq: u64,
}

/// The registered-waiter set behind a [`WaitQueue`]'s lock.
///
/// The set keeps four cross-indices beside its canonical one, so every
/// load-bearing per-park operation is O(log n), never a linear scan under
/// contended multi-user load:
///
/// - [`by_waiter`](Self::by_waiter): the canonical set, keyed by
///   [`WaiterId`], for O(log n) `register` / `deregister` /
///   `wake_waiter` membership and, because the key sorts first, an O(log n +
///   woken) [`WaitQueue::wake_key`] over one condition's waiters alone.
/// - [`order`](Self::order): arrival `seq` → waiter, so the FIFO head
///   ([`WaitQueue::wake_one`]) is the first key — O(log n), a *stated*
///   first-come-first-served fairness discipline with no starvation (an
///   older waiter is never overtaken).
/// - [`deadlines`](Self::deadlines): `(deadline_ns, seq)` → waiter, holding
///   only finite-deadline waiters, so [`WaitQueue::earliest_deadline`] is
///   the first key (O(log n)) and [`WaitQueue::sweep`] visits only the
///   already-expired prefix (O(log n + woken)) instead of scanning every
///   waiter on every timer expiry.
/// - [`by_task`](Self::by_task): task-major `(task, key)`, so one task's
///   registrations are a contiguous range and dropping every row a retiring
///   thread holds ([`WaitQueue::deregister_task`]) is O(log n + rows) rather
///   than a scan of `by_waiter`, whose key-major order scatters them.
/// - [`unchosen`](Self::unchosen): on a [`choosing`](WaitQueue::choosing)
///   queue, `(key, seq)` to the task of each waiter no first wake has chosen,
///   so the oldest on a key past an arrival is the first of a range, however
///   many on the key are chosen.
///
/// The five stay consistent: a waiter is in `by_waiter`, `order` and
/// `by_task` always, in `deadlines` iff its deadline is finite, and in
/// `unchosen` iff its queue chooses and no wake has chosen it.
///
/// Filing a row takes every index's room before it files anything
/// ([`Self::file`]). A filed row's deadline and unchosen entries then come and
/// go on paths that cannot fail — a sweep consumes a deadline and a re-arm
/// files another, a choice takes the entry out and a hand-on puts it back — so
/// those two indices keep room for every row to stand in them at once, and no
/// such move needs the heap.
///
/// Room is also kept for every row pledged and not yet filed
/// ([`WaitQueue::pledge`]): a row filed against a pledge takes room already
/// made, and any other row takes room of its own on top, so the pledged room
/// is never spent by a row that holds no pledge.
struct WaitSet {
    /// Next FIFO arrival sequence to hand out. Monotonic; a fresh `register`
    /// takes and increments it, a re-`register` of a present waiter keeps its
    /// existing `seq` so its FIFO position is preserved. Never reused, which
    /// is what makes a [`Registration`] name one park.
    next_seq: u64,
    by_waiter: OrderedMap<WaiterId, Waiter>,
    order: OrderedMap<u64, WaiterId>,
    deadlines: OrderedMap<(u64, u64), WaiterId>,
    by_task: OrderedSet<(TaskId, WakeKey)>,
    unchosen: OrderedMap<(WakeKey, u64), TaskId>,
    /// Rows pledged ([`WaitQueue::pledge`]).
    pledged: usize,
    /// Rows filed in pledged room.
    pledged_rows: usize,
}

impl WaitSet {
    /// An empty set. `const` so the enclosing [`WaitQueue`] stays
    /// `const`-constructible for a `static`.
    const fn new() -> Self {
        Self {
            next_seq: 0,
            by_waiter: OrderedMap::new(),
            order: OrderedMap::new(),
            deadlines: OrderedMap::new(),
            by_task: OrderedSet::new(),
            unchosen: OrderedMap::new(),
            pledged: 0,
            pledged_rows: 0,
        }
    }

    /// Pledged rows not yet filed, whose room is kept for them.
    const fn pledged_ahead(&self) -> usize {
        self.pledged.saturating_sub(self.pledged_rows)
    }

    /// Make room for `more` rows beyond those already pledged ahead, so a
    /// refusal changes nothing.
    ///
    /// `deadlines` and `unchosen` take room for as many entries again as the
    /// set could then hold rows: more than any arrangement of all of them
    /// needs.
    fn reserve_rows(&mut self, more: usize, chooses: bool) -> Result<(), WaitRefused> {
        let ahead = self.pledged_ahead().saturating_add(more);
        let standing = self.by_waiter.len().saturating_add(ahead);
        self.by_waiter.try_reserve(ahead)?;
        self.order.try_reserve(ahead)?;
        self.by_task.try_reserve(ahead)?;
        self.deadlines.try_reserve(standing)?;
        if chooses {
            self.unchosen.try_reserve(standing)?;
        }
        Ok(())
    }

    /// File a fresh row for `id`: in room a pledge kept when `pledged` and
    /// one is ahead, else in room taken for it first, so a refusal files
    /// nothing.
    fn file(
        &mut self,
        id: WaiterId,
        deadline_ns: u64,
        chooses: bool,
        pledged: bool,
    ) -> Result<(), WaitRefused> {
        let pledged = pledged && self.pledged_ahead() > 0;
        if !pledged {
            self.reserve_rows(1, chooses)?;
        }
        self.pledged_rows += usize::from(pledged);
        let seq = self.next_seq;
        self.next_seq += 1;
        let waiter = Waiter {
            seq,
            deadline_ns,
            chosen: false,
            pledged,
        };
        filed(self.by_waiter.try_insert(id, waiter));
        filed(self.order.try_insert(seq, id));
        filed(self.by_task.try_insert((id.1, id.0)));
        if deadline_ns != NO_DEADLINE {
            filed(self.deadlines.try_insert((deadline_ns, seq), id));
        }
        if chooses {
            filed(self.unchosen.try_insert((id.0, seq), id.1));
        }
        Ok(())
    }

    /// Move the filed row `id` to `deadline_ns`, in the room it was filed
    /// with, answering whether one is filed.
    fn refile(&mut self, id: WaiterId, deadline_ns: u64) -> bool {
        let Some(waiter) = self.by_waiter.get_mut(&id) else {
            return false;
        };
        let was = core::mem::replace(&mut waiter.deadline_ns, deadline_ns);
        let seq = waiter.seq;
        if was == deadline_ns {
            return true;
        }
        if was != NO_DEADLINE {
            self.deadlines.remove(&(was, seq));
        }
        if deadline_ns != NO_DEADLINE {
            filed(self.deadlines.try_insert((deadline_ns, seq), id));
        }
        true
    }

    /// Drop `id` from every index, returning the row that went.
    ///
    /// The one removal, so no caller can leave an index behind.
    fn remove(&mut self, id: WaiterId) -> Option<Waiter> {
        let waiter = self.by_waiter.remove(&id)?;
        self.pledged_rows = self
            .pledged_rows
            .saturating_sub(usize::from(waiter.pledged));
        self.order.remove(&waiter.seq);
        self.by_task.remove(&(id.1, id.0));
        if waiter.deadline_ns != NO_DEADLINE {
            self.deadlines.remove(&(waiter.deadline_ns, waiter.seq));
        }
        if !waiter.chosen {
            self.unchosen.remove(&(id.0, waiter.seq));
        }
        Some(waiter)
    }

    /// Drop `reg` only if it is still the registration present under its
    /// identity, so a park that began after `reg` was read survives.
    fn remove_registration(&mut self, reg: &Registration) {
        if self.by_waiter.get(&reg.id).map(|w| w.seq) == Some(reg.seq) {
            let _ = self.remove(reg.id);
        }
    }
}

/// A reusable blocking wait-queue.
///
/// Pure data: it holds only the registered waiters behind a [`SpinLock`]
/// and never itself parks or switches context — the *caller* (a syscall
/// handler) drives the park loop, registering here so a waker can find and
/// `unpark` it. This mirrors `kernel/irq`'s passive `IrqTable`:
/// one definition of the wait set, no threading concerns of its own.
pub struct WaitQueue {
    waiters: SpinLock<WaitSet>,
    /// The rows `waiters` holds, published under its lock so a waker can see
    /// nobody waits without taking it ([`Self::is_empty`]).
    rows: AtomicUsize,
    /// Lock-free "an explicit wake was requested for this queue" flag.
    ///
    /// A wake delivered from **interrupt context** (a device-IRQ
    /// dispatcher, the timer ISR's sweep) must never take a lock a
    /// task interrupted on this CPU may already hold — the fully
    /// preemptive kernel runs in-kernel tasks with device IRQs enabled, so an ISR can fire while a task is inside
    /// [`Self::register`]. [`Self::request_wake`] therefore only sets
    /// this single atomic (it takes no lock and never blocks, exactly
    /// like `tairix_kernel_irq::IrqTable::fire`); the real
    /// [`Self::wake_all`] — which collects waiter ids under the lock and
    /// then calls the scheduler's `unpark` — runs later at a safe
    /// dispatcher-context point via [`drain_pending_wakes`]. The cost is
    /// latency: the wake waits for some CPU's dispatch loop, and a waiter
    /// another CPU could run at once waits on the interrupted CPU's
    /// in-kernel task to suspend.
    wake_pending: AtomicBool,
    /// When [`drain_pending_wakes`] last performed a flagged wake, on the
    /// wait clock; zero before the first.
    drained_at_ns: AtomicU64,
    /// Its first wakes choose ([`Self::wake_key_first`]), so it files each
    /// waiter no wake has chosen by key and arrival.
    chooses: bool,
    /// How a flagged wake is performed: the keys it owes, or, with none,
    /// every waiter.
    flagged_drain: Option<FlaggedDrain>,
}

/// A queue's own way of performing a flagged wake, waking only the keys the
/// flag owes.
type FlaggedDrain = fn(&WaitQueue, &dyn WaitQueueArch);

impl WaitQueue {
    /// An empty wait-queue. `const` so a consumer can place one in a
    /// `static` (the [`HW_TREE_WAITQ`] global below).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_choice(false, None)
    }

    /// An empty wait-queue whose first wakes choose among a key's waiters
    /// ([`Self::wake_key_first`]): it files each waiter no wake has chosen by
    /// key and arrival as well, which every other queue is spared.
    #[must_use]
    pub const fn choosing() -> Self {
        Self::with_choice(true, None)
    }

    const fn with_choice(chooses: bool, flagged_drain: Option<FlaggedDrain>) -> Self {
        Self {
            waiters: SpinLock::new(WaitSet::new()),
            rows: AtomicUsize::new(0),
            wake_pending: AtomicBool::new(false),
            drained_at_ns: AtomicU64::new(0),
            chooses,
            flagged_drain,
        }
    }

    /// An empty wait-queue whose flagged wakes are performed by `drain`,
    /// which wakes only the keys the flag owes.
    const fn flagged_by(drain: FlaggedDrain) -> Self {
        Self::with_choice(false, Some(drain))
    }

    /// Perform the wake flagged on this queue ([`Self::request_wake`]): of the
    /// keys its drain owes, or of every waiter. Answers whether one was.
    pub fn perform_flagged(&self, arch: &dyn WaitQueueArch) -> bool {
        if !self.take_wake_pending() {
            return false;
        }
        self.drained_at_ns.store(arch.now_ns(), Ordering::Release);
        match self.flagged_drain {
            Some(drain) => drain(self, arch),
            None => self.wake_all(arch),
        }
        true
    }

    /// When a flagged wake of this queue was last performed, on the wait
    /// clock, or [`None`] before the first.
    #[must_use]
    pub fn drained_at_ns(&self) -> Option<u64> {
        let at = self.drained_at_ns.load(Ordering::Acquire);
        (at != 0).then_some(at)
    }

    /// Request an explicit wake of every waiter **from any context,
    /// including an interrupt handler**, without taking the wait-queue
    /// lock or the scheduler's locks.
    ///
    /// Lock-free: it only sets the `wake_pending` flag. The
    /// actual `unpark` is performed later by [`drain_pending_wakes`] in
    /// dispatcher context (ISRs stay lock-free; the
    /// scheduler is never locked with IRQs disabled). `Release` so the
    /// data the wake advertises (a byte pushed to a console queue, an
    /// `IrqTable` ready flag) is visible before the flag the drain
    /// observes with `Acquire`.
    pub fn request_wake(&self) {
        self.wake_pending.store(true, Ordering::Release);
    }

    /// Consume a pending wake request, returning whether one was set.
    /// `AcqRel` pairs with [`Self::request_wake`]'s `Release`.
    ///
    /// Every CPU's drain reads this flag at every boundary, so the clear case
    /// is a load: a swap would take the line exclusive on each of them.
    fn take_wake_pending(&self) -> bool {
        self.wake_pending.load(Ordering::Relaxed) && self.wake_pending.swap(false, Ordering::AcqRel)
    }

    /// Non-consuming peek: whether a wake request is currently pending
    /// (awaiting its dispatcher-context drain). Read by the preemption
    /// gate so a timer tick never skips a reschedule a device-IRQ wake
    /// still needs — the woken task must reach [`drain_pending_wakes`].
    fn wake_is_pending(&self) -> bool {
        self.wake_pending.load(Ordering::Acquire)
    }

    /// Register `task` as waiting on the whole queue ([`WakeKey::NONE`]) with
    /// an absolute monotonic-ns `deadline_ns` ([`NO_DEADLINE`] for no
    /// timeout).
    ///
    /// # Errors
    ///
    /// As [`Self::register_keyed`].
    pub fn register(&self, task: TaskId, deadline_ns: u64) -> Result<(), WaitRefused> {
        self.register_keyed(WakeKey::NONE, task, deadline_ns)
    }

    /// Register `task` as waiting on the condition `key`, with an absolute
    /// monotonic-ns `deadline_ns` ([`NO_DEADLINE`] for no timeout).
    /// Re-registering the same `(key, task)` updates its deadline rather than
    /// duplicating it *and preserves its FIFO position* (a handler that loops,
    /// re-arming after each spurious wake, keeps its place in line and never
    /// grows the queue). A task waiting on several conditions at once (a
    /// wait-set naming more than one stream) registers under each key and is
    /// released by whichever fires. O(log n) — no linear scan on this per-park
    /// path.
    ///
    /// # Errors
    ///
    /// [`WaitRefused`] when a fresh row needs room the heap cannot give:
    /// nothing is filed, so the caller fails its wait. Re-registering a row
    /// that is filed never needs the heap.
    pub fn register_keyed(
        &self,
        key: WakeKey,
        task: TaskId,
        deadline_ns: u64,
    ) -> Result<(), WaitRefused> {
        self.file(key, task, deadline_ns, false)
    }

    /// [`Self::register_keyed`], a fresh row filed in room a pledge kept
    /// ([`Self::pledge`]), so a waiter holding a pledge for it is not refused
    /// for want of memory.
    ///
    /// # Errors
    ///
    /// [`WaitRefused`] only when no pledged room is left — every pledge spent
    /// by rows already filed — and the heap cannot give the row room of its
    /// own.
    pub fn register_pledged(
        &self,
        key: WakeKey,
        task: TaskId,
        deadline_ns: u64,
    ) -> Result<(), WaitRefused> {
        self.file(key, task, deadline_ns, true)
    }

    /// File or refile `(key, task)` with `deadline_ns`, a fresh row in
    /// pledged room when `pledged`.
    fn file(
        &self,
        key: WakeKey,
        task: TaskId,
        deadline_ns: u64,
        pledged: bool,
    ) -> Result<(), WaitRefused> {
        let mut set = self.waiters.lock();
        let id = (key, task);
        if !set.refile(id, deadline_ns) {
            set.file(id, deadline_ns, self.chooses, pledged)?;
            self.publish_rows(&set);
        }
        Ok(())
    }

    /// Pledge room for `rows` more rows, taken now so that filing them later
    /// ([`Self::register_pledged`]) needs no memory: how a wait that must not
    /// be refused under memory pressure has its rows' room made when its
    /// sources are set up rather than when it parks. The room outlives the
    /// pledge, as a filed row's does.
    ///
    /// # Errors
    ///
    /// [`WaitRefused`] when the heap cannot give the room; nothing is pledged.
    pub fn pledge(&self, rows: usize) -> Result<(), WaitRefused> {
        let mut set = self.waiters.lock();
        set.reserve_rows(rows, self.chooses)?;
        set.pledged = set.pledged.saturating_add(rows);
        Ok(())
    }

    /// Release `rows` rows of pledge. A row filed under one stays filed.
    pub fn unpledge(&self, rows: usize) {
        let mut set = self.waiters.lock();
        set.pledged = set.pledged.saturating_sub(rows);
    }

    /// Test-only: whether `task` holds a row on any key.
    #[cfg(test)]
    pub(crate) fn holds_task(&self, task: TaskId) -> bool {
        self.waiters
            .lock()
            .by_task
            .range((task, WakeKey::NONE)..=(task, WakeKey(u64::MAX)))
            .next()
            .is_some()
    }

    /// Remove `task`'s unkeyed registration ([`WakeKey::NONE`]) from the wait
    /// set (it finished waiting).
    pub fn deregister(&self, task: TaskId) {
        self.deregister_keyed(WakeKey::NONE, task);
    }

    /// Remove `task`'s registration on `key` from the wait set. Idempotent:
    /// removing an absent waiter is a no-op. O(log n).
    pub fn deregister_keyed(&self, key: WakeKey, task: TaskId) {
        let mut set = self.waiters.lock();
        let _ = set.remove((key, task));
        self.publish_rows(&set);
    }

    /// Remove **every** registration `task` holds, on any key.
    ///
    /// The retirement path: a thread that dies inside the kernel never unwinds
    /// to its own `deregister`, so nothing else would drop its rows — and a
    /// row for a task that can never run is not merely a leak. It sits at the
    /// FIFO head and a counted wake ([`Self::wake_n`]) spends itself on it,
    /// leaving a live waiter parked. Task-major indexed, so this is
    /// O(log n + rows), not a scan.
    pub fn deregister_task(&self, task: TaskId) {
        let mut set = self.waiters.lock();
        // Allocation-free: take the task's first row and remove it until it
        // holds none. No `unpark` is issued, so the lock hold is pure
        // bookkeeping.
        while let Some(&(_, key)) = set
            .by_task
            .range((task, WakeKey::NONE)..=(task, WakeKey(u64::MAX)))
            .next()
        {
            let _ = set.remove((key, task));
        }
        self.publish_rows(&set);
    }

    /// Wake **every** waiter (an explicit event changed the condition they
    /// are blocked on). Each is `unpark`ed through `arch`; the woken
    /// handler re-checks its condition and deregisters itself.
    ///
    /// A genuine broadcast is O(n) in the number of waiters, by definition;
    /// this is the only linear path and is reserved for conditions that
    /// really do release everyone (cancellation, a shared latch resolving).
    /// The ids are collected in FIFO order under the lock and the lock
    /// released *before* any `unpark`, so the scheduler's own locks are
    /// never taken while holding the wait-queue lock (no lock held across a
    /// hand-off).
    pub fn wake_all(&self, arch: &dyn WaitQueueArch) {
        self.wake_in_arrival_order(arch, usize::MAX);
    }

    /// Release up to `limit` waiters in FIFO order, in lock-sized batches.
    ///
    /// The shared body of [`Self::wake_all`] and [`Self::wake_n`]. Each round
    /// copies a bounded run of ids out under the lock and unparks them after
    /// dropping it, so the scheduler's locks are never taken while holding
    /// this one and no wake ever allocates.
    ///
    /// The first round pins the arrival sequence the queue had reached, and
    /// later rounds stop there: a waiter that registers *during* the wake was
    /// not on the queue when the event fired, so it is left for the next one
    /// — which also bounds the walk against a caller that keeps re-arming.
    fn wake_in_arrival_order(&self, arch: &dyn WaitQueueArch, limit: usize) -> usize {
        let mut woken = 0usize;
        let mut cursor = Bound::Unbounded;
        let mut end: Option<u64> = None;
        while woken < limit {
            let mut batch = WakeBatch::new();
            {
                let set = self.waiters.lock();
                let stop = *end.get_or_insert(set.next_seq);
                for (&seq, &id) in set.order.range((cursor, Bound::Excluded(stop))) {
                    let reg = Registration { id, seq };
                    if woken + batch.len() == limit || batch.try_push(reg).is_err() {
                        break;
                    }
                    cursor = Bound::Excluded(seq);
                }
            }
            if batch.is_empty() {
                break;
            }
            woken += self.release(arch, &batch);
        }
        woken
    }

    /// `unpark` each registration in `batch`, returning how many wakes
    /// **landed** and reaping the rows of those that could not.
    ///
    /// Counting the unparks issued instead would let one retired task's row
    /// swallow a counted wake (`wake_n(arch, 1)` reporting a wake it never
    /// delivered) and leave the live waiter behind it parked. The lock is not
    /// held across an `unpark`, so the scheduler's locks are never taken
    /// inside this one.
    fn release(&self, arch: &dyn WaitQueueArch, batch: &WakeBatch) -> usize {
        let mut landed = 0usize;
        for reg in batch {
            if arch.unpark(reg.task()) {
                landed += 1;
            } else {
                let mut set = self.waiters.lock();
                set.remove_registration(reg);
                self.publish_rows(&set);
            }
        }
        landed
    }

    /// Wake every waiter registered on the condition `key`, returning how many
    /// there were. The one wake a queue that holds many independent objects'
    /// waiters uses: a waiter on another key stays parked, so an event never
    /// costs the machine a wake per unrelated object.
    ///
    /// Every waiter on one key is released, because a key names a condition
    /// they are all blocked on and all must re-check — a stream's bytes
    /// arriving, its space freeing, its peer closing terminally. That is a
    /// wake-all over a *single object's* waiters (in practice one), not the
    /// queue-wide broadcast [`Self::wake_all`] performs. The ids are collected
    /// under the lock and the lock released before any `unpark`, so the
    /// scheduler's locks are never taken while holding this one. An empty
    /// range allocates nothing. O(log n + woken).
    pub fn wake_key(&self, arch: &dyn WaitQueueArch, key: WakeKey) -> usize {
        let mut woken = 0usize;
        let mut cursor = Bound::Included((key, TaskId::MIN));
        loop {
            let mut batch = WakeBatch::new();
            {
                let set = self.waiters.lock();
                let upper = Bound::Included((key, TaskId::MAX));
                for (&id, waiter) in set.by_waiter.range((cursor, upper)) {
                    if batch
                        .try_push(Registration {
                            id,
                            seq: waiter.seq,
                        })
                        .is_err()
                    {
                        break;
                    }
                    cursor = Bound::Excluded(id);
                }
            }
            if batch.is_empty() {
                return woken;
            }
            woken += self.release(arch, &batch);
        }
    }

    /// Wake the oldest registered waiter, returning whether one existed.
    ///
    /// Registration order is FIFO and re-registration keeps a waiter in
    /// place, so repeated contention cannot move an older task behind newer
    /// arrivals — a *stated* no-starvation guarantee. The waiter remains
    /// registered until it resumes and deregisters itself; this preserves
    /// the register-before-retest lost-wake discipline while avoiding a
    /// thundering herd. O(log n).
    pub fn wake_one(&self, arch: &dyn WaitQueueArch) -> bool {
        self.wake_n(arch, 1) == 1
    }

    /// Wake the `count` oldest registered waiters, returning how many were
    /// woken (fewer than `count` when fewer are waiting).
    ///
    /// The counted form of [`Self::wake_one`], and its one definition:
    /// repeating `wake_one` would keep re-waking the same head (a waiter stays
    /// registered until it resumes and deregisters itself, which is what
    /// preserves the lost-wake discipline). The ids are collected in FIFO
    /// order under the lock and the lock released *before* any `unpark`, so
    /// the scheduler's locks are never taken while holding this one.
    /// O(log n + woken).
    pub fn wake_n(&self, arch: &dyn WaitQueueArch, count: usize) -> usize {
        self.wake_in_arrival_order(arch, count)
    }

    /// Wake the oldest waiter on `key` no wake there has chosen yet, choosing
    /// it, and answer whether a wake landed: one wake for an event that may be
    /// what one waiter needs and not the next. A chosen waiter that finds
    /// nothing for it passes the wake on ([`Self::hand_on`]). Only a
    /// [`choosing`](Self::choosing) queue files its waiters for a choice, so on
    /// any other this wakes nobody. O(log n).
    pub fn wake_key_first(&self, arch: &dyn WaitQueueArch, key: WakeKey) -> bool {
        self.choose_after(arch, key, None)
    }

    /// `task`, chosen on `key` by a wake it found nothing in, passes the wake
    /// to the oldest unchosen waiter on `key` that arrived after it, answering
    /// whether one landed, and may itself be chosen again. A task no wake
    /// chose passes nothing, so a chain of hand-ons walks a key's waiters
    /// once, forward.
    pub fn hand_on(&self, arch: &dyn WaitQueueArch, key: WakeKey, task: TaskId) -> bool {
        let after = {
            let mut set = self.waiters.lock();
            let Some(seq) = set
                .by_waiter
                .get_mut(&(key, task))
                .filter(|waiter| waiter.chosen)
                .map(|waiter| {
                    waiter.chosen = false;
                    waiter.seq
                })
            else {
                return false;
            };
            // Back into the room the row was filed with.
            filed(set.unchosen.try_insert((key, seq), task));
            seq
        };
        self.choose_after(arch, key, Some(after))
    }

    /// Remove `task`'s registration on `key`, answering where it stood if a
    /// first wake chose it and it has not passed the wake on: the wake is the
    /// caller's to keep or to [`pass_on`](Self::pass_on).
    #[must_use]
    pub fn deregister_chosen(&self, key: WakeKey, task: TaskId) -> Option<Chosen> {
        let mut set = self.waiters.lock();
        let removed = set.remove((key, task));
        self.publish_rows(&set);
        drop(set);
        let waiter = removed.filter(|waiter| waiter.chosen)?;
        Some(Chosen {
            key,
            seq: waiter.seq,
        })
    }

    /// Pass a wake a waiter kept as it left to the oldest unchosen waiter on
    /// its key that arrived after it, answering whether one landed.
    pub fn pass_on(&self, arch: &dyn WaitQueueArch, chosen: Chosen) -> bool {
        self.choose_after(arch, chosen.key, Some(chosen.seq))
    }

    /// Choose and wake the oldest unchosen waiter on `key` arrived after
    /// `after`; one the scheduler can no longer run is reaped and the next
    /// chosen in its place. The first of a range of the unchosen index, so
    /// O(log n) however many waiters on `key` are chosen.
    fn choose_after(&self, arch: &dyn WaitQueueArch, key: WakeKey, after: Option<u64>) -> bool {
        let floor = after.map_or(0, |after| after.saturating_add(1));
        loop {
            let chosen = {
                let mut set = self.waiters.lock();
                let next = set
                    .unchosen
                    .range((key, floor)..=(key, u64::MAX))
                    .next()
                    .map(|(&(_, seq), &task)| Registration {
                        id: (key, task),
                        seq,
                    });
                let Some(reg) = next else {
                    return false;
                };
                set.unchosen.remove(&(key, reg.seq));
                if let Some(waiter) = set.by_waiter.get_mut(&reg.id) {
                    waiter.chosen = true;
                }
                reg
            };
            if self.wake_registration(arch, &chosen) {
                return true;
            }
        }
    }

    /// Wake exactly the registration `reg`, reporting whether the wake
    /// landed.
    ///
    /// `false` covers three outcomes none of which is a waiter woken: the
    /// registration is gone, a *newer* one stands in its place, or the row is
    /// still there and the scheduler can never run that task again. Only the
    /// last is reaped, and only under the same identity check, so a park that
    /// began after `reg` was read survives. O(log n).
    fn wake_registration(&self, arch: &dyn WaitQueueArch, reg: &Registration) -> bool {
        if self.waiters.lock().by_waiter.get(&reg.id).map(|w| w.seq) != Some(reg.seq) {
            return false;
        }
        if arch.unpark(reg.task()) {
            return true;
        }
        let mut set = self.waiters.lock();
        set.remove_registration(reg);
        self.publish_rows(&set);
        false
    }

    /// Wake exactly `task`'s unkeyed registration ([`WakeKey::NONE`]), returning
    /// whether the wake landed (see [`Self::wake_waiter`]).
    pub fn wake_task(&self, arch: &dyn WaitQueueArch, task: TaskId) -> bool {
        self.wake_waiter(arch, WakeKey::NONE, task)
    }

    /// Wake exactly the waiter `(key, task)`, returning whether the wake
    /// landed (the wake-one discipline — an addressed event such as a posted
    /// request or a ticket's reply wakes its one target, never the whole
    /// queue; a wake-all there is a thundering herd that keeps unrelated
    /// tasks runnable and distorts the load census). O(log n).
    ///
    /// An unregistered target is a benign no-op returning `false`: by the
    /// register-before-poll discipline every waiter registers *before* its
    /// first poll and stays registered until it is done, so a target absent
    /// from the queue is running and will observe the event on its own next
    /// poll. A registered target the scheduler can no longer run — it was
    /// retired while still on the queue — reports `false` too and has its row
    /// reaped: the answer is "the wake landed", not "a row existed".
    /// The `unpark` runs after the lock is released, exactly as
    /// [`Self::wake_all`].
    pub fn wake_waiter(&self, arch: &dyn WaitQueueArch, key: WakeKey, task: TaskId) -> bool {
        let id = (key, task);
        let Some(seq) = self.waiters.lock().by_waiter.get(&id).map(|w| w.seq) else {
            return false;
        };
        self.wake_registration(arch, &Registration { id, seq })
    }

    /// Wake every waiter whose finite deadline is at or before `now_ns`
    /// (the timed wake). A [`NO_DEADLINE`] waiter is never released here.
    ///
    /// The deadline index is ordered, so only the already-expired prefix is
    /// visited — O(log n + woken), not a scan of every waiter on every timer
    /// expiry. The expired ids are collected under the lock and `unpark`ed
    /// after it is dropped, so the scheduler's locks are never taken while
    /// holding the wait-queue lock.
    ///
    /// A fired deadline is **consumed** here: its entry is removed from the
    /// deadline index and the waiter's stored deadline is reset to
    /// [`NO_DEADLINE`], while the waiter keeps its FIFO slot in `order` /
    /// `by_waiter` (so the register-before-retest lost-wake discipline holds and
    /// an edge [`Self::wake_all`] still finds it). Consuming it is what makes
    /// the timed wake single-shot per registration. Leaving the entry in place
    /// — relying on the woken waiter to deregister — pins the timer one-shot in
    /// the past forever when that waiter is instead released by another path
    /// (an edge wake) or exits without re-parking: `earliest_deadline` then
    /// keeps returning an already-elapsed time, the one-shot re-arms in the
    /// past and fires immediately, and the dispatch loop spins without ever
    /// idling — starving the console-transmit drain until the lockup watchdog
    /// trips. A waiter that is still blocked simply re-`register`s with a fresh
    /// deadline on its next park.
    pub fn sweep(&self, arch: &dyn WaitQueueArch, now_ns: u64) {
        loop {
            let mut batch = WakeBatch::new();
            {
                let mut set = self.waiters.lock();
                while !batch.is_full() {
                    // Copied out before the mutation below, so the read of the
                    // index does not outlive the borrow that removes from it.
                    let Some((deadline, id)) = set
                        .deadlines
                        .range(..=(now_ns, u64::MAX))
                        .next()
                        .map(|(&deadline, &id)| (deadline, id))
                    else {
                        break;
                    };
                    set.deadlines.remove(&deadline);
                    let Some(waiter) = set.by_waiter.get_mut(&id) else {
                        continue;
                    };
                    waiter.deadline_ns = NO_DEADLINE;
                    let reg = Registration {
                        id,
                        seq: waiter.seq,
                    };
                    // Cannot fail: the loop condition already proved the room.
                    let _ = batch.try_push(reg);
                }
            }
            if batch.is_empty() {
                return;
            }
            let _ = self.release(arch, &batch);
        }
    }

    /// The soonest finite deadline among current waiters, or `None` if the
    /// queue is empty or every waiter is [`NO_DEADLINE`]. This is the value
    /// the timed-wake one-shot is armed to (the nearest armed wakeup).
    /// O(log n) — the front of the ordered deadline index.
    #[must_use]
    pub fn earliest_deadline(&self) -> Option<u64> {
        self.waiters
            .lock()
            .deadlines
            .keys()
            .next()
            .map(|&(deadline, _seq)| deadline)
    }

    /// Move `task`'s filed unkeyed row to `deadline_ns`, answering whether one
    /// is filed. It never files a row, so it never needs the heap.
    pub fn arm(&self, task: TaskId, deadline_ns: u64) -> bool {
        self.waiters
            .lock()
            .refile((WakeKey::NONE, task), deadline_ns)
    }

    /// Re-arm `task`'s filed row for the deadline `scan` reads from the state
    /// it waits on, disarmed while it reads: a [`Self::wake_by`] for a
    /// deadline published after the read then wakes the task, where the
    /// deadline this pass replaces would have been taken as covering it.
    ///
    /// The row moves in the room it was filed with, so this never needs the
    /// heap; a task not filed here stays unfiled.
    pub fn rearm(&self, task: TaskId, scan: impl FnOnce() -> Option<u64>) {
        let id = (WakeKey::NONE, task);
        self.waiters.lock().refile(id, NO_DEADLINE);
        let due = scan();
        self.waiters.lock().refile(id, due.unwrap_or(NO_DEADLINE));
    }

    /// Wake the queue's waiters so they re-arm for `deadline_ns`, unless one
    /// is armed for that moment or sooner already, which covers it: a later
    /// deadline costs no task switch. Lock-free past the deadline read, so a
    /// caller under another lock may raise it. Sound only for a waiter that
    /// arms through [`Self::rearm`].
    pub fn wake_by(&self, deadline_ns: u64) {
        match self.earliest_deadline() {
            Some(armed) if armed <= deadline_ns => {}
            _ => self.request_wake(),
        }
    }

    /// `true` if no task is registered, read without the queue's lock. A
    /// waker that skips a wake on it fences (`SeqCst`) between publishing its
    /// event and the read, and its waiter between registering and looking
    /// again, so one of the two always sees the other ([`budget_released`]).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.load(Ordering::Relaxed) == 0
    }

    /// Publish how many rows `set` holds; called under its lock.
    fn publish_rows(&self, set: &WaitSet) {
        self.rows.store(set.by_waiter.len(), Ordering::Relaxed);
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// The boot-installed [`WaitQueueArch`] adapter (set-once per boot).
#[cfg(not(any(test, feature = "test-arch")))]
static WAIT_ARCH: OnceCell<&'static (dyn WaitQueueArch + 'static)> = OnceCell::new();

/// Error returned when [`install_wait_arch`] is called more than once.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct WaitArchAlreadyInstalled;

/// Publish the production [`WaitQueueArch`] adapter (the boot path's leaked
/// `Scheduler<A>` + arch). Set-once per boot: a second call fails closed
/// rather than re-pointing the live hook.
///
/// # Errors
/// [`WaitArchAlreadyInstalled`] if a hook was already installed.
pub fn install_wait_arch(
    arch: &'static (dyn WaitQueueArch + 'static),
) -> Result<(), WaitArchAlreadyInstalled> {
    #[cfg(any(test, feature = "test-arch"))]
    {
        // A host test binary runs many independent boots in one process, so
        // each exercises the set-once publication through a cell of its own
        // rather than deciding the next boot's view, as `cpu_state::install`
        // does. A test that needs a live hook claims one (`crate::test_boot`).
        OnceCell::new()
            .set(arch)
            .map_err(|_| WaitArchAlreadyInstalled)
    }
    #[cfg(not(any(test, feature = "test-arch")))]
    {
        WAIT_ARCH.set(arch).map_err(|_| WaitArchAlreadyInstalled)
    }
}

/// The installed [`WaitQueueArch`], or `None` before a hook is published.
///
/// A host test build answers from the calling thread's claim instead
/// (`test_boot`): `None` unless it claimed the scheduler or is a task of a
/// `HostBoot`.
#[must_use]
pub fn wait_arch() -> Option<&'static (dyn WaitQueueArch + 'static)> {
    #[cfg(any(test, feature = "test-arch"))]
    {
        crate::test_boot::claimed_wait_arch()
    }
    #[cfg(not(any(test, feature = "test-arch")))]
    {
        WAIT_ARCH.get().ok().flatten().copied()
    }
}

/// Park the calling task off the run queue on the CPU it is running on now,
/// reporting whether it was parked.
///
/// The CPU is read here, never handed in: a task woken on another core than
/// it parked on would otherwise suspend through its old core's resume handle,
/// suspending whatever task that core runs instead.
#[must_use]
pub fn park_calling_task() -> bool {
    wait_arch()
        .and_then(WaitQueueArch::current_cpu)
        .is_some_and(|cpu| {
            crate::kthread::reschedule_current(cpu, crate::dispatch_slot::RescheduleAction::Park)
        })
}

/// The wait-queue holding the threads waiting for calls on an endpoint — a
/// server blocked in a receive, the in-kernel driver-store server between
/// requests, a wait-set watching the endpoint — each under that endpoint's
/// [`endpoint_key`]. Unlike [`CALL_WAITQ`], which holds the *callers*
/// awaiting a reply, this holds the *servers*. An endpoint belongs to a
/// process and any of its threads may wait on it, so a post wakes whichever
/// threads wait on that endpoint and no other server. Every waiter registers
/// with [`NO_DEADLINE`] and re-checks its endpoint after each wake; the
/// scheduler's wake-pending token closes the check-then-park race.
pub static SERVE_WAITQ: WaitQueue = WaitQueue::new();

/// The key a thread waiting for calls on endpoint `endpoint` registers under
/// on [`SERVE_WAITQ`]. The queue holds no other rows, so every endpoint id,
/// zero among them, is a key of its own.
#[must_use]
pub const fn endpoint_key(endpoint: u64) -> WakeKey {
    WakeKey::new(endpoint)
}

/// Wake the threads waiting for calls on endpoint `endpoint`, which a request
/// was just posted to or which was taken down; each re-checks the endpoint
/// and serves it or parks again. A fail-safe no-op before the arch hook is
/// installed.
pub fn serve_wake(endpoint: u64) {
    if let Some(arch) = wait_arch() {
        let _ = SERVE_WAITQ.wake_key(arch, endpoint_key(endpoint));
    }
}

/// The wait-queue holding `stream_read` callers blocked on an empty
/// console (`crate::console::BlockingConsoleRead`). A login reading an
/// as-yet-silent console parks here off the run queue (**no** busy yield) so the CPU can idle and service device interrupts
/// (e.g. an interrupt-driven keyboard driver), and is woken either by
/// [`console_wake`] the instant input is pushed to a keyboard-backed
/// console's input queue, or by the timed [`WaitQueue::sweep`] re-poll its
/// bounded deadline arms (so a *polled* UART backing, which has no push, is
/// re-checked). Each woken reader re-polls its device and either returns
/// bytes or parks again, so a wake for a different reader is a harmless
/// spurious wake and the check-then-park race is closed
/// by the scheduler's wake-pending token (the same interlock `irq_wait` /
/// `hw_tree_wait` use).
pub static CONSOLE_WAITQ: WaitQueue = WaitQueue::new();

/// Request a wake of every parked console reader because input was pushed
/// to a keyboard-backed console's input queue.
///
/// Called from the UART receive ISR (interrupt context) as well as the
/// input-focus arbiter (task context), so it is **lock-free**: it only
/// flags the queue ([`WaitQueue::request_wake`]); the real `unpark` runs
/// at the next dispatcher-context [`drain_pending_wakes`]. The woken
/// reader cannot run until the current in-kernel task yields anyway (the
/// kernel is non-preemptible), so deferring the unpark to
/// that point keeps the ISR lock-free without delaying delivery.
pub fn console_wake() {
    CONSOLE_WAITQ.request_wake();
}

/// The wait-queue holding the threads blocked in `wait`, or on a wait-set's
/// `Child` member, each under its own process's [`procwait_key`], so a child's
/// exit or stop wakes its parent's waiters and nobody else's. Reaping is an
/// explicit event, never a timeout, so every waiter registers with
/// [`NO_DEADLINE`].
pub static PROCWAIT_WAITQ: WaitQueue = WaitQueue::new();

/// The key a thread of `parent` waits under on [`PROCWAIT_WAITQ`]. No thread
/// waits as the kernel, so the kernel's number, which spells
/// [`WakeKey::NONE`], keys no registration.
#[must_use]
pub const fn procwait_key(parent: ProcessId) -> WakeKey {
    WakeKey::new(parent.0)
}

/// Wake the threads of `parent` parked on a child of it, one of which just
/// exited or stopped; each re-checks and either reports or parks again. A
/// fail-safe no-op before the arch hook is installed.
pub fn procwait_wake(parent: ProcessId) {
    if let Some(arch) = wait_arch() {
        let _ = PROCWAIT_WAITQ.wake_key(arch, procwait_key(parent));
    }
}

/// The wait-queue holding every byte-stream reader and writer blocked on an
/// empty or full ring — pipes (`plans/SPAWN.md` SP10) and pseudo-terminals
/// (`plans/PTY.md`) alike. A reader whose ring is momentarily empty (with a
/// live peer) and a writer whose ring is momentarily full (with a live peer)
/// park here off the run queue (**no** busy yield) and are woken by
/// [`stream_wake`] when *their* ring produces bytes, frees space, or closes
/// terminally (EOF / broken pipe). Each woken task re-runs its non-blocking
/// step ([`crate::pipe::PipeEnd::read_with`] /
/// [`crate::pipe::PipeEnd::try_write`] and the pty equivalents) and either
/// progresses or parks again; the check-then-park race is closed by the
/// scheduler's wake-pending token (the same interlock `wait`/`irq_wait` use).
///
/// Every waiter is registered under the [`WakeKey`] of the one ring side it
/// blocked on ([`crate::pipe::RingWaits`]), so a chunk moved on one stream
/// wakes only that stream's waiters. One queue for every stream keeps a timed
/// `stream_read` on the single deadline index the timed sweep and
/// [`nearest_timed_deadline`] already fold over.
pub static STREAM_WAITQ: WaitQueue = WaitQueue::new();

/// Wake the tasks parked on the stream ring side `key` because *that* ring's
/// condition changed (bytes arrived, space freed, or its peer side closed);
/// each re-runs its step and either progresses or parks again. A fail-safe
/// no-op before the arch hook is installed.
pub fn stream_wake(key: WakeKey) {
    if let Some(arch) = wait_arch() {
        let _ = STREAM_WAITQ.wake_key(arch, key);
    }
}

/// The wait-queue holding tasks parked in `fs_lock` waiting for an advisory
/// byte-range lock (`plans/FILELOCK.md`).
///
/// Every waiter is registered under the [`WakeKey`] of the *file* it is
/// waiting on, so a release wakes only that file's waiters. Within a file,
/// [`file_lock_wake`] is handed the exact task set whose blocked ranges the
/// release freed, so a release of one range never disturbs a waiter queued
/// on a disjoint one — the wake cost is the number of waiters a release can
/// actually advance, which is what a busy multi-user server needs.
///
/// One queue for every file rather than a queue per file: a timed `fs_lock`
/// then sits on the single deadline index the timed sweep and
/// [`nearest_timed_deadline`] already fold over, and a file object that
/// exists only while it is locked has nowhere to hang a queue of its own.
pub static FILE_LOCK_WAITQ: WaitQueue = WaitQueue::new();

/// Wake exactly `tasks` — the waiters a release just made able to progress —
/// on the file whose wait key is `key`. Each re-tests its request and either
/// takes the lock or parks again. A fail-safe no-op before the arch hook is
/// installed.
pub fn file_lock_wake(key: WakeKey, tasks: &[TaskId]) {
    if let Some(arch) = wait_arch() {
        for &task in tasks {
            let _ = FILE_LOCK_WAITQ.wake_waiter(arch, key, task);
        }
    }
}

/// The wait-queue holding operations waiting for a lease in their way to be
/// lowered (`plans/LEASES.md`) — an open, a truncation, an unlink or a rename
/// — each under its node's key from the lease registry, so a holder lowering
/// its lease wakes only that node's waiters. Timed: the kernel lowers the
/// lease itself at the break's deadline, which the waiter wakes for.
pub static LEASE_BREAK_WAITQ: WaitQueue = WaitQueue::new();

/// Wake the operations waiting on the breaks of the node whose key is `key`,
/// and every `LeaseRoom` watcher: a holder lowered or released a lease that
/// was breaking. A fail-safe no-op before the arch hook is installed.
pub fn lease_break_wake(key: WakeKey) {
    if let Some(arch) = wait_arch() {
        let _ = LEASE_BREAK_WAITQ.wake_key(arch, key);
        LEASE_ROOM_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding `waitset_wait` callers with a `LeaseRoom` member,
/// woken whenever a breaking lease is lowered or released. One queue for every
/// file: a woken waiter asks again whether its file has room, and parks again
/// when not; a break ending is rare beside the opens no lease delays.
pub static LEASE_ROOM_WAITQ: WaitQueue = WaitQueue::new();

/// The wait-queue holding `waitset_wait` callers with a `LeaseBreak` member,
/// woken whenever a break starts. One queue for every lease: a woken waiter
/// asks its own leases whether they are breaking, and parks again when not;
/// a break is rare beside the opens that pass no lease.
pub static LEASE_HOLDER_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every `LeaseBreak` watcher because a break started. A fail-safe
/// no-op before the arch hook is installed.
pub fn lease_holder_wake() {
    if let Some(arch) = wait_arch() {
        LEASE_HOLDER_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding `waitset_wait` callers whose set observes their
/// own **signal intake** (`plans/STRESSTEST.md` ST3 — the
/// `WaitSourceKind::Signal` member). A process that opted into signal
/// observation (`signal_intake`) parks here off the run queue (**no** busy
/// yield) until a termination-request signal is recorded as its pending
/// observable event; it is woken by [`signal_intake_wake`] with a
/// **targeted** wake (only its own intake can ever concern it, so
/// unrelated waiters sleep on — wake-one, never a thundering herd). The
/// woken owner's scan re-peeks its intake and drains through
/// `signal_intake(Take)`; the check-then-park race is closed by the
/// scheduler's wake-pending token, exactly as the sibling queues rely on.
/// Joined only by a set that actually holds a `Signal` member, so signal
/// traffic never touches an unrelated waitset waiter.
pub static SIGNAL_INTAKE_WAITQ: WaitQueue = WaitQueue::new();

/// Wake exactly the opted-in task `task` parked on [`SIGNAL_INTAKE_WAITQ`]
/// because a termination-request signal was just recorded as its pending
/// observable event. A target that is not parked is running and will
/// observe the pending signal on its own next wait/drain, so the miss is
/// benign. Runs in dispatcher/task context (the signal producer), never an
/// ISR, so the unpark is direct. A fail-safe no-op before the arch hook is
/// installed.
pub fn signal_intake_wake(task: TaskId) {
    if let Some(arch) = wait_arch() {
        let _ = SIGNAL_INTAKE_WAITQ.wake_task(arch, task);
    }
}

/// The wait-queue holding the waiters of bound IRQ lines (`irq_wait`, a
/// wait-set's `Irq` members, the in-kernel block-wait), each keyed by its
/// binding, plus the wait-sets' own timer rows, unkeyed. A fire wakes only
/// the bindings it has news for ([`irq_wake`]); a timer row wakes only on its
/// deadline, through the timed [`WaitQueue::sweep`].
pub static IRQ_WAITQ: WaitQueue = WaitQueue::flagged_by(drain_irq_lines);

/// The table whose fires [`IRQ_WAITQ`]'s drain delivers, the controller it
/// re-arms lines through, and the keeper of the devices sharing them; until it
/// is installed every flagged wake reaches every waiter.
pub(crate) struct IrqLines {
    /// The table.
    pub(crate) table: &'static tairix_kernel_irq::IrqTable,
    /// Its lines' controller.
    pub(crate) controller: &'static (dyn tairix_kernel_irq::IrqController + Sync),
    /// The keeper.
    pub(crate) keeper: LineKeeper,
}

/// Ends the process it is given, while it is still the instance it is given.
pub(crate) type EndInstance = &'static (dyn Fn(ProcessId, ProcId) -> bool + Sync);

/// Records each device silenced on a line a kernel service shares, and ends the
/// driver of one that goes on storming it.
pub(crate) struct LineKeeper {
    /// Which process drives each node.
    pub(crate) aspaces: &'static RwLock<AddressSpaceRegistry>,
    /// Which instance each process is.
    pub(crate) caps: &'static RwLock<CapTable>,
    /// How a driver is ended.
    pub(crate) end: EndInstance,
    /// The audit sink.
    pub(crate) audit: &'static (dyn Sink + Sync),
}

impl tairix_kernel_irq::SharerKeeper for LineKeeper {
    fn silenced(&self, silence: Silence) {
        record_silence(self.audit, silence);
    }

    fn driven(&self, node: u32) -> bool {
        self.aspaces.read().node_driver(node).is_some()
    }

    fn admissions(&self) -> u64 {
        self.aspaces.read().driver_admissions()
    }

    fn end_driver(&self, node: u32, line: u32) {
        let driving = || self.aspaces.read().node_driver(node);
        let Some(driver) = driving() else {
            return;
        };
        let instance = self.caps.read().instance_of(driver);
        // Asked again now its instance is known: a driver gone meanwhile may
        // have left its number to a process that drives nothing.
        if driving() == Some(driver) {
            (self.end)(driver, instance);
            emit(
                self.audit,
                Level::Warn,
                AuditEvent::IrqSharerEnded,
                &sharer_fields(Some(driver), node, line),
            );
        }
    }
}

/// How a record names a device sharing a kernel service's line.
fn sharer_fields(owner: Option<ProcessId>, node: u32, line: u32) -> [Field<'static>; 3] {
    [
        Field {
            key: "owner",
            value: owner.map_or(FieldValue::Null, |owner| FieldValue::UnsignedInt(owner.0)),
        },
        Field {
            key: "node",
            value: FieldValue::UnsignedInt(u64::from(node)),
        },
        Field {
            key: "line",
            value: FieldValue::UnsignedInt(u64::from(line)),
        },
    ]
}

/// Record that the kernel silenced a device sharing one of its services' lines.
pub(crate) fn record_silence(audit: &(dyn Sink + Sync), silence: Silence) {
    let cause = match silence.cause {
        SilenceCause::Hold => "hold",
        SilenceCause::Storm => "storm",
    };
    let [owner, node, line] = sharer_fields(silence.owner, silence.node, silence.line);
    let cause = Field {
        key: "cause",
        value: FieldValue::Str(cause),
    };
    emit(
        audit,
        Level::Warn,
        AuditEvent::IrqSharerQuieted,
        &[owner, node, line, cause],
    );
}

static IRQ_LINES: OnceCell<IrqLines> = OnceCell::new();

/// A wake owed to every [`IRQ_WAITQ`] waiter, a fire's or not.
static IRQ_BROADCAST: AtomicBool = AtomicBool::new(false);

/// Install the table whose fires [`irq_wake`] delivers and the controller it
/// re-arms lines through, `aspaces` and `caps` telling which process drives a
/// device sharing one and `audit` recording what is done to it. Set-once; a
/// later call changes nothing.
pub fn install_irq_lines(
    table: &'static tairix_kernel_irq::IrqTable,
    controller: &'static (dyn tairix_kernel_irq::IrqController + Sync),
    aspaces: &'static RwLock<AddressSpaceRegistry>,
    caps: &'static RwLock<CapTable>,
    audit: &'static (dyn Sink + Sync),
) {
    let keeper = LineKeeper {
        aspaces,
        caps,
        end: &crate::procsignal::end_instance,
        audit,
    };
    let _ = IRQ_LINES.set(IrqLines {
        table,
        controller,
        keeper,
    });
}

/// The key a waiter on the IRQ binding `handle` registers under on
/// [`IRQ_WAITQ`].
#[must_use]
pub(crate) const fn irq_key(handle: tairix_abi::IrqHandle) -> WakeKey {
    WakeKey::new(handle.as_u64())
}

/// Request the delivery of every fire since the last drain
/// ([`tairix_kernel_irq::IrqTable::fire`] marks its line after masking it, so
/// mask-before-wake holds).
///
/// Lock-free, for the device-IRQ dispatch path: it only flags the queue and
/// the real `unpark` runs at the next dispatcher-context
/// [`drain_pending_wakes`].
pub fn irq_wake() {
    IRQ_WAITQ.request_wake();
}

/// Request a wake of every [`IRQ_WAITQ`] waiter, whatever line it waits on:
/// what a revocation every waiter must observe needs. Lock-free, as
/// [`irq_wake`] is.
pub fn irq_wake_all() {
    IRQ_BROADCAST.store(true, Ordering::Release);
    IRQ_WAITQ.request_wake();
}

/// [`IRQ_WAITQ`]'s flagged wake: the bindings with news of the fires since the
/// last, or every waiter when a broadcast is owed or no table is installed.
fn drain_irq_lines(queue: &WaitQueue, arch: &dyn WaitQueueArch) {
    let broadcast = IRQ_BROADCAST.swap(false, Ordering::AcqRel);
    let lines = IRQ_LINES.get().ok().flatten();
    deliver_fires(queue, arch, lines, broadcast);
}

/// Wake the waiter of each binding `lines`' table has news for
/// ([`tairix_kernel_irq::IrqTable::deliver`]), or every waiter when
/// `broadcast` or with no table to name the bindings.
fn deliver_fires(
    queue: &WaitQueue,
    arch: &dyn WaitQueueArch,
    lines: Option<&IrqLines>,
    broadcast: bool,
) {
    if let Some(lines) = lines {
        lines
            .table
            .deliver(lines.controller, &lines.keeper, &mut |handle| {
                if !broadcast {
                    let _ = queue.wake_key(arch, irq_key(handle));
                }
            });
    }
    if broadcast || lines.is_none() {
        queue.wake_all(arch);
    }
}

/// The wait-queue holding every task parked on a
/// [`WaitSourceKind::SystemNotice`](tairix_abi::WaitSourceKind::SystemNotice)
/// wait-set member, whatever topic it observes
/// (`plans/NOTICE.md`).
///
/// Each waiter is keyed by the topic it observes, so a topic moving wakes its
/// own subscribers alone; the wake stays a lock-free flag
/// per topic, which the memory-pressure publisher requires (see
/// [`notice_wake`]).
pub static NOTICE_WAITQ: WaitQueue = WaitQueue::flagged_by(drain_notice_topics);

/// One bit per topic a move has owed its subscribers a wake since the last
/// drain.
static NOTICE_OWED: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(NoticeTopic::ALL.len() <= 64, "one owed bit per topic");

/// The key a subscriber to `topic` registers under on [`NOTICE_WAITQ`].
#[must_use]
pub(crate) const fn notice_key(topic: NoticeTopic) -> WakeKey {
    WakeKey::new(topic.as_u32() as u64 + 1)
}

/// [`NOTICE_WAITQ`]'s flagged wake: the subscribers of each topic that moved.
fn drain_notice_topics(queue: &WaitQueue, arch: &dyn WaitQueueArch) {
    wake_moved_topics(queue, arch, NOTICE_OWED.swap(0, Ordering::AcqRel));
}

/// Wake the subscribers of each topic `owed` names, one bit per topic.
fn wake_moved_topics(queue: &WaitQueue, arch: &dyn WaitQueueArch, mut owed: u64) {
    while owed != 0 {
        let bit = owed.trailing_zeros();
        owed &= owed - 1;
        if let Ok(topic) = NoticeTopic::from_u32(bit) {
            let _ = queue.wake_key(arch, notice_key(topic));
        }
    }
}

/// The wait-queue holding `waitset_wait` callers with a `ConsoleDamage` member:
/// the driver hosting the kernel console, woken when the console comes to owe
/// it painted rows.
pub static CONSOLE_DAMAGE_WAITQ: WaitQueue = WaitQueue::new();

/// Request a wake of the console's host because rows became owed to it.
///
/// Deferred, as [`notice_wake`] is: the console paints from any context — a
/// log record written from an interrupt handler included — and must take no
/// wait-queue lock from inside its renderer.
pub fn console_damage_wake() {
    CONSOLE_DAMAGE_WAITQ.request_wake();
}

/// Request a wake of `topic`'s subscribers because it moved.
///
/// **Lock-free by requirement, not by preference.** The memory-pressure topic
/// is published from the gauge's band-change hook, which fires inside whatever
/// was spending memory at the time — a cache operation, a demand fault, a
/// direct-reclaim sweep, possibly with the frame allocator's own lock held —
/// and the mount topic from a table mutation holding the filesystem's locks.
/// So this only flags the queue ([`WaitQueue::request_wake`]) and the real
/// `unpark` runs later at the next dispatcher-context [`drain_pending_wakes`],
/// exactly like a device IRQ's wake. Taking the wait-queue lock here instead
/// could re-enter a lock the interrupted publisher already holds.
pub fn notice_wake(topic: NoticeTopic) {
    NOTICE_OWED.fetch_or(1 << topic.as_u32(), Ordering::Release);
    NOTICE_WAITQ.request_wake();
}

/// The wait-queue holding `waitset_wait` callers with a `Foreground` member,
/// woken whenever a terminal changes hands. One queue for every terminal: a
/// woken waiter compares its own terminal's generation with the one its member
/// last saw, and parks again when that one has not moved.
pub static FOREGROUND_WAITQ: WaitQueue = WaitQueue::new();

/// Request a wake of every `Foreground` watcher because a terminal changed
/// hands. Deferred, as [`notice_wake`] is: the exit path and the read gate
/// move a terminal's ownership, and neither should take a wait-queue lock
/// from inside what it is doing.
pub fn foreground_wake() {
    FOREGROUND_WAITQ.request_wake();
}

/// The wait-queue holding `waitset_wait` callers with a `File` or `DirWatch`
/// member, each under the key of the node it watches (`crate::fswatch`), so a
/// change wakes only the waiters of that node.
pub static FSWATCH_WAITQ: WaitQueue = WaitQueue::new();

/// Wake the waiters of the node whose key is `key`. Called from mutation
/// paths in task context, after the watch table's lock is released.
pub fn fswatch_wake(key: WakeKey) {
    if let Some(arch) = wait_arch() {
        let _ = FSWATCH_WAITQ.wake_key(arch, key);
    }
}

/// Wake every filesystem watcher, for an event that concerns all of a
/// volume's watches at once (it left, or was rewritten beneath its driver).
pub fn fswatch_wake_all() {
    if let Some(arch) = wait_arch() {
        FSWATCH_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding the write-back flusher kthread — the one task that
/// publishes a volume whose open filesystem transaction has aged out
/// (`crate::fs::writeback`).
///
/// A filesystem that batches commits keeps a transaction open for the next
/// operation to join, and between operations nothing in the driver runs, so
/// the age bound is only real if something above it publishes a volume that
/// falls quiet. The flusher registers here with the soonest deadline any
/// mounted volume has published and parks off the run queue; the timed
/// [`WaitQueue::sweep`] releases it when that deadline arrives, and
/// [`writeback_wake`] releases it early when a volume takes on a *sooner*
/// one, and [`request_writeback_reap`] when a dropped descriptor queued a pin
/// for release. A machine with no dirty volume registers [`NO_DEADLINE`], so
/// it arms nothing and takes no wakeup at all.
pub static WRITEBACK_WAITQ: WaitQueue = WaitQueue::new();

/// Request a wake of the write-back flusher because a volume published a
/// write-back deadline **sooner** than the one the flusher is parked on.
///
/// A later deadline needs no wake: the flusher recomputes the soonest
/// deadline every time it runs, so an already-armed earlier wake will pick
/// the new volume up. That is what keeps a sync-heavy workload — which opens
/// and closes a transaction per barrier — from costing a task switch per
/// commit.
///
/// Called from inside a filesystem driver, under the mount lock that
/// serialises it, so it is **lock-free** past the queue's own deadline read:
/// it only flags the queue ([`WaitQueue::request_wake`]) and the real
/// `unpark` runs at the next dispatcher-context [`drain_pending_wakes`].
pub fn writeback_wake(deadline_ns: Option<u64>) {
    // With nothing to publish, whatever the flusher is armed for still covers
    // it, and it re-parks on `NO_DEADLINE` when it next runs.
    if let Some(deadline) = deadline_ns {
        WRITEBACK_WAITQ.wake_by(deadline);
    }
}

/// Ask the write-back flusher to reap: a dropped descriptor queued its node's
/// pin for release. Lock-free, because a descriptor may drop with any lock
/// held; the flusher's next pass releases what was queued.
pub fn request_writeback_reap() {
    WRITEBACK_WAITQ.request_wake();
}

/// The wait-queue the reclaimer parks on ([`crate::reclaim`]): woken when the
/// pressure band moves anywhere but to normal. Flagged, as the gauge is
/// sampled from under the locks of whoever is spending memory.
pub static RECLAIM_WAITQ: WaitQueue = WaitQueue::new();

/// The wait-queue the IOMMU facility's deferred-free flusher parks on
/// (`plans/IOMMU.md` IOM20.1): released by the timed sweep when the batch's
/// window closes, and by [`WaitQueue::wake_by`] when a batch fills or opens
/// sooner than the flusher is armed for. An empty batch arms nothing.
pub static DEFERRED_FREE_WAITQ: WaitQueue = WaitQueue::new();

/// The calling task, proven able to wait: the wait hook is installed and the
/// task is one it can wake. A kernel service files its row once
/// ([`Self::register`], the one step the heap can refuse) and re-arms that row
/// for good ([`Self::rearm`]), which never needs the heap.
#[derive(Clone, Copy)]
pub struct Parker {
    arch: &'static (dyn WaitQueueArch + 'static),
    task: TaskId,
}

impl Parker {
    /// The calling task, or [`None`] before the wait hook is installed or
    /// outside a task.
    #[must_use]
    pub fn current() -> Option<Self> {
        let arch = wait_arch()?;
        let task = WaitQueueArch::current_task(arch, arch.current_cpu()?)?;
        Some(Self { arch, task })
    }

    /// Register on `queue` until `due` (or with no deadline) and re-point the
    /// timed one-shot: registered before it parks, the task cannot sleep
    /// through a wake raised in between.
    ///
    /// # Errors
    ///
    /// [`WaitRefused`] when its row cannot be filed; nothing is.
    pub fn register(&self, queue: &WaitQueue, due: Option<u64>) -> Result<(), WaitRefused> {
        queue.register(self.task, due.unwrap_or(NO_DEADLINE))?;
        self.arch.set_wakeup(nearest_timed_deadline());
        Ok(())
    }

    /// [`WaitQueue::rearm`] the task's filed row on `queue` for the deadline
    /// `scan` answers at the current time, and re-point the timed one-shot.
    pub fn rearm(&self, queue: &WaitQueue, scan: impl FnOnce(u64) -> Option<u64>) {
        queue.rearm(self.task, || scan(self.now_ns()));
        self.arch.set_wakeup(nearest_timed_deadline());
    }

    /// The monotonic clock deadlines are set against.
    #[must_use]
    pub fn now_ns(&self) -> u64 {
        self.arch.now_ns()
    }
}

/// The wait-queue holding the bound CPU-frequency mechanism
/// (`cpufreq_wait`). At most one waiter: the machine has one mechanism.
///
/// Woken by [`cpufreq_wake`] when work arrives on an idle CPU or a program is
/// launched, and by the timed [`WaitQueue::sweep`] at the deadline the
/// governor parked it on — one response window ahead while the rate is above
/// the minimum, and never once it has settled there, so a quiet machine takes
/// no wakeup at all.
pub static CPUFREQ_WAITQ: WaitQueue = WaitQueue::new();

/// Request a wake of the bound frequency mechanism because the machine's
/// performance demand rose.
///
/// Called from the dispatch loop's idle brackets and from the `spawn` path,
/// which are dispatcher and task context respectively — never an interrupt
/// handler — but the loop calls it with device interrupts masked around its
/// park, so it only *flags* the queue ([`WaitQueue::request_wake`]) and the
/// real `unpark` runs at the next dispatcher-context [`drain_pending_wakes`].
/// The caller has already established that the rate is not already at its
/// ceiling, so this is never a wake with nothing to say.
pub fn cpufreq_wake() {
    CPUFREQ_WAITQ.request_wake();
}

/// The wait-queue a kernel task sleeps on until a deadline
/// ([`crate::sleep::park_until`]). Only the timed sweep releases it, so no
/// device interrupt or event elsewhere cuts a sleep short.
pub static SLEEP_WAITQ: WaitQueue = WaitQueue::new();

/// One row per user thread, filed when its gate is installed and armed only
/// while a timed `futex_wait` runs ([`WaitQueue::arm`]), so a futex timeout
/// needs no memory. Only the timed sweep releases it.
pub static FUTEX_TIMER_WAITQ: WaitQueue = WaitQueue::new();

/// The wait-queue holding `hw_tree_wait` callers (Design D P-2). Woken by
/// the [`crate::HwTreeSource`] store on every change to the discovered
/// hardware tree and by the timed sweep below.
pub static HW_TREE_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every `hw_tree_wait` caller because the discovered hardware tree
/// changed (the store's generation advanced). A fail-safe no-op before the
/// arch hook is installed.
pub fn hw_tree_wake() {
    if let Some(arch) = wait_arch() {
        HW_TREE_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding `users_db_wait` callers (`plans/PI.md` P11). A
/// `login` spawned before the root is mounted parks here off the
/// run queue (**no** busy yield) instead of re-reading
/// `users_db_read` in a yield loop, which flooded the audit log with one
/// ERROR per poll. It is woken by [`users_db_wake`] the instant the unlock
/// reaches a terminal outcome — [`LateUsersDb::install`] published a
/// database, or [`LateUsersDb::resolve`] gave up with none — or, with a
/// finite timeout, by the timed [`WaitQueue::sweep`] below. Each woken
/// waiter re-checks whether the database is still pending and either returns
/// or parks again, so a wake is harmless if it was spurious and the check-then-park race is closed by the scheduler's
/// wake-pending token (the same interlock `hw_tree_wait` uses).
///
/// [`LateUsersDb::install`]: crate::users::LateUsersDb::install
/// [`LateUsersDb::resolve`]: crate::users::LateUsersDb::resolve
pub static USERS_DB_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every `users_db_wait` caller because the user database left its
/// pending state (a database was installed, or the unlock gave up); each
/// re-checks the pending condition and either returns or parks again. A
/// fail-safe no-op before the arch hook is installed.
pub fn users_db_wake() {
    if let Some(arch) = wait_arch() {
        USERS_DB_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding `spawn` callers whose store-bundle path arrived
/// while the on-disk application store is still *pending* (the boot kthread
/// that publishes the `/System` mount has not reached a terminal state).
/// Woken by [`app_store_wake`] the instant the
/// [`crate::appspawn::AppStore`] readiness latch resolves — available or
/// unavailable — whereupon each waiter re-checks the latch and proceeds or
/// fails closed. The wait is untimed (registered with [`NO_DEADLINE`]): the
/// boot path always resolves the latch, so only an explicit wake releases a
/// waiter, never the timed sweep.
pub static APP_STORE_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every store-bundle `spawn` caller because the application-store
/// readiness latch resolved; each re-checks the latch and either proceeds
/// or fails closed. A fail-safe no-op before the arch hook is installed.
pub fn app_store_wake() {
    if let Some(arch) = wait_arch() {
        APP_STORE_WAITQ.wake_all(arch);
    }
}

/// The wait-queue of those waiting for a program another task is loading, and
/// of a task loading one nobody waits for while it leaves the disk to others,
/// each keyed by the load (`crate::launch_load`); and, with no key, of whoever
/// is to read something only for later while the boot wants the disk
/// ([`crate::appspawn::AppStore::await_ahead`]).
pub static APP_LOAD_WAITQ: WaitQueue = WaitQueue::new();

/// Wake whoever is parked on the load `key` names: it is over, or somebody now
/// waits for it; with no key, whoever the boot now lets read for later. A
/// fail-safe no-op before the arch hook is installed.
pub(crate) fn app_load_wake(key: WakeKey) {
    if let Some(arch) = wait_arch() {
        APP_LOAD_WAITQ.wake_key(arch, key);
    }
}

/// The wait-queue holding a desktop session parked on a `SeatInput`
/// wait-set member while its seat's keyboard and pointer channels are both
/// empty (`plans/DISPLAY.md` D7a). Only wait-sets that actually contain a
/// `SeatInput` member register here (`waitset_wait` checks the membership
/// first), so the pointer-rate wakes a drag produces never touch an
/// unrelated waitset waiter (no thundering herd). It is woken by
/// [`seat_input_wake`] when a record is routed to a held seat's desktop
/// channel **and** when a lease ends (release, revoke, seat destruction),
/// so a session that lost its seat wakes and observes the typed refusal on
/// its next drain instead of parking forever. Waiters carry their
/// wait-set's own deadline semantics; the check-then-park race is closed by
/// the scheduler's wake-pending token, exactly as the other queues.
pub static SEAT_INPUT_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every desktop session parked on a `SeatInput` wait-set member
/// because a record was routed to a held seat's desktop channel or a seat
/// lease ended; each re-scans its members and parks again when nothing is
/// ready. A fail-safe no-op before the arch hook is installed.
///
/// A broadcast, not a wake-one: the registry does not track which waiter
/// observes which seat, and only seat-input waiters register on this queue,
/// so the blast radius is the (small) set of desktop sessions — one per
/// held seat.
pub fn seat_input_wake() {
    if let Some(arch) = wait_arch() {
        SEAT_INPUT_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding `ipc_call` callers (Design D D2b). A caller parks
/// here after posting its request to a [`tairix_kernel_ipc::call::CallEndpoint`]
/// and is woken by [`call_wake`] when the bound server replies (no busy
/// yield). `ipc_call` itself carries no timeout, so its waiters register
/// with [`NO_DEADLINE`] and only an explicit wake releases them; the async
/// `call_post` transport and a `CallReply` wait-set member do register a
/// finite per-request deadline, which the timed [`WaitQueue::sweep`]
/// releases so a caller whose device wedged observes the timeout instead of
/// parking forever.
pub static CALL_WAITQ: WaitQueue = WaitQueue::new();

/// Wake every parked `ipc_call` caller because a [`CallEndpoint`] reply (or
/// cancellation) arrived; each re-checks its ticket and either claims the
/// reply or parks again. A fail-safe no-op before the arch hook is installed.
///
/// Only the fallback for a poster that carried no scheduler identity: a
/// reply, a withdrawal and an endpoint's destruction each name the threads
/// they concern ([`call_wake_named`]), so unrelated parked callers stay parked
/// (wake-one, not a thundering herd).
///
/// [`CallEndpoint`]: tairix_kernel_ipc::call::CallEndpoint
pub fn call_wake() {
    if let Some(arch) = wait_arch() {
        CALL_WAITQ.wake_all(arch);
    }
}

/// Wake exactly the `ipc_call` caller `task` parked on [`CALL_WAITQ`]
/// because *its* ticket was replied (the poster's scheduler id captured at
/// post time). A caller that is not parked is running and will claim the
/// reply on its own next poll, so the miss is benign. A fail-safe no-op
/// before the arch hook is installed.
pub fn call_wake_task(task: TaskId) {
    if let Some(arch) = wait_arch() {
        let _ = CALL_WAITQ.wake_task(arch, task);
    }
}

/// Wake every thread a call endpoint named once its locks were released: the
/// threads a call's end concerns and those waiting for the room it freed.
pub fn call_woken(woken: &tairix_kernel_ipc::Woken) {
    call_wake_named(woken.tasks());
}

/// Wake each of the `tasks` a call endpoint named once its locks were
/// released. A `0` names a poster with no scheduler identity, which only the
/// broadcast reaches.
pub fn call_wake_named(tasks: impl Iterator<Item = TaskId>) {
    let mut broadcast = false;
    for task in tasks {
        if task == 0 {
            broadcast = true;
        } else {
            call_wake_task(task);
        }
    }
    if broadcast {
        call_wake();
    }
}

/// The wait-queue holding the threads parked on a wait-set observing a message
/// port, each under that port's [`port_key`]. A port belongs to a process and
/// any of its threads may wait on it, so a delivery wakes whichever threads
/// wait on that port and no other waiter. Delivery is an explicit event, so
/// every waiter registers with [`NO_DEADLINE`].
pub static PORT_WAITQ: WaitQueue = WaitQueue::new();

/// The key a thread waiting on message port `port` registers under on
/// [`PORT_WAITQ`]. The queue holds no other rows, so every port id, zero
/// among them, is a key of its own.
#[must_use]
pub const fn port_key(port: u64) -> WakeKey {
    WakeKey::new(port)
}

/// Wake the threads waiting on message port `port`, which a message was just
/// delivered to; each re-scans its members and either reports or parks again.
/// A fail-safe no-op before the arch hook is installed.
pub fn port_wake(port: u64) {
    if let Some(arch) = wait_arch() {
        let _ = PORT_WAITQ.wake_key(arch, port_key(port));
    }
}

/// The wait-queue holding senders parked on a `PortRoom` wait-set member —
/// a task that has a message a full mailbox refused and waits for the
/// receiver to free a slot rather than dropping the message or polling for
/// capacity. Room carries no deadline of its own, so every waiter registers
/// with [`NO_DEADLINE`] and is released only by an explicit wake (the
/// wait-set's own timeout still bounds the wait through `IRQ_WAITQ`).
///
/// Joined only by a wait-set that actually holds a `PortRoom` member, so
/// ordinary mailbox traffic never disturbs a waiter that did not ask about
/// room.
pub static PORT_ROOM_WAITQ: WaitQueue = WaitQueue::new();

/// Wake exactly the senders `tasks` parked on [`PORT_ROOM_WAITQ`] because the
/// mailbox each is waiting on freed a slot or went away (the port records its
/// room waiters, so a drain or a teardown names them and no other). A sender
/// that is not parked is running and will retry on its own, so the miss is
/// benign. A `0` names a wait the port could not record, which only a wake of
/// every sender waiting for room reaches. A no-op before the arch hook is
/// installed.
pub fn port_room_wake_named(tasks: impl Iterator<Item = TaskId>) {
    let Some(arch) = wait_arch() else {
        return;
    };
    let mut broadcast = false;
    for task in tasks {
        if task == 0 {
            broadcast = true;
        } else {
            let _ = PORT_ROOM_WAITQ.wake_task(arch, task);
        }
    }
    if broadcast {
        PORT_ROOM_WAITQ.wake_all(arch);
    }
}

/// The wait-queue holding the threads a peer's exit wakes: those watching a
/// process end through a wait-set's `PeerExit` member.
pub static PEER_EXIT_WAITQ: WaitQueue = WaitQueue::new();

/// The wait-queue holding the threads waiting for their own process's
/// `ipc-queue-bytes` budget: a `PortRoom` wait-set member whose send the
/// budget refuses, wherever the process's charges are held. Each waits under
/// its process's [`budget_key`]. A release of one of those charges another
/// party makes — a receive of one of the process's messages, the collection,
/// withdrawal or timeout of one of its calls, none of which the member's own
/// port need see — wakes one of them, the oldest no release has chosen yet,
/// and one that waits on after it looks, or leaves without sending, passes
/// the wake to the next ([`budget_pass`], [`budget_unwatch`]); one whose wait
/// ends on room it is to send into keeps it, and passes it on from where it
/// stood once it has sent or should its next call be another
/// ([`budget_pass_on`]): one release never wakes all a process's threads. A
/// change to the process's limit, which may make room for all of them, and a
/// call endpoint's destruction, for each caller whose calls it cancelled,
/// wake every waiter of the process ([`budget_released_all`]), and a port's
/// teardown, which releases many processes' charges at once, every waiter. A
/// release looks at [`WaitQueue::is_empty`] first, so it costs a fence and a
/// load while nobody waits.
pub static BUDGET_WAITQ: WaitQueue = WaitQueue::choosing();

/// The key a thread of `process` waits for its budget under on
/// [`BUDGET_WAITQ`].
#[must_use]
pub const fn budget_key(process: ProcessId) -> WakeKey {
    WakeKey::new(process.0)
}

/// Register `task` as waiting for `process`'s budget, in room a pledge kept
/// when `pledged` ([`WaitQueue::register_pledged`]), before the look that
/// would park it: the fence orders the registration before that look as
/// [`budget_released`]'s orders a release before its look at the queue, so
/// either the look sees the release or the release sees the registration.
///
/// # Errors
///
/// [`WaitRefused`] when its row cannot be filed; nothing is.
pub fn budget_watch(process: ProcessId, task: TaskId, pledged: bool) -> Result<(), WaitRefused> {
    let key = budget_key(process);
    if pledged {
        BUDGET_WAITQ.register_pledged(key, task, NO_DEADLINE)?;
    } else {
        BUDGET_WAITQ.register_keyed(key, task, NO_DEADLINE)?;
    }
    fence(Ordering::SeqCst);
    Ok(())
}

/// Forget `task`'s wait for `process`'s budget: its wait ended without a
/// send, so a release that chose it passes to the next waiter. The row goes
/// and its choice is read in one step, so a release landing however late is
/// passed on, never dropped with the row.
pub fn budget_unwatch(process: ProcessId, task: TaskId) {
    if let Some(chosen) = BUDGET_WAITQ.deregister_chosen(budget_key(process), task) {
        budget_pass_on(chosen);
    }
}

/// Forget `task`'s wait for `process`'s budget: its wait ended on room it is
/// to send into, so a release it was woken for is its own, answered as where
/// it stood for [`budget_pass_on`] once it has sent or should it not send.
#[must_use]
pub fn budget_spent(process: ProcessId, task: TaskId) -> Option<Chosen> {
    BUDGET_WAITQ.deregister_chosen(budget_key(process), task)
}

/// Pass on a release a waiter kept as it left, once it has sent or should it
/// not: to the next of its process's waiters behind where it stood, for whom
/// the release may have left room too.
pub fn budget_pass_on(chosen: Chosen) {
    if let Some(arch) = budget_waker() {
        let _ = BUDGET_WAITQ.pass_on(arch, chosen);
    }
}

/// `task` looked at `process`'s budget after a release woke it, and waits on:
/// the release passes to the next of the process's waiters.
pub fn budget_pass(process: ProcessId, task: TaskId) {
    if let Some(arch) = wait_arch() {
        let _ = BUDGET_WAITQ.hand_on(arch, budget_key(process), task);
    }
}

/// Wake one thread waiting for `process`'s budget, which a charge it held
/// just gave back: the oldest no release has chosen yet. Called once the
/// charge is dropped, outside every IPC lock.
pub fn budget_released(process: ProcessId) {
    if let Some(arch) = budget_waker() {
        let _ = BUDGET_WAITQ.wake_key_first(arch, budget_key(process));
    }
}

/// Wake every thread waiting for `process`'s budget: a new limit may make room
/// for all of them, and a teardown gave back what many of its calls held at
/// once.
pub fn budget_released_all(process: ProcessId) {
    if let Some(arch) = budget_waker() {
        let _ = BUDGET_WAITQ.wake_key(arch, budget_key(process));
    }
}

/// Wake every thread waiting for budget: a teardown gave back charges of many
/// processes at once.
pub fn budget_released_everywhere() {
    if let Some(arch) = budget_waker() {
        BUDGET_WAITQ.wake_all(arch);
    }
}

/// The hook to wake budget waiters through, or [`None`] while nobody waits or
/// before the hook is installed.
fn budget_waker() -> Option<&'static (dyn WaitQueueArch + 'static)> {
    fence(Ordering::SeqCst);
    if BUDGET_WAITQ.is_empty() {
        return None;
    }
    wait_arch()
}

/// The wait-queue an image attach parks on until its volume's filesystem
/// driver serves or refuses it (`plans/DISK-IMAGES.md`). Timed: the attach
/// judges its driver's liveness at each deadline it registers.
pub static VOLUME_ATTACH_WAITQ: WaitQueue = WaitQueue::new();

/// Wake the attach `task` waits in: its volume was served, refused or
/// retracted. A fail-safe no-op before the arch hook is installed.
pub fn volume_attach_wake(task: TaskId) {
    if let Some(arch) = wait_arch() {
        let _ = VOLUME_ATTACH_WAITQ.wake_task(arch, task);
    }
}

/// Drop every registration `task` holds on every global queue.
///
/// Called from the one per-thread retirement path. A thread that dies inside
/// the kernel never unwinds to its own `deregister`, so without this its rows
/// outlive it: scheduler ids are drawn at random and never reused, so the
/// rows accumulate for the life of the boot — and a row left at a FIFO head
/// is worse than a leak, because a counted wake ([`WaitQueue::wake_n`])
/// spends itself on it and the live waiter behind stays parked.
///
/// A [`SleepLock`](crate::SleepLock)'s line is embedded in the mount or device
/// that owns it and is reachable from no registry, so it is not walked here:
/// its rows are reaped by the release that next looks at the line, and go with
/// their owner when it is dropped.
pub fn retire_task(task: TaskId) {
    for entry in ALL_QUEUES {
        entry.queue.deregister_task(task);
    }
}

/// One global wait queue and the shared machinery it takes part in.
struct GlobalQueue {
    queue: &'static WaitQueue,
    /// A park site can register a *finite deadline* here, so the timed sweep
    /// ([`run_timed_sweep`]) must release an elapsed one and the one-shot
    /// arming ([`nearest_timed_deadline`]) must count it. A queue swept but
    /// not counted loses its wake to another queue's later arming; one
    /// counted but not swept re-arms the timer on a deadline nothing
    /// releases.
    timed: bool,
    /// Its wake is *flagged* from a context that cannot take a lock
    /// ([`WaitQueue::request_wake`]) and performed later in dispatcher
    /// context, so the drain that consumes the flag
    /// ([`drain_pending_wakes`]) and the preemption gate that must
    /// reschedule for the drain to be reached
    /// ([`has_pending_deferred_wake`]) must both see it. On one and not the
    /// other either strands a flagged wake on a lone-task CPU or never
    /// consumes it at all.
    deferred: bool,
}

/// Every global wait queue, with the paths each joins.
///
/// **One list.** Each of the five folds below is a filter over it, and
/// retirement ([`WaitQueue::deregister_task`]) walks all of it — so a queue
/// can be
/// forgotten by exactly one thing, adding it here, rather than by any of
/// five. Holding the membership as separate per-path lists is what let a
/// queue sit on the sweep and not the arming, and left the six queues on
/// neither list unreachable from a path that has to name them all.
static ALL_QUEUES: &[GlobalQueue] = &[
    GlobalQueue {
        queue: &SERVE_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &CONSOLE_WAITQ,
        timed: true,
        deferred: true,
    },
    GlobalQueue {
        queue: &PROCWAIT_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &STREAM_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &FILE_LOCK_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &SIGNAL_INTAKE_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &IRQ_WAITQ,
        timed: true,
        deferred: true,
    },
    GlobalQueue {
        queue: &NOTICE_WAITQ,
        timed: false,
        deferred: true,
    },
    GlobalQueue {
        queue: &FOREGROUND_WAITQ,
        timed: false,
        deferred: true,
    },
    GlobalQueue {
        queue: &FSWATCH_WAITQ,
        timed: false,
        deferred: true,
    },
    GlobalQueue {
        queue: &WRITEBACK_WAITQ,
        timed: true,
        deferred: true,
    },
    GlobalQueue {
        queue: &CPUFREQ_WAITQ,
        timed: true,
        deferred: true,
    },
    GlobalQueue {
        queue: &CONSOLE_DAMAGE_WAITQ,
        timed: false,
        deferred: true,
    },
    GlobalQueue {
        queue: &DEFERRED_FREE_WAITQ,
        timed: true,
        deferred: true,
    },
    GlobalQueue {
        queue: &RECLAIM_WAITQ,
        timed: false,
        deferred: true,
    },
    GlobalQueue {
        queue: &SLEEP_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &FUTEX_TIMER_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &HW_TREE_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &USERS_DB_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &APP_STORE_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &APP_LOAD_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &SEAT_INPUT_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &CALL_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &PORT_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &PORT_ROOM_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &BUDGET_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &VOLUME_ATTACH_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &LEASE_BREAK_WAITQ,
        timed: true,
        deferred: false,
    },
    GlobalQueue {
        queue: &LEASE_HOLDER_WAITQ,
        timed: false,
        deferred: false,
    },
    GlobalQueue {
        queue: &LEASE_ROOM_WAITQ,
        timed: false,
        deferred: false,
    },
];

/// The queues a park site can register a finite deadline on.
fn timed_queues() -> impl Iterator<Item = &'static WaitQueue> {
    ALL_QUEUES
        .iter()
        .filter(|entry| entry.timed)
        .map(|entry| entry.queue)
}

/// The queues whose wake is flagged in one context and performed in another.
fn deferred_queues() -> impl Iterator<Item = &'static WaitQueue> {
    ALL_QUEUES
        .iter()
        .filter(|entry| entry.deferred)
        .map(|entry| entry.queue)
}

/// Lock-free "the timed-wake one-shot fired and a deadline sweep is owed"
/// flag, set by [`timed_wake_sweep`] in the timer ISR and consumed by
/// [`drain_pending_wakes`] in dispatcher context (the
/// ISR stays lock-free; the scheduler's `unpark` runs at a safe point).
static TIMED_SWEEP_PENDING: AtomicBool = AtomicBool::new(false);

/// Request a timed-wake sweep because the architecture one-shot fired.
///
/// Called from the arch timer ISR (every armed one-shot expiry) so a
/// finite-timeout wait is honoured even when the CPU has no runnable task
/// to preempt. **Lock-free**: it only sets
/// `TIMED_SWEEP_PENDING`; the real per-queue [`WaitQueue::sweep`] +
/// `unpark` + one-shot re-arm runs at the next dispatcher-context
/// [`drain_pending_wakes`], never in the ISR (which must not take the
/// wait-queue or scheduler locks a task it interrupted may hold).
pub fn timed_wake_sweep() {
    TIMED_SWEEP_PENDING.store(true, Ordering::Release);
}

/// The absolute monotonic deadline a relative `timeout_ns` names, or
/// [`NO_DEADLINE`] for [`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS).
///
/// Every other value is added to `now_ns` and clamped one nanosecond short of
/// [`NO_DEADLINE`], so a span long enough to saturate still names a *deadline*
/// the sweep fires rather than silently becoming an indefinite wait. The one
/// definition every timed park is to take; the sites still adding by hand are
/// `plans/OPEN-DEFECTS.md` D455.
#[must_use]
pub fn deadline_for(now_ns: u64, timeout_ns: u64) -> u64 {
    if timeout_ns == tairix_abi::NO_TIMEOUT_NS {
        return NO_DEADLINE;
    }
    now_ns.saturating_add(timeout_ns).min(NO_DEADLINE - 1)
}

/// Perform the actual deadline sweep across every timed wait-queue and
/// re-arm the one-shot to the next pending deadline. Runs only in
/// dispatcher context, out of [`drain_pending_wakes`].
fn run_timed_sweep(arch: &dyn WaitQueueArch) {
    let now = arch.now_ns();
    for queue in timed_queues() {
        queue.sweep(arch, now);
    }
    // Re-arm to the soonest deadline *any* queue still needs, so no finite
    // timeout is dropped because another queue armed a later one-shot.
    arch.set_wakeup(nearest_timed_deadline());
}

/// Perform every wake the interrupt handlers deferred, at a safe
/// dispatcher-context point.
///
/// The fully preemptive kernel runs in-kernel tasks with device IRQs
/// enabled, so an ISR must never take the wait-queue
/// or scheduler locks a task it interrupted may hold. Instead the ISR
/// flags a pending wake ([`WaitQueue::request_wake`] / [`timed_wake_sweep`])
/// and the dispatch loop calls this between scheduler steps and before it
/// idles, where taking those locks is safe. It performs the real
/// [`WaitQueue::wake_all`] for every flagged deferred-wake queue
/// and the deadline `run_timed_sweep`, unparking the affected tasks.
///
/// Returns `true` if any wake was owed (a task may now be runnable), so
/// the caller re-steps the scheduler rather than idling. A fail-safe
/// no-op before the arch hook is installed.
pub fn drain_pending_wakes() -> bool {
    let Some(arch) = wait_arch() else {
        return false;
    };
    let mut woke = false;
    for queue in deferred_queues() {
        woke |= queue.perform_flagged(arch);
    }
    // Deadline sweep flagged by the timer one-shot.
    if TIMED_SWEEP_PENDING.load(Ordering::Relaxed)
        && TIMED_SWEEP_PENDING.swap(false, Ordering::AcqRel)
    {
        run_timed_sweep(arch);
        woke = true;
    }
    woke
}

/// Non-consuming peek: whether any deferred-wake queue has a
/// flagged wake awaiting its dispatcher-context [`drain_pending_wakes`].
///
/// The preemption gate consults this so a timer tick on a CPU whose only
/// task is the one about to be preempted still reschedules when a wake is
/// owed — the woken task must reach `drain_pending_wakes`, which only runs
/// after the dispatch loop regains control. Without it, gating the tick
/// purely on "is there another runnable task" would strand a just-flagged
/// device wake until the next tick (or forever, on a lone-task CPU).
///
/// It deliberately excludes the timed-sweep-pending flag: the per-tick
/// timer callback sets that flag on **every** fired one-shot, so it is set
/// again the instant after each drain and would make the gate perpetually
/// true — defeating the whole point. Whether a timed sweep genuinely owes
/// a reschedule is answered by [`timed_wake_due`] (a deadline has actually
/// elapsed), not by the flag alone.
#[must_use]
pub fn has_pending_deferred_wake() -> bool {
    deferred_queues().any(WaitQueue::wake_is_pending)
}

/// Whether a timed waiter's finite deadline has already elapsed, so the
/// dispatcher-context timed sweep ([`drain_pending_wakes`]) owes it a wake.
///
/// The preemption gate consults this: a fired quantum tick on a lone-task
/// CPU must still reschedule when a sleeping task's timeout has come due
/// (the sweep — which releases it and makes it a competitor — only runs
/// once the dispatch loop regains control). A timed waiter whose deadline
/// is still in the future does **not** owe a reschedule, so a lone task
/// keeps running until the deadline actually arrives. `false` before the
/// arch clock hook is installed (nothing can be parked with a deadline).
#[must_use]
pub fn timed_wake_due() -> bool {
    match (nearest_timed_deadline(), wait_now_ns()) {
        (Some(deadline), Some(now)) => deadline <= now,
        _ => false,
    }
}

/// The installed arch hook's monotonic clock, for a consumer that times a
/// wait (the console readers' secret-feedback animation ticks), or [`None`]
/// before the hook is installed — on such a build nothing can park, so no
/// deadline is ever awaited against a missing clock.
#[must_use]
pub fn wait_now_ns() -> Option<u64> {
    wait_arch().map(WaitQueueArch::now_ns)
}

/// Re-point the timed-wake one-shot at the soonest deadline any waiter
/// still needs (or clear it when none does). Called by a park site after
/// registering a finite deadline — so the wake fires even on an
/// otherwise-idle CPU — and after deregistering one, so a finished timed
/// wait never leaves a stale arming behind. A fail-safe no-op before the
/// arch hook is installed.
pub fn rearm_timed_wakeup() {
    if let Some(arch) = wait_arch() {
        arch.set_wakeup(nearest_timed_deadline());
    }
}

/// Deregister `task` from [`CONSOLE_WAITQ`] and — only when its wait had
/// registered a finite `deadline_ns` — re-point the timed one-shot at
/// whatever any remaining waiter needs, so a finished animated console wait
/// (a secret-feedback tick) never leaves a stale arming behind while an
/// ordinary untimed read pays nothing extra. The one definition both
/// blocking console readers (`BlockingConsoleRead` and the unlock
/// kthread's reader) share.
pub fn console_deregister(task: TaskId, deadline_ns: u64) {
    CONSOLE_WAITQ.deregister(task);
    if deadline_ns != NO_DEADLINE {
        rearm_timed_wakeup();
    }
}

/// The soonest finite deadline pending across every timed queue, or
/// [`None`] if none has one. A park site
/// arms the one-shot to this so registering a *later* deadline never delays
/// an already-pending earlier wake.
#[must_use]
pub fn nearest_timed_deadline() -> Option<u64> {
    timed_queues()
        .filter_map(WaitQueue::earliest_deadline)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The wake paths themselves are allocation-free; the recording mock is
    // ordinary test code and grows without a bound to respect.
    use alloc::vec::Vec;
    use core::cell::RefCell;

    /// A mock [`WaitQueueArch`] recording every `unpark` and `set_wakeup`,
    /// with a settable monotonic clock, so the wait-queue logic is testable
    /// without a real scheduler or timer.
    struct MockArch {
        unparked: RefCell<Vec<TaskId>>,
        /// Number of [`WaitQueueArch::set_wakeup`] calls (`0` = never
        /// called), and the most recent argument. Split into a count plus
        /// an `Option<u64>` rather than an `Option<Option<u64>>` so the
        /// three states are distinguished without the `option_option` lint.
        wakeup_calls: RefCell<u32>,
        last_wakeup: RefCell<Option<u64>>,
        now: RefCell<u64>,
        /// Tasks the scheduler answers `false` for: retired while still
        /// registered, so they can never run again. Per task rather than a
        /// single switch, because the wake paths have to keep going past one
        /// and release the live waiters behind it.
        unwakeable: RefCell<Vec<TaskId>>,
    }

    impl MockArch {
        fn new() -> Self {
            Self {
                unparked: RefCell::new(Vec::new()),
                wakeup_calls: RefCell::new(0),
                last_wakeup: RefCell::new(None),
                now: RefCell::new(0),
                unwakeable: RefCell::new(Vec::new()),
            }
        }

        /// Model `id` as retired: the scheduler can never run it again.
        fn refuse(&self, id: TaskId) {
            self.unwakeable.borrow_mut().push(id);
        }
    }

    // SAFETY: the tests are single-threaded; `MockArch` is never shared
    // across threads. `WaitQueueArch: Sync` is satisfied structurally only
    // for the trait-object call, which never happens concurrently here.
    unsafe impl Sync for MockArch {}

    impl WaitQueueArch for MockArch {
        fn unpark(&self, id: TaskId) -> bool {
            self.unparked.borrow_mut().push(id);
            !self.unwakeable.borrow().contains(&id)
        }
        fn now_ns(&self) -> u64 {
            *self.now.borrow()
        }
        fn set_wakeup(&self, deadline_ns: Option<u64>) {
            *self.wakeup_calls.borrow_mut() += 1;
            *self.last_wakeup.borrow_mut() = deadline_ns;
        }
    }

    /// A waiter set larger than one lock-sized batch is still released in
    /// full, and in arrival order.
    ///
    /// The wake paths hand out ids a batch at a time so they never allocate
    /// under the queue's spinlock; the risk that trades against is a walk
    /// that loses its place at a batch boundary and strands every waiter
    /// past the first `WAKE_BATCH`.
    #[test]
    fn a_wake_all_larger_than_one_batch_releases_every_waiter_in_order() {
        let q = WaitQueue::new();
        let arch = MockArch::new();
        let total = WAKE_BATCH * 2 + 7;
        for i in 0..total {
            q.register(i as TaskId, NO_DEADLINE).expect("filed");
        }
        q.wake_all(&arch);
        let woken = arch.unparked.borrow();
        assert_eq!(woken.len(), total);
        for (i, id) in woken.iter().enumerate() {
            assert_eq!(*id, i as TaskId, "arrival order held across batches");
        }
    }

    /// `wake_n` stops at exactly `count` even when that lands mid-batch, and
    /// takes the oldest waiters — the FIFO head, not whichever batch boundary
    /// the walk happened to reach.
    #[test]
    fn a_counted_wake_stops_mid_batch_at_the_oldest_waiters() {
        let q = WaitQueue::new();
        let arch = MockArch::new();
        for i in 0..(WAKE_BATCH * 2) {
            q.register(i as TaskId, NO_DEADLINE).expect("filed");
        }
        let want = WAKE_BATCH + 3;
        assert_eq!(q.wake_n(&arch, want), want);
        let woken = arch.unparked.borrow();
        assert_eq!(woken.len(), want);
        for (i, id) in woken.iter().enumerate() {
            assert_eq!(*id, i as TaskId);
        }
    }

    /// The timed sweep clears an expired set larger than one batch, and
    /// leaves the queue with nothing still owed a deadline wake.
    #[test]
    fn a_sweep_larger_than_one_batch_expires_every_deadline() {
        let q = WaitQueue::new();
        let arch = MockArch::new();
        let total = WAKE_BATCH * 2 + 1;
        for i in 0..total {
            q.register(i as TaskId, 100).expect("filed");
        }
        q.sweep(&arch, 100);
        assert_eq!(arch.unparked.borrow().len(), total);
        assert_eq!(
            q.earliest_deadline(),
            None,
            "a fired deadline is consumed, so the one-shot is not re-armed in the past"
        );
    }

    /// A keyed wake spanning several batches releases that key's waiters and
    /// nobody else's — the cursor must resume inside the key's range rather
    /// than restarting at the whole set.
    #[test]
    fn a_keyed_wake_larger_than_one_batch_leaves_other_keys_parked() {
        let q = WaitQueue::new();
        let arch = MockArch::new();
        let wanted = WakeKey::new(1);
        let other = WakeKey::new(2);
        let total = WAKE_BATCH + 5;
        for i in 0..total {
            q.register_keyed(wanted, i as TaskId, NO_DEADLINE)
                .expect("filed");
            q.register_keyed(other, (1000 + i) as TaskId, NO_DEADLINE)
                .expect("filed");
        }
        assert_eq!(q.wake_key(&arch, wanted), total);
        let woken = arch.unparked.borrow();
        assert_eq!(woken.len(), total);
        assert!(
            woken.iter().all(|&id| id < 1000),
            "a waiter on another key stays parked"
        );
    }

    /// The queue the system gauge's band flags is one the drain consumes: were
    /// it not, a deeper band would shrink nothing that lies idle.
    #[test]
    fn the_queue_a_deeper_band_flags_is_on_the_drain() {
        let queue = crate::memstats::MEM_STATS.reclaim_waitq();
        assert!(deferred_queues().any(|drained| core::ptr::eq(drained, queue)));
    }

    /// The defect this guards: a named queue is only useful if every shared
    /// path folds over it. A `cpufreq_wake` whose flag no drain consumes
    /// never reaches the mechanism, so a machine that had settled low would
    /// stay there through the work that arrived; and a review deadline no
    /// sweep visits and no arming counts would never fire, so a quiescing
    /// machine would never step back down.
    ///
    /// Membership in the two shared lists is the whole property, since the
    /// drain, the preemption gate, the sweep and the one-shot arming are
    /// each a fold over one of them. Asserted structurally rather than by
    /// driving the live paths: the queues are process-global and this
    /// binary's tests run concurrently, so a registration or a sweep here
    /// would perturb whichever sibling is using them, and reading another
    /// queue's flag would be a race, not a test. The one live observation is
    /// this hook's own flag, and monotonically — set, then observe set.
    #[test]
    fn the_frequency_queue_is_on_every_shared_path() {
        let cpufreq: *const WaitQueue = &raw const CPUFREQ_WAITQ;
        assert!(
            deferred_queues().any(|queue| core::ptr::eq(queue, cpufreq)),
            "the drain must consume a flagged frequency wake and the preemption \
             gate must see it, or a lone-task CPU never reschedules to reach the \
             drain"
        );
        assert!(
            timed_queues().any(|queue| core::ptr::eq(queue, cpufreq)),
            "the timed sweep must release the governor's review deadline and the \
             one-shot arming must count it, or the rate never steps down"
        );

        cpufreq_wake();
        assert!(
            CPUFREQ_WAITQ.wake_is_pending(),
            "the hook must flag the queue those paths fold over"
        );
        assert!(
            CPUFREQ_WAITQ.take_wake_pending(),
            "the flag must be the one the drain consumes"
        );
    }

    #[test]
    fn register_is_idempotent_and_updates_the_deadline() {
        let q = WaitQueue::new();
        q.register(7, 100).expect("filed");
        q.register(7, 250).expect("filed");
        // One waiter, with the updated deadline.
        assert_eq!(q.earliest_deadline(), Some(250));
        assert!(!q.is_empty());
        q.deregister(7);
        assert!(q.is_empty());
        // Deregistering an absent task is a no-op.
        q.deregister(7);
    }

    #[test]
    fn wake_all_unparks_every_registered_waiter() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, NO_DEADLINE).expect("filed");
        q.register(2, 500).expect("filed");
        q.wake_all(&arch);
        let mut got = arch.unparked.borrow().clone();
        got.sort_unstable();
        assert_eq!(got, alloc::vec![1, 2], "both waiters woken");
    }

    #[test]
    fn wake_one_preserves_fifo_registration_order() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(7, NO_DEADLINE).expect("filed");
        q.register(3, NO_DEADLINE).expect("filed");

        assert!(q.wake_one(&arch));
        assert_eq!(*arch.unparked.borrow(), alloc::vec![7]);
        q.deregister(7);
        assert!(q.wake_one(&arch));
        assert_eq!(*arch.unparked.borrow(), alloc::vec![7, 3]);
        q.deregister(3);
        assert!(!q.wake_one(&arch));
    }

    #[test]
    fn wake_task_unparks_only_the_named_registered_waiter() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, NO_DEADLINE).expect("filed");
        q.register(2, NO_DEADLINE).expect("filed");
        // The addressed wake releases its one target; the other waiter
        // stays parked (wake-one, never a thundering herd).
        assert!(q.wake_task(&arch, 2));
        assert_eq!(*arch.unparked.borrow(), alloc::vec![2]);
        // An unregistered target is a benign no-op: the task is running
        // and will observe the event on its own next poll.
        assert!(!q.wake_task(&arch, 9));
        assert_eq!(*arch.unparked.borrow(), alloc::vec![2]);
    }

    /// The keyed wake is what keeps one shared queue from being a
    /// machine-wide broadcast: an event on one object releases that object's
    /// waiters and leaves every other object's parked.
    #[test]
    fn an_addressed_wake_reports_the_landing_not_the_registration() {
        // A registered waiter the scheduler can no longer run is not a woken
        // waiter. Reading the row's existence as the answer is what let a
        // `SleepLock` hand ownership to a retired task and close the lock for
        // good (`plans/OPEN-DEFECTS.md` D112).
        let q = WaitQueue::new();
        let arch = MockArch::new();
        q.register(3, NO_DEADLINE).expect("filed");
        assert!(q.wake_task(&arch, 3));

        arch.refuse(3);
        assert!(
            !q.wake_task(&arch, 3),
            "a row existed, but the wake did not land"
        );
        assert!(
            q.is_empty(),
            "and the row went with it: a task that can never run is not a waiter"
        );
        assert!(
            !q.wake_task(&arch, 4),
            "and an absent waiter is still false"
        );
    }

    #[test]
    fn a_counted_wake_never_spends_itself_on_a_row_it_could_not_wake() {
        // A thread killed while parked leaves its row behind, and a counted
        // wake used to report the unparks it *issued* rather than the ones
        // that landed: `wake_n(_, 1)` over that row answered "one woken" and
        // released nobody, so the live waiter behind it stayed parked.
        let q = WaitQueue::new();
        let arch = MockArch::new();
        q.register(1, NO_DEADLINE).expect("filed");
        q.register(2, NO_DEADLINE).expect("filed");
        arch.refuse(1);

        assert_eq!(q.wake_n(&arch, 1), 1, "one waiter was asked for");
        assert_eq!(
            arch.unparked.borrow().as_slice(),
            &[1, 2],
            "the corpse was passed over and the live waiter woken"
        );
        // The corpse is gone and the woken waiter keeps its row until it
        // deregisters itself, which is the lost-wake discipline.
        q.deregister(2);
        assert!(q.is_empty(), "the row that could not be woken was reaped");
    }

    #[test]
    fn a_retiring_task_leaves_no_row_on_any_key() {
        // Nothing deregisters a waiter on its behalf, so a thread that dies
        // inside the kernel would otherwise leave a row under every key it
        // held — for the life of the boot, since ids are never reused.
        let q = WaitQueue::new();
        let arch = MockArch::new();
        let (first, second) = (WakeKey::new(1), WakeKey::new(2));
        q.register_keyed(first, 7, NO_DEADLINE).expect("filed");
        q.register_keyed(second, 7, 4_000).expect("filed");
        q.register(7, NO_DEADLINE).expect("filed");
        q.register_keyed(first, 8, 9_000).expect("filed");

        q.deregister_task(7);

        assert!(!q.is_empty(), "the surviving waiter is untouched");
        assert_eq!(
            q.earliest_deadline(),
            Some(9_000),
            "the retired task's deadline left the index with its row"
        );
        assert_eq!(q.wake_key(&arch, first), 1, "only the survivor is there");
        assert_eq!(q.wake_key(&arch, second), 0);
        assert!(!q.wake_task(&arch, 7), "no unkeyed row either");
        assert_eq!(arch.unparked.borrow().as_slice(), &[8]);
    }

    #[test]
    fn wake_key_releases_one_conditions_waiters_and_no_others() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        let (mine, theirs) = (WakeKey::new(1), WakeKey::new(2));
        q.register_keyed(mine, 1, NO_DEADLINE).expect("filed");
        q.register_keyed(mine, 2, NO_DEADLINE).expect("filed");
        q.register_keyed(theirs, 3, NO_DEADLINE).expect("filed");

        assert_eq!(q.wake_key(&arch, mine), 2);
        let mut got = arch.unparked.borrow().clone();
        got.sort_unstable();
        assert_eq!(got, alloc::vec![1, 2], "the other condition stayed parked");

        // A key nobody waits on wakes nobody, and the queue-wide broadcast
        // still reaches every key.
        assert_eq!(q.wake_key(&arch, WakeKey::new(99)), 0);
        arch.unparked.borrow_mut().clear();
        q.wake_all(&arch);
        let mut got = arch.unparked.borrow().clone();
        got.sort_unstable();
        assert_eq!(got, alloc::vec![1, 2, 3]);
    }

    /// A key scopes membership as well as the wake: the same task waiting on
    /// two conditions holds two registrations, each addressable and removable
    /// on its own, and the unkeyed forms are just the [`WakeKey::NONE`] one.
    #[test]
    fn a_registration_is_the_task_and_its_key_together() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        let (a, b) = (WakeKey::new(11), WakeKey::new(12));
        q.register_keyed(a, 5, NO_DEADLINE).expect("filed");
        q.register_keyed(b, 5, NO_DEADLINE).expect("filed");
        q.register(5, NO_DEADLINE).expect("filed");

        assert!(q.wake_waiter(&arch, a, 5));
        assert!(q.wake_waiter(&arch, b, 5));
        assert!(q.wake_task(&arch, 5), "the unkeyed registration is its own");
        assert!(!q.wake_waiter(&arch, WakeKey::new(13), 5));

        q.deregister_keyed(a, 5);
        assert!(!q.wake_waiter(&arch, a, 5), "only that key was released");
        assert!(q.wake_waiter(&arch, b, 5));
        assert!(q.wake_task(&arch, 5));
        q.deregister_keyed(b, 5);
        q.deregister(5);
        assert!(q.is_empty());
    }

    /// A keyed waiter's finite deadline joins the one deadline index every
    /// timed wait shares, so a timed `stream_read` needs no per-object queue
    /// for the sweep to find it.
    #[test]
    fn a_keyed_waiter_is_swept_by_its_deadline_like_any_other() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        let key = WakeKey::new(21);
        q.register_keyed(key, 8, 400).expect("filed");
        assert_eq!(q.earliest_deadline(), Some(400));
        q.sweep(&arch, 399);
        assert!(arch.unparked.borrow().is_empty(), "not yet due");
        q.sweep(&arch, 400);
        assert_eq!(*arch.unparked.borrow(), alloc::vec![8]);
        // The fired deadline is consumed but the waiter keeps its place, so an
        // edge wake on its key still finds it.
        assert_eq!(q.earliest_deadline(), None);
        assert_eq!(q.wake_key(&arch, key), 1);
        q.deregister_keyed(key, 8);
    }

    #[test]
    fn sweep_releases_only_expired_finite_deadlines() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, NO_DEADLINE).expect("filed"); // never by timeout
        q.register(2, 100).expect("filed"); // expired at now=150
        q.register(3, 1000).expect("filed"); // not yet
        q.sweep(&arch, 150);
        assert_eq!(
            *arch.unparked.borrow(),
            alloc::vec![2],
            "only the elapsed finite deadline is released"
        );
    }

    #[test]
    fn sweep_consumes_the_fired_deadline_so_it_cannot_re_arm_in_the_past() {
        // A fired timed deadline must be consumed by the sweep, not left in
        // the index for the woken waiter to clear. A waiter released by
        // timeout but then woken/retired by another path (or that exits)
        // never re-parks to deregister; if `sweep` left its entry,
        // `earliest_deadline` would keep returning an already-elapsed time,
        // the timer one-shot would re-arm in the past and fire immediately,
        // and the dispatch loop would spin without ever idling — the
        // console-starving hard-lockup this regresses.
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, 100).expect("filed");
        // The first sweep past the deadline releases the waiter exactly once.
        q.sweep(&arch, 150);
        assert_eq!(*arch.unparked.borrow(), alloc::vec![1]);
        // The deadline is consumed: nothing is left to perpetually re-arm the
        // one-shot in the past.
        assert_eq!(
            q.earliest_deadline(),
            None,
            "the fired deadline is removed from the index"
        );
        // A second sweep (the waiter never re-parked) releases nobody — no
        // stale entry, so no perpetual re-arm and no dispatch-loop spin.
        q.sweep(&arch, 200);
        assert_eq!(
            *arch.unparked.borrow(),
            alloc::vec![1],
            "a consumed deadline is not swept again"
        );
        // The waiter keeps its FIFO slot (register-before-retest / edge wakes).
        assert!(!q.is_empty(), "the waiter itself stays registered");
        assert!(q.wake_one(&arch), "and is still the FIFO head");
        // On its next park it re-registers a fresh deadline cleanly.
        q.register(1, 500).expect("filed");
        assert_eq!(q.earliest_deadline(), Some(500));
    }

    /// An edge wake leaves the woken waiter's deadline indexed, so a deadline
    /// published while it reads its state must find it disarmed: `wake_by`
    /// then raises a wake rather than taking the deadline about to be replaced
    /// as covering the new one.
    #[test]
    fn a_deadline_published_while_the_waiter_reads_raises_a_wake() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, 100).expect("filed");
        q.wake_all(&arch);
        assert_eq!(q.earliest_deadline(), Some(100), "an edge wake leaves it");
        q.rearm(1, || {
            q.wake_by(150);
            None
        });
        assert!(
            q.take_wake_pending(),
            "the later deadline is not slept through"
        );
        assert_eq!(q.earliest_deadline(), None);
        q.rearm(1, || Some(300));
        assert_eq!(q.earliest_deadline(), Some(300));
        assert!(!q.take_wake_pending());
    }

    #[test]
    fn earliest_deadline_ignores_no_deadline_waiters() {
        let q = WaitQueue::new();
        q.register(1, NO_DEADLINE).expect("filed");
        assert_eq!(q.earliest_deadline(), None, "an infinite wait arms nothing");
        q.register(2, 900).expect("filed");
        q.register(3, 400).expect("filed");
        assert_eq!(q.earliest_deadline(), Some(400), "the soonest finite one");
    }

    #[test]
    fn an_empty_queue_arms_no_wakeup() {
        let q = WaitQueue::new();
        assert_eq!(q.earliest_deadline(), None);
        assert!(q.is_empty());
    }

    #[test]
    fn set_wakeup_records_the_latest_arming_through_the_arch() {
        let arch = MockArch::new();
        assert_eq!(*arch.wakeup_calls.borrow(), 0, "never called yet");
        arch.set_wakeup(Some(900));
        assert_eq!(*arch.last_wakeup.borrow(), Some(900));
        // Clearing the timed arming records `None`, distinguished from
        // "never called" by the call count.
        arch.set_wakeup(None);
        assert_eq!(*arch.last_wakeup.borrow(), None);
        assert_eq!(*arch.wakeup_calls.borrow(), 2);
    }

    #[test]
    fn request_wake_is_a_lock_free_one_shot_flag() {
        // The interrupt-context wake request sets a flag without touching
        // the waiter lock; the dispatcher consumes it exactly once
        // (the ISR is lock-free, the unpark deferred).
        let q = WaitQueue::new();
        assert!(!q.take_wake_pending(), "fresh queue owes no wake");
        q.request_wake();
        // Idempotent set: a second request before a drain does not stack.
        q.request_wake();
        assert!(q.take_wake_pending(), "the flagged wake is observed once");
        assert!(
            !q.take_wake_pending(),
            "the flag is cleared by the consuming drain"
        );
    }

    #[test]
    fn re_registration_preserves_fifo_position() {
        // A waiter that re-registers (re-arming after a spurious wake) keeps
        // its place in line: the older task is still the FIFO head, never
        // overtaken by a task that arrived later — the stated no-starvation
        // guarantee.
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(7, NO_DEADLINE).expect("filed");
        q.register(3, NO_DEADLINE).expect("filed");
        // 7 re-arms with a new (finite) deadline; its FIFO seq is retained.
        q.register(7, 500).expect("filed");
        assert!(q.wake_one(&arch));
        assert_eq!(
            *arch.unparked.borrow(),
            alloc::vec![7],
            "re-register keeps FIFO head"
        );
    }

    #[test]
    fn re_registration_re_indexes_the_deadline() {
        // Updating a present waiter's deadline moves it in the ordered
        // deadline index rather than leaving a stale entry behind.
        let q = WaitQueue::new();
        q.register(1, 900).expect("filed");
        assert_eq!(q.earliest_deadline(), Some(900));
        // Tighten it, then relax it: the index always reflects the current
        // value, with no duplicate stale (900, _) entry lingering.
        q.register(1, 300).expect("filed");
        assert_eq!(q.earliest_deadline(), Some(300));
        q.register(1, NO_DEADLINE).expect("filed");
        assert_eq!(
            q.earliest_deadline(),
            None,
            "relaxing to no-deadline clears the arming"
        );
        assert!(!q.is_empty(), "the waiter itself is still registered");
    }

    #[test]
    fn sweep_visits_only_the_expired_prefix_in_deadline_order() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, 300).expect("filed");
        q.register(2, 100).expect("filed");
        q.register(3, 200).expect("filed");
        q.register(4, NO_DEADLINE).expect("filed");
        q.sweep(&arch, 250);
        // Exactly the finite deadlines at or before 250, in ascending
        // deadline order (100 then 200); 300 and the untimed waiter stay.
        assert_eq!(*arch.unparked.borrow(), alloc::vec![2, 3]);
    }

    /// Both kernel-owned notice topics publish from a context that cannot
    /// take a lock — the pressure gauge's band-change hook fires inside an
    /// allocation path, a mount mutation holds the filesystem's locks — so
    /// the wake is only *flagged*; the flag is what the preemption gate sees
    /// and what the dispatcher-context drain consumes.
    ///
    /// Every assertion here is monotone in the shared flag (set, then
    /// observe set), never "observe clear": the flag is process-global
    /// and the test binary runs concurrently, so asserting it is clear
    /// would be a race, not a test.
    #[test]
    fn a_notice_topic_change_flags_a_deferred_wake_without_unparking() {
        notice_wake(NoticeTopic::MemoryPressure);

        assert!(NOTICE_WAITQ.wake_is_pending(), "the change owes a wake");
        assert!(
            has_pending_deferred_wake(),
            "a lone-task CPU must still reschedule so the drain can run"
        );
        assert!(
            NOTICE_WAITQ.take_wake_pending(),
            "the drain consumes the owed wake"
        );
    }

    /// A topic moving wakes its own subscribers and leaves the others parked:
    /// a band change no longer wakes every task that watches the mounts.
    #[test]
    fn a_topic_moving_wakes_its_own_subscribers_alone() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register_keyed(notice_key(NoticeTopic::Mounts), 1, NO_DEADLINE)
            .expect("filed");
        q.register_keyed(notice_key(NoticeTopic::MemoryPressure), 2, NO_DEADLINE)
            .expect("filed");
        wake_moved_topics(&q, &arch, 1 << NoticeTopic::MemoryPressure.as_u32());
        assert_eq!(*arch.unparked.borrow(), alloc::vec![2]);
    }

    /// A drain that takes the wake a fire requested finds the line it was
    /// raised for: the fire releases the line's owed bit before the queue's
    /// flag, and the drain acquires the flag before taking the bits. Run on
    /// real threads, since these are `core` atomics no model interleaves; a
    /// notice topic's bit pairs with the flag the same way.
    #[test]
    fn a_drain_that_takes_a_fires_wake_finds_its_line() {
        use tairix_kernel_irq::IrqTable;

        // The interpreter preempts at random points in every round, so it
        // needs far fewer rounds than hardware to reach the racing orders.
        const ROUNDS: u64 = if cfg!(miri) { 1_000 } else { 400_000 };
        let table = IrqTable::new(7);
        let bound = table.bind(1, ProcessId(1)).expect("bound");
        let keeper = idle_keeper();
        let queue = WaitQueue::new();
        let round = AtomicU64::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for r in 1..=ROUNDS {
                    while round.load(Ordering::Acquire) != r {
                        core::hint::spin_loop();
                    }
                    let _ = table.fire(1, &Masks);
                    queue.request_wake();
                }
            });
            for r in 1..=ROUNDS {
                round.store(r, Ordering::Release);
                while !queue.take_wake_pending() {
                    core::hint::spin_loop();
                }
                let mut found = false;
                table.deliver(&Masks, &keeper, &mut |handle| {
                    found |= handle == bound.handle;
                });
                assert!(found, "round {r}: the drain took the wake but not its line");
            }
        });
    }

    /// A controller whose every line can be masked.
    struct Masks;
    impl tairix_kernel_irq::IrqController for Masks {
        fn mask(&self, _line: u32) -> Result<(), tairix_kernel_irq::MaskError> {
            Ok(())
        }
    }
    static MASKS: Masks = Masks;

    /// A keeper over a machine with no drivers, for lines no driver shares or
    /// is ended for.
    fn idle_keeper() -> LineKeeper {
        use alloc::boxed::Box;
        LineKeeper {
            aspaces: crate::forever(Box::new(RwLock::new(AddressSpaceRegistry::new()))),
            caps: crate::forever(Box::new(RwLock::new(CapTable::new()))),
            end: &|_, _| panic!("no driver to end"),
            audit: crate::forever(Box::new(crate::test_sink::TestSink::new())),
        }
    }

    /// A fire wakes the waiters of the bindings it has news for alone: neither
    /// another's nor a wait-set's timer row, which only its deadline releases.
    /// A broadcast, or a queue no table names bindings for, still reaches
    /// everyone.
    #[test]
    fn a_fire_wakes_the_waiters_it_has_news_for_alone() {
        use tairix_kernel_irq::IrqTable;

        let arch = MockArch::new();
        let table = IrqTable::new(31);
        let owner = ProcessId(7);
        let q = WaitQueue::new();
        for (line, task) in [(7, 1), (9, 2)] {
            let bound = table.bind(line, owner).expect("binds");
            q.register_keyed(irq_key(bound.handle), task, NO_DEADLINE)
                .expect("filed");
        }
        q.register(3, 1_000).expect("filed");
        let _ = table.fire(7, &Masks);
        let lines = IrqLines {
            table: crate::forever(alloc::boxed::Box::new(table)),
            controller: &MASKS,
            keeper: idle_keeper(),
        };
        deliver_fires(&q, &arch, Some(&lines), false);
        assert_eq!(*arch.unparked.borrow(), alloc::vec![1]);

        arch.unparked.borrow_mut().clear();
        deliver_fires(&q, &arch, Some(&lines), true);
        assert_eq!(arch.unparked.borrow().len(), 3, "a broadcast reaches all");
        arch.unparked.borrow_mut().clear();
        deliver_fires(&q, &arch, None, false);
        assert_eq!(
            arch.unparked.borrow().len(),
            3,
            "and so does a fire with no table"
        );
    }

    /// The deferred wake silences the drivers a storm on a kernel service's
    /// line was charged to before it wakes them, so the wake carries the news,
    /// and records each, a device no driver has bound among them.
    #[test]
    fn the_wake_after_a_charged_storm_silences_the_sharers_it_wakes() {
        use alloc::boxed::Box;
        use tairix_kernel_irq::{
            FireOutcome, Gate, IrqTable, MonotonicClock, Sharer, Trigger, WaitStep,
        };

        struct Frozen;
        impl MonotonicClock for Frozen {
            fn now_ns(&self) -> u64 {
                1_000
            }
        }
        struct Counting {
            raised: AtomicBool,
            shuts: &'static AtomicU64,
        }
        impl Gate for Counting {
            fn raised(&self) -> bool {
                self.raised.load(Ordering::SeqCst)
            }
            fn shut(&self) {
                self.raised.store(false, Ordering::SeqCst);
                self.shuts.fetch_add(1, Ordering::SeqCst);
            }
        }

        let arch = MockArch::new();
        let table: &'static IrqTable = crate::forever(Box::new(IrqTable::new(31)));
        table
            .set_clock(crate::forever(Box::new(Frozen)))
            .expect("installs once");
        let shuts: &'static AtomicU64 = crate::forever(Box::new(AtomicU64::new(0)));
        let sharer = |node| {
            let raised = AtomicBool::new(true);
            Sharer::new(node, Box::new(Counting { raised, shuts }))
        };
        table
            .bind_kernel(
                7,
                Some(Trigger::Level),
                ProcessId(0x99),
                alloc::vec![sharer(4), sharer(6)],
            )
            .expect("binds");
        let driver = table
            .bind_wired(7, Trigger::Level, ProcessId(5), 4)
            .expect("joins");
        let q = WaitQueue::new();
        q.register_keyed(irq_key(driver.handle), 1, NO_DEADLINE)
            .expect("filed");
        let charged = (0..1_000_000)
            .map(|_| table.fire(7, &Masks))
            .any(|outcome| outcome == Ok(FireOutcome::Charged));
        assert!(charged, "the storm is charged to the sharer");

        let sink: &'static crate::test_sink::TestSink =
            crate::forever(Box::new(crate::test_sink::TestSink::new()));
        let lines = IrqLines {
            table,
            controller: &MASKS,
            keeper: LineKeeper {
                audit: sink,
                ..idle_keeper()
            },
        };
        deliver_fires(&q, &arch, Some(&lines), false);
        assert_eq!(shuts.load(Ordering::SeqCst), 2, "each device silenced");
        assert_eq!(
            *arch.unparked.borrow(),
            alloc::vec![1],
            "and the driver's waiter woken"
        );
        let recorded: alloc::vec::Vec<_> = sink
            .snapshot()
            .into_iter()
            .filter(|event| event.id.0 == 4319)
            .map(|event| event.fields)
            .collect();
        let fields = |owner: &str, node: &str| {
            [
                ("owner", owner),
                ("node", node),
                ("line", "7"),
                ("cause", "storm"),
            ]
            .map(|(key, value)| (key.into(), value.into()))
            .to_vec()
        };
        assert_eq!(
            recorded,
            [fields("5", "4"), fields("null", "6")],
            "each silence recorded as it happens"
        );
        assert_eq!(
            table.try_wait_step(driver.handle, ProcessId(5), 1_000, u64::MAX),
            WaitStep::Silenced
        );
    }

    /// The driver of a device that goes on storming is the process driving its
    /// node, whether or not it has bound the line, ended as the instance it is
    /// and recorded; a node with none has nobody to end.
    #[test]
    fn a_storming_device_s_driver_is_ended_as_the_instance_driving_its_node() {
        use alloc::boxed::Box;
        use alloc::vec::Vec;
        use tairix_kernel_irq::SharerKeeper;

        const DRIVER: ProcessId = ProcessId(5);
        static ENDED: SpinLock<Vec<(ProcessId, ProcId)>> = SpinLock::new(Vec::new());

        let sink: &'static crate::test_sink::TestSink =
            crate::forever(Box::new(crate::test_sink::TestSink::new()));
        let keeper = LineKeeper {
            end: &|process, instance| {
                ENDED.lock().push((process, instance));
                true
            },
            audit: sink,
            ..idle_keeper()
        };
        keeper.end_driver(4, 7);
        assert!(!keeper.driven(4));
        assert!(ENDED.lock().is_empty(), "nobody drives it");
        let before = keeper.admissions();

        let instance = ProcId::from_raw([0x5C; 16]);
        let record = tairix_kernel_sec::TaskCapabilities::derive(
            DRIVER,
            tairix_kernel_sec::UserId(0),
            tairix_caps::CapabilitySet::empty(),
            tairix_caps::CapabilitySet::empty(),
            &crate::test_sink::TestSink::new(),
        )
        .expect("derived")
        .with_proc_id(instance);
        keeper.caps.write().insert(record).expect("inserted");
        keeper
            .aspaces
            .write()
            .admit_driver(DRIVER, 4, crate::iommu::DmaPath::Untranslated)
            .expect("a free node");
        assert!(keeper.driven(4) && !keeper.driven(6));
        assert_ne!(keeper.admissions(), before);
        keeper.end_driver(6, 7);
        keeper.end_driver(4, 7);
        assert_eq!(*ENDED.lock(), [(DRIVER, instance)]);
        let recorded: Vec<_> = sink
            .snapshot()
            .into_iter()
            .map(|event| (event.id.0, event.fields))
            .collect();
        let fields = [("owner", "5"), ("node", "4"), ("line", "7")]
            .map(|(key, value)| (key.into(), value.into()))
            .to_vec();
        assert_eq!(recorded, [(4329, fields)]);
    }

    /// A released pin only flags the flusher's queue; the dispatcher-context
    /// drain is what unparks it. Monotone in the shared flag, as above.
    #[test]
    fn a_reap_request_flags_the_flusher_without_unparking() {
        request_writeback_reap();
        assert!(
            WRITEBACK_WAITQ.wake_is_pending(),
            "the request owes the flusher a wake"
        );
        assert!(has_pending_deferred_wake());
    }

    /// The one-shot flag semantics the pressure hook relies on, proved on
    /// a private queue so no other test's band change can perturb it: a
    /// wake requested once is reported once, and requesting it does not
    /// itself unpark anybody.
    #[test]
    fn a_flagged_wake_is_reported_exactly_once() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(11, NO_DEADLINE).expect("filed");

        q.request_wake();
        assert!(
            arch.unparked.borrow().is_empty(),
            "flagging must not unpark from the flagging context"
        );
        assert!(q.take_wake_pending());
        assert!(!q.take_wake_pending(), "one shot");

        q.wake_all(&arch);
        assert_eq!(*arch.unparked.borrow(), alloc::vec![11]);
    }

    #[test]
    fn deregister_removes_from_every_index() {
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(1, 100).expect("filed");
        q.register(2, 200).expect("filed");
        q.deregister(1);
        // Gone from the deadline index (earliest is now 2's), from the FIFO
        // order (oldest is now 2), and from membership.
        assert_eq!(q.earliest_deadline(), Some(200));
        assert!(q.wake_one(&arch));
        assert_eq!(
            *arch.unparked.borrow(),
            alloc::vec![2],
            "the oldest is now 2"
        );
        assert!(!q.wake_task(&arch, 1), "no longer a member");
        assert!(q.wake_task(&arch, 2));
    }

    #[test]
    fn wake_one_round_robins_without_starving_under_repeated_contention() {
        // Model the FIFO service loop a wake-one consumer drives: wake the
        // head, it resumes and deregisters, the next-oldest becomes head.
        // Every waiter is served exactly once, in arrival order — no task is
        // starved however many rounds run.
        let arch = MockArch::new();
        let q = WaitQueue::new();
        for id in [10, 20, 30, 40] {
            q.register(id, NO_DEADLINE).expect("filed");
        }
        for round in 0..4 {
            assert!(q.wake_one(&arch));
            let head = arch.unparked.borrow()[round];
            q.deregister(head);
        }
        assert!(!q.wake_one(&arch), "queue drained");
        assert_eq!(*arch.unparked.borrow(), alloc::vec![10, 20, 30, 40]);
    }

    #[test]
    fn request_wake_does_not_itself_unpark() {
        // Requesting a wake only flags it; no waiter is unparked until a
        // dispatcher-context drain runs `wake_all`. (Here we observe that
        // `request_wake` performs no `unpark` by checking it leaves the
        // waiter set untouched and only sets the flag.)
        let arch = MockArch::new();
        let q = WaitQueue::new();
        q.register(5, NO_DEADLINE).expect("filed");
        q.request_wake();
        assert!(
            arch.unparked.borrow().is_empty(),
            "the request defers the unpark"
        );
        // The deferred drain (modelled here by the take + wake_all the
        // real `drain_pending_wakes` performs) does the actual unpark.
        assert!(q.take_wake_pending());
        q.wake_all(&arch);
        assert_eq!(*arch.unparked.borrow(), alloc::vec![5]);
    }

    /// A queue's rows are counted through every path that changes them, so a
    /// waker reading the count without the lock sees nobody waits exactly
    /// when nobody does: a count left high costs every release the lock, and
    /// one left low loses a wake.
    #[test]
    fn a_queue_counts_its_rows_through_every_path_that_changes_them() {
        let q = WaitQueue::new();
        let arch = MockArch::new();
        assert!(q.is_empty());
        q.register(1, NO_DEADLINE).expect("filed");
        q.register(1, 50).expect("filed");
        q.register_keyed(WakeKey::new(4), 2, NO_DEADLINE)
            .expect("filed");
        q.deregister(1);
        assert!(!q.is_empty(), "the keyed row is still there");
        q.deregister_keyed(WakeKey::new(4), 2);
        assert!(q.is_empty());
        q.register(3, NO_DEADLINE).expect("filed");
        q.deregister_task(3);
        assert!(q.is_empty(), "a retired task's rows are counted out");
        q.register(5, NO_DEADLINE).expect("filed");
        arch.refuse(5);
        q.wake_all(&arch);
        assert!(
            q.is_empty(),
            "a row no wake can land on is counted out as it is reaped"
        );
        q.register(6, NO_DEADLINE).expect("filed");
        arch.refuse(6);
        assert!(!q.wake_task(&arch, 6));
        assert!(q.is_empty(), "by an addressed wake too");
    }

    /// A release wakes the threads waiting for its own process's budget and
    /// nobody else's, a teardown's wakes every budget waiter, and a wait that
    /// ended is woken by neither.
    #[test]
    fn a_budget_release_wakes_only_its_own_processs_waiters() {
        let (_, mine) = crate::test_boot::claim_scheduler();
        let theirs = crate::test_boot::claim_peer_task();
        budget_watch(ProcessId(mine), mine, false).expect("filed");
        budget_watch(ProcessId(theirs), theirs, false).expect("filed");
        let _ = crate::test_boot::take_unparked();
        budget_released(ProcessId(mine));
        assert_eq!(crate::test_boot::take_unparked(), [mine]);
        budget_released_everywhere();
        let woken = crate::test_boot::take_unparked();
        assert!(woken.contains(&mine) && woken.contains(&theirs));
        budget_unwatch(ProcessId(mine), mine);
        budget_unwatch(ProcessId(theirs), theirs);
        budget_released(ProcessId(mine));
        budget_released_everywhere();
        let late = crate::test_boot::take_unparked();
        assert!(
            !late.contains(&mine) && !late.contains(&theirs),
            "an ended wait is not woken"
        );
    }

    /// A first wake on a key chooses the oldest waiter there alone; one chosen
    /// that finds nothing passes the wake to the next behind it, one never
    /// chosen passes nothing, and a task the scheduler can no longer run is
    /// passed over.
    #[test]
    fn a_first_wake_chooses_the_oldest_and_a_hand_on_passes_to_the_next() {
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(7);
        for task in [1, 2, 3, 4] {
            q.register_keyed(key, task, NO_DEADLINE).expect("filed");
        }
        q.register_keyed(WakeKey::new(8), 9, NO_DEADLINE)
            .expect("filed");
        assert!(q.wake_key_first(&arch, key));
        assert!(q.wake_key_first(&arch, key), "a second event, the next");
        assert_eq!(*arch.unparked.borrow(), [1, 2], "one wake an event");
        assert!(!q.hand_on(&arch, key, 3), "unchosen, it passes none");
        arch.refuse(3);
        assert!(q.hand_on(&arch, key, 1), "the oldest passes its wake on");
        assert_eq!(*arch.unparked.borrow(), [1, 2, 3, 4], "past the one gone");
        assert!(!q.hand_on(&arch, key, 4), "the last has none to pass to");
    }

    /// A waiter that leaves holding the wake that chose it keeps where it
    /// stood, so the wake passes on from there, once.
    #[test]
    fn a_kept_choice_passes_on_from_where_its_waiter_stood() {
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(7);
        for task in [1, 2, 3] {
            q.register_keyed(key, task, NO_DEADLINE).expect("filed");
        }
        assert!(q.wake_key_first(&arch, key));
        assert_eq!(q.deregister_chosen(key, 3), None, "unchosen, it keeps none");
        let kept = q
            .deregister_chosen(key, 1)
            .expect("chosen, it keeps the wake");
        assert!(q.pass_on(&arch, kept));
        assert_eq!(*arch.unparked.borrow(), [1, 2]);
        assert!(!q.pass_on(&arch, kept), "none unchosen is left behind it");
    }

    /// A choice draws on the waiters no wake has chosen, the oldest past where
    /// a passer stood whatever chosen waiters stand between, and one that
    /// passed its wake on may be chosen again.
    #[test]
    fn a_choice_skips_the_chosen_and_one_that_passed_its_wake_on_is_chosen_again() {
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(7);
        for task in 1..=5 {
            q.register_keyed(key, task, NO_DEADLINE).expect("filed");
        }
        for _ in 0..3 {
            assert!(q.wake_key_first(&arch, key));
        }
        assert!(q.hand_on(&arch, key, 1), "past the two chosen behind it");
        assert!(q.wake_key_first(&arch, key), "the one that passed, again");
        let kept = q
            .deregister_chosen(key, 3)
            .expect("chosen, it keeps its wake");
        assert!(q.pass_on(&arch, kept), "to the last, past every chosen one");
        assert!(!q.hand_on(&arch, key, 5), "none unchosen is left behind it");
        assert_eq!(*arch.unparked.borrow(), [1, 2, 3, 4, 1, 5]);
    }

    /// The interleaving a departing budget waiter met, step by step: its last
    /// look found it unchosen and passed nothing, a release then chose it, and
    /// its departure must answer that choice so the waiter behind it wakes.
    /// Dropping the row alone, as the departure did, lost the release.
    #[test]
    fn a_waiter_chosen_after_its_last_look_answers_the_choice_as_it_leaves() {
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(9);
        for task in [1, 2] {
            q.register_keyed(key, task, NO_DEADLINE).expect("filed");
        }
        assert!(
            !q.hand_on(&arch, key, 1),
            "unchosen, its last look passes nothing"
        );
        assert!(q.wake_key_first(&arch, key), "the release chooses it");
        let chosen = q
            .deregister_chosen(key, 1)
            .expect("its departure answers the choice");
        assert!(q.pass_on(&arch, chosen));
        assert_eq!(*arch.unparked.borrow(), [1, 2], "the waiter behind wakes");
    }

    /// A teardown's release wakes every thread waiting for that process's
    /// budget, and no other process's.
    #[test]
    fn a_wholesale_release_wakes_every_waiter_of_its_process_alone() {
        let (_, first) = crate::test_boot::claim_scheduler();
        let second = crate::test_boot::claim_peer_task();
        let theirs = crate::test_boot::claim_peer_task();
        let process = ProcessId(first);
        budget_watch(process, first, false).expect("filed");
        budget_watch(process, second, false).expect("filed");
        budget_watch(ProcessId(theirs), theirs, false).expect("filed");
        let _ = crate::test_boot::take_unparked();
        budget_released_all(process);
        let mut woken = crate::test_boot::take_unparked();
        woken.sort_unstable();
        let mut want = [first, second];
        want.sort_unstable();
        assert_eq!(woken, want);
        for (owner, task) in [
            (process, first),
            (process, second),
            (ProcessId(theirs), theirs),
        ] {
            budget_unwatch(owner, task);
        }
    }

    /// A release of a process's budget wakes one of its waiting threads, which
    /// passes it on if it waits on, and one whose wait ends on room it sends
    /// into keeps it: a process's budget never wakes all its threads.
    #[test]
    fn a_budget_release_wakes_one_waiter_which_passes_it_on_if_it_waits_on() {
        let (_, first) = crate::test_boot::claim_scheduler();
        let second = crate::test_boot::claim_peer_task();
        let process = ProcessId(first);
        for task in [first, second] {
            budget_watch(process, task, false).expect("filed");
        }
        let _ = crate::test_boot::take_unparked();
        budget_released(process);
        assert_eq!(crate::test_boot::take_unparked(), [first], "one");
        budget_pass(process, first);
        assert_eq!(crate::test_boot::take_unparked(), [second], "passed on");
        assert!(
            budget_spent(process, second).is_some(),
            "the release passed to it is its own"
        );
        budget_unwatch(process, first);
        assert!(
            crate::test_boot::take_unparked().is_empty(),
            "none left to pass to"
        );
    }

    /// The handshake the budget wake rests on, raced: the waiter registers and
    /// then looks at what its process holds, the releaser gives a charge back
    /// and then looks for waiters, and no lock orders the two. In every round
    /// the waiter sees the release or the release wakes the waiter.
    #[test]
    fn a_budget_wait_and_a_release_racing_never_both_miss() {
        extern crate std;

        // The interpreter preempts at random points in every round, so it
        // needs far fewer rounds than hardware to reach the racing orders.
        const ROUNDS: usize = if cfg!(miri) { 1_000 } else { 100_000 };
        const STOP: usize = usize::MAX;
        let (_, waiter) = crate::test_boot::claim_scheduler();
        let process = ProcessId(waiter);
        let charges = alloc::sync::Arc::new(tairix_kernel_sec::ResourceCharges::new());
        let (round, looked) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let saw_release = AtomicBool::new(false);
        let wait_for = |until: &dyn Fn() -> bool| {
            while !until() {
                std::thread::yield_now();
            }
        };
        let mut missed = None;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for this in 1..=ROUNDS {
                    wait_for(&|| {
                        let r = round.load(Ordering::Acquire);
                        r == this || r == STOP
                    });
                    if round.load(Ordering::Acquire) == STOP {
                        return;
                    }
                    budget_watch(process, waiter, false).expect("filed");
                    let held = charges.held(tairix_abi::LimitKind::IpcQueueBytes);
                    saw_release.store(held == 0, Ordering::Relaxed);
                    looked.store(this, Ordering::Release);
                }
            });
            for this in 1..=ROUNDS {
                let charge = charges
                    .charge(tairix_abi::LimitKind::IpcQueueBytes, 1, u64::MAX)
                    .expect("an unlimited charge");
                let _ = crate::test_boot::take_unparked();
                round.store(this, Ordering::Release);
                drop(charge);
                budget_released(process);
                wait_for(&|| looked.load(Ordering::Acquire) == this);
                let met = saw_release.load(Ordering::Relaxed)
                    || crate::test_boot::take_unparked().contains(&waiter);
                budget_unwatch(process, waiter);
                if !met {
                    missed = Some(this);
                    // Release the waiter, or the scope waits on it for ever.
                    round.store(STOP, Ordering::Release);
                    break;
                }
            }
        });
        assert_eq!(
            missed, None,
            "a wait for budget and the release it waited for missed each other"
        );
    }

    /// A waiter leaving without sending and a release of its process's budget,
    /// raced: the release chooses the leaver or the waiter behind it, and in
    /// every round the waiter behind wakes, the leaver passing on a release
    /// that chose it however late the choice landed.
    ///
    /// Regression: the leaver looked for a choice and then dropped its row, so
    /// a release choosing it between the two was lost.
    #[test]
    fn a_leaving_waiter_and_a_release_racing_never_lose_the_release() {
        extern crate std;

        // The interpreter preempts at random points in every round, so it
        // needs far fewer rounds than hardware to reach the racing orders.
        const ROUNDS: usize = if cfg!(miri) { 200 } else { 20_000 };
        const STOP: usize = usize::MAX;
        let (_, leaver) = crate::test_boot::claim_scheduler();
        let behind = crate::test_boot::claim_peer_task();
        let process = ProcessId(leaver);
        let (round, left) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let passed = AtomicBool::new(false);
        let wait_for = |until: &dyn Fn() -> bool| {
            while !until() {
                std::thread::yield_now();
            }
        };
        let mut lost = None;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Its own hook, which a release it passes on wakes through.
                let _ = crate::test_boot::claim_scheduler();
                for this in 1..=ROUNDS {
                    wait_for(&|| {
                        let r = round.load(Ordering::Acquire);
                        r == this || r == STOP
                    });
                    if round.load(Ordering::Acquire) == STOP {
                        return;
                    }
                    budget_unwatch(process, leaver);
                    let woke = crate::test_boot::take_unparked().contains(&behind);
                    passed.store(woke, Ordering::Relaxed);
                    left.store(this, Ordering::Release);
                }
            });
            for this in 1..=ROUNDS {
                budget_watch(process, leaver, false).expect("filed");
                budget_watch(process, behind, false).expect("filed");
                let _ = crate::test_boot::take_unparked();
                round.store(this, Ordering::Release);
                budget_released(process);
                wait_for(&|| left.load(Ordering::Acquire) == this);
                let woke = passed.load(Ordering::Relaxed)
                    || crate::test_boot::take_unparked().contains(&behind);
                budget_unwatch(process, behind);
                if !woke {
                    lost = Some(this);
                    // Release the leaver, or the scope waits on it for ever.
                    round.store(STOP, Ordering::Release);
                    break;
                }
            }
        });
        assert_eq!(lost, None, "a release chosen for a leaving waiter was lost");
    }

    /// A registration the heap refuses at any of its allocations files
    /// nothing, and the wait is refused rather than the kernel aborted; once
    /// the heap has room the row files.
    ///
    /// Regression: the indices were `alloc` B-trees, whose insertion aborts on
    /// a refused node (`plans/OPEN-DEFECTS.md` D1682).
    #[test]
    fn a_registration_the_heap_refuses_files_nothing_and_never_aborts() {
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(3);
        let registered = crate::test_alloc::past_each_refusal(&Err(WaitRefused), || {
            let answer = q.register_keyed(key, 2, 500);
            if answer.is_err() {
                assert!(q.is_empty(), "a refusal filed a row");
                assert_eq!(q.earliest_deadline(), None, "or a deadline");
                assert!(!q.wake_key_first(&arch, key), "or a choice");
            }
            answer
        });
        assert_eq!(registered, Ok(()));
        assert_eq!(q.earliest_deadline(), Some(500));
        assert!(q.wake_key_first(&arch, key), "filed once the heap had room");
    }

    /// A filed row's deadline and its place in a choice come and go on paths
    /// that cannot fail, in the room it was filed with: a whole queue swept
    /// and re-armed, then chosen and handed back, needs nothing of the heap.
    #[test]
    fn a_filed_queue_rearms_and_hands_on_without_the_heap() {
        const ROWS: usize = 200;
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(5);
        for task in 1..=ROWS {
            q.register_keyed(key, task as TaskId, task as u64)
                .expect("filed");
        }
        arch.unparked.borrow_mut().reserve(4 * ROWS);
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        q.sweep(&arch, ROWS as u64);
        let rearmed = (1..=ROWS).rev().all(|task| {
            q.register_keyed(key, task as TaskId, (ROWS + task) as u64)
                .is_ok()
        });
        let chosen = (0..ROWS).all(|_| q.wake_key_first(&arch, key));
        let handed = (1..=ROWS)
            .rev()
            .filter(|&task| q.hand_on(&arch, key, task as TaskId))
            .count();
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(rearmed, "every row re-armed in its own room");
        assert!(chosen, "every row was chosen");
        assert_eq!(handed, ROWS - 1, "each passed its wake to the one behind");
        assert_eq!(q.earliest_deadline(), Some(ROWS as u64 + 1));
    }

    /// A re-arm moves a filed row and files no other, so it never needs the
    /// heap.
    #[test]
    fn a_rearm_moves_a_filed_row_and_files_no_other() {
        let q = WaitQueue::new();
        q.rearm(9, || Some(5));
        assert!(q.is_empty(), "nothing was filed");
        assert_eq!(q.earliest_deadline(), None);
        q.register(9, NO_DEADLINE).expect("filed");
        q.rearm(9, || Some(5));
        assert_eq!(q.earliest_deadline(), Some(5));
    }

    /// Rows pledged ahead file with the heap refusing, deadlines and choices
    /// included, and a pledge spent is room no further row is filed in.
    #[test]
    fn pledged_rows_file_without_the_heap() {
        const ROWS: usize = 64;
        let q = WaitQueue::choosing();
        let arch = MockArch::new();
        let key = WakeKey::new(6);
        q.pledge(ROWS).expect("pledged");
        arch.unparked.borrow_mut().reserve(2 * ROWS);
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let filed =
            (1..=ROWS).all(|task| q.register_pledged(key, task as TaskId, task as u64).is_ok());
        let beyond = q.register_pledged(key, ROWS as TaskId + 1, NO_DEADLINE);
        q.sweep(&arch, ROWS as u64 / 2);
        let chosen = q.wake_key_first(&arch, key);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(filed, "every pledged row filed");
        assert_eq!(beyond, Err(WaitRefused), "no pledge is left for another");
        assert!(chosen);
        assert_eq!(q.earliest_deadline(), Some(ROWS as u64 / 2 + 1));
    }

    /// Room pledged is never spent by a row that holds no pledge: rows filed
    /// without one take room of their own on top, so every pledged row still
    /// files once the heap refuses.
    #[test]
    fn an_unpledged_row_never_spends_pledged_room() {
        const PLEDGED: usize = 512;
        let q = WaitQueue::new();
        q.pledge(PLEDGED).expect("pledged");
        for task in 1..=PLEDGED {
            q.register(task as TaskId, NO_DEADLINE).expect("filed");
        }
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let pledged = (PLEDGED + 1..=2 * PLEDGED).all(|task| {
            q.register_pledged(WakeKey::NONE, task as TaskId, NO_DEADLINE)
                .is_ok()
        });
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(pledged, "the pledged room was all still there");
    }

    /// A pledged row's room comes back to its pledge when the row goes, so a
    /// pledge serves wait after wait; a released pledge leaves its rows filed.
    #[test]
    fn a_pledge_serves_every_wait_until_released() {
        let q = WaitQueue::new();
        q.pledge(1).expect("pledged");
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let waits = (1..=8).all(|task| {
            let filed = q.register_pledged(WakeKey::NONE, task, NO_DEADLINE).is_ok();
            q.deregister(task);
            filed
        });
        let held = q.register_pledged(WakeKey::NONE, 9, NO_DEADLINE);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(waits, "each wait filed in the one pledge's room");
        assert_eq!(held, Ok(()));
        q.unpledge(1);
        assert!(!q.is_empty(), "the row stays filed");
        q.deregister(9);
        assert!(q.is_empty());
        q.pledge(1).expect("pledged again");
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let again = q.register_pledged(WakeKey::NONE, 10, NO_DEADLINE);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(again, Ok(()), "the released row's room was kept");
    }
}
