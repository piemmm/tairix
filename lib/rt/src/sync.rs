//! Futex-backed synchronisation for a multi-threaded program: [`Mutex`] and
//! [`Condvar`] (`plans/THREADS.md` decision 5).
//!
//! Both are built on the single generic blocking primitive the kernel offers —
//! `futex_wait` / `futex_wake` over a 32-bit word in the process's own memory —
//! so an **uncontended** lock is a pair of atomic operations and never enters
//! the kernel at all, while a thread that must genuinely wait gives the CPU up
//! and is woken by the release. Nothing here spins where there is a futex to
//! wait on: on the host it is the host's own (`tairix_abi_trap::futex`), so a
//! host test's threads park and wake as a program's do. Without one — a
//! WebAssembly host build, whose threads cannot block, or a test thread whose
//! trap seam answers the call — a contended lock retries at once and a wait
//! returns as a spurious wake.
//!
//! # No poisoning
//!
//! A TAIRiX program has no unwinder: a panic writes its reason to `stderr` and
//! ends the *process* (`crate::entry!`'s handler), so a lock can never be left
//! held by a thread that unwound out of its critical section. There is
//! therefore no poison state and [`Mutex::lock`] is infallible — unlike the
//! hosted `std::sync::Mutex`, whose `Result` exists only to report a poisoned
//! lock.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::{Duration64, Errno};

/// The longest finite timeout the futex ABI can express: one nanosecond short
/// of no timeout, so a caller asking for an absurd span still gets a
/// *timeout* rather than an indefinite wait.
const MAX_TIMEOUT_NS: u64 = NO_TIMEOUT_NS - 1;

/// [`Mutex::state`]: free.
const UNLOCKED: u32 = 0;
/// [`Mutex::state`]: held, with no thread known to be waiting.
const LOCKED: u32 = 1;
/// [`Mutex::state`]: held, with at least one thread waiting — so the release
/// owes a wake.
const CONTENDED: u32 = 2;

/// Relative nanoseconds a `Duration64` names, clamped so it can never be
/// mistaken for [`NO_TIMEOUT_NS`]. A negative span is already elapsed and is
/// expressed as zero.
fn timeout_nanos(timeout: Duration64) -> u64 {
    timeout.saturating_total_nanos().min(MAX_TIMEOUT_NS)
}

/// The `Errno` a futex wait refused with, or [`None`] when it completed.
///
/// `None` is success, so an unreadable refusal must still read as *some*
/// error: the seam's fail-closed answer, never `None`.
fn futex_error(ret: i64) -> Option<Errno> {
    (ret < 0).then(|| Errno::from_syscall(ret))
}

/// Park until `word` is woken, unless it no longer holds `expected`.
fn wait_on(word: &AtomicU32, expected: u32, timeout_ns: u64) -> Option<Errno> {
    futex_error(crate::futex_wait(word, expected, timeout_ns))
}

/// Wake up to `count` threads parked on `word`; a word with no waiters wakes
/// no one.
fn wake_on(word: &AtomicU32, count: u32) {
    let _ = crate::futex_wake(word, count);
}

/// A mutual-exclusion lock guarding a `T`, whose uncontended acquire and
/// release are pure user-space atomics.
///
/// The lock word carries three states — free, held, and held-with-waiters — so
/// a release pays for a `futex_wake` syscall **only** when a thread is actually
/// parked on it. Contention parks rather than spins, so a long critical section
/// never pegs a core.
pub struct Mutex<T> {
    /// [`UNLOCKED`] / [`LOCKED`] / [`CONTENDED`]. This is the futex word, so it
    /// must stay a naturally aligned `u32`.
    state: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: the lock word serialises every access to `value`: a thread reaches
// the interior only while it holds the lock (through a `MutexGuard`, which
// releases it on drop), so at most one `&mut T` exists at a time. Sending the
// lock (and thus the `T`) to another thread requires `T: Send`, and sharing it
// requires nothing more, because the lock itself provides the exclusion.
unsafe impl<T: Send> Send for Mutex<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    /// A new unlocked mutex holding `value`.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self {
            state: AtomicU32::new(UNLOCKED),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the lock, blocking until it is free.
    ///
    /// The fast path is one compare-exchange. On contention the caller
    /// announces itself in the lock word and parks on it, so it consumes no CPU
    /// while it waits and the release wakes exactly one thread.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        if self
            .state
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.lock_contended();
        }
        MutexGuard {
            mutex: self,
            _not_send: PhantomData,
        }
    }

    /// Acquire the lock only if it is free right now.
    ///
    /// Returns [`None`] rather than blocking, so a caller with other work can
    /// do it instead of waiting.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.state
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| MutexGuard {
                mutex: self,
                _not_send: PhantomData,
            })
    }

    /// Borrow the interior directly, given exclusive access to the lock itself.
    ///
    /// No locking happens: `&mut self` already proves no other reference exists.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    /// Consume the lock and return the value it guarded.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }

    /// The blocking half of [`Self::lock`], kept out of line so the
    /// uncontended path stays a single inlined compare-exchange.
    ///
    /// Marking the word [`CONTENDED`] *before* parking is what makes the wait
    /// race-free: the release reads the word, so a holder releasing between the
    /// mark and the park sees the mark and issues the wake, and the kernel's
    /// own compare then finds the word changed and returns without parking.
    fn lock_contended(&self) {
        // A holder with no recorded waiter must learn there is one now.
        let mut seen = self.state.swap(CONTENDED, Ordering::Acquire);
        while seen != UNLOCKED {
            let _ = wait_on(&self.state, CONTENDED, NO_TIMEOUT_NS);
            seen = self.state.swap(CONTENDED, Ordering::Acquire);
        }
    }

    /// Release the lock, waking one waiter if the word says any is parked.
    fn unlock(&self) {
        if self.state.swap(UNLOCKED, Ordering::Release) == CONTENDED {
            // Wake exactly one: a `wake_all` here would be a thundering herd
            // where all but one thread immediately re-park.
            wake_on(&self.state, 1);
        }
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

/// Proof that the holder owns a [`Mutex`]'s interior, releasing it on drop.
///
/// Deliberately not [`Send`]: the exclusion a holder reasons about is scoped to
/// the thread that acquired the lock, so a guard handed to another thread would
/// let two threads believe they hold it.
pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
    _not_send: PhantomData<*const ()>,
}

impl<'a, T> MutexGuard<'a, T> {
    /// The lock this guard holds — what [`Condvar::wait`] re-acquires after its
    /// park.
    #[must_use]
    pub fn mutex(&self) -> &'a Mutex<T> {
        self.mutex
    }
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: holding this guard means holding the lock, so no other
        // reference to the interior exists.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as `deref`; `&mut self` additionally proves this guard is not
        // aliased.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.unlock();
    }
}

/// Whether a [`Condvar::wait_timeout`] returned because its deadline elapsed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WaitTimeoutResult(bool);

impl WaitTimeoutResult {
    /// Whether the wait ended on its timeout rather than on a notification.
    ///
    /// A `false` is **not** proof the predicate holds: a wait may return
    /// spuriously, so the caller re-tests its own condition either way.
    #[must_use]
    pub const fn timed_out(self) -> bool {
        self.0
    }
}

/// A condition variable: a rendezvous where threads wait for a predicate that
/// another thread makes true under the same [`Mutex`].
///
/// It holds a monotonic notification counter rather than a waiter list. Reading
/// the counter *before* releasing the mutex is what closes the lost-wake-up
/// race: a notification landing in the window between the release and the park
/// bumps the counter, and the kernel's own compare then declines to park.
///
/// A wait may return without a notification (the futex contract permits a
/// spurious wake), so every caller re-tests its predicate in a loop — the same
/// discipline every POSIX and Rust condition variable requires.
pub struct Condvar {
    /// Bumped by every notification. The futex word, so a naturally aligned
    /// `u32`; wrapping is harmless because waiters compare for *inequality*.
    notifications: AtomicU32,
}

impl Condvar {
    /// A new condition variable with no notifications yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            notifications: AtomicU32::new(0),
        }
    }

    /// Release `guard`, park until notified, then re-acquire and return it.
    pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.park(guard, NO_TIMEOUT_NS).0
    }

    /// As [`Self::wait`], but give up after `timeout`.
    ///
    /// The returned [`WaitTimeoutResult`] says whether the deadline elapsed;
    /// the caller still re-tests its predicate, because a wait can also return
    /// spuriously.
    pub fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration64,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        self.park(guard, timeout_nanos(timeout))
    }

    /// Wake one waiting thread.
    ///
    /// Waiters are released oldest-first by the kernel, so repeated
    /// notification cannot leave an older waiter behind newer arrivals.
    pub fn notify_one(&self) {
        self.bump();
        wake_on(&self.notifications, 1);
    }

    /// Wake every waiting thread.
    pub fn notify_all(&self) {
        self.bump();
        wake_on(&self.notifications, u32::MAX);
    }

    /// Publish a notification. `Release` pairs with the `Acquire` load a waiter
    /// performs before it releases the mutex, so the state the notifier wrote
    /// under the lock is visible to the woken waiter.
    fn bump(&self) {
        self.notifications.fetch_add(1, Ordering::Release);
    }

    /// The one wait implementation both public forms share.
    fn park<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout_ns: u64,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        // Sample the counter while the mutex is still held: any notification
        // from here on changes it, so the park below cannot miss one.
        let observed = self.notifications.load(Ordering::Acquire);
        let mutex = guard.mutex();
        drop(guard);
        let outcome = wait_on(&self.notifications, observed, timeout_ns);
        // Only `TimedOut` is a genuine deadline expiry. `WouldBlock` means a
        // notification already landed, and any other refusal is reported to the
        // caller as a plain (spurious) wake — it re-tests its predicate anyway,
        // so claiming a timeout that did not happen would be the only way to
        // mislead it.
        let timed_out = outcome == Some(Errno::TimedOut);
        (mutex.lock(), WaitTimeoutResult(timed_out))
    }
}

impl Default for Condvar {
    fn default() -> Self {
        Self::new()
    }
}

/// Bytes taken per drain. The bell leaves at most one on the pipe; the rest is
/// room to catch up on any a refused read left, which the level-triggered
/// member re-reports on the next wait rather than losing.
const NUDGE_DRAIN: usize = 8;

/// The one way a worker thread wakes the interactive loop it works for: a byte
/// on a pipe whose read end is a member of the loop's own wait-set.
///
/// One per program rather than one per desk. The loop's wake arm offers every
/// consumer the chance to adopt whatever arrived, and a consumer with nothing
/// waiting costs a branch — so a second pipe, token and drain would buy
/// nothing. The loop therefore learns that work landed through the very wait it
/// already parks in: no new ABI, no second wake mechanism, and no polling.
///
/// Nudges between two drains coalesce into one byte, so however many answers
/// land while the loop is busy the pipe never fills and a worker never blocks
/// on it. A wake therefore means "look", never "one answer": the loop takes
/// everything waiting after each drain.
///
/// A pipe the kernel refuses leaves the wake unarmed
/// ([`is_armed`](Self::is_armed) answers `false`), which is the embedder's cue
/// to do the work on its own thread instead: slower under load, never wrong.
pub struct WorkerWake {
    /// Write end, held by the workers. `None` when the pipe was refused.
    write: Option<u32>,
    /// Read end, added to the loop's wait-set and drained by it.
    read: Option<u32>,
    bell: tairix_sync::Doorbell,
}

impl WorkerWake {
    /// Create the wake pipe, unarmed if the kernel refuses it.
    #[must_use]
    pub fn create() -> Self {
        let (read, write) =
            crate::pipe_create().map_or((None, None), |(read, write)| (Some(read), Some(write)));
        Self {
            write,
            read,
            bell: tairix_sync::Doorbell::new(),
        }
    }

    /// Nudge the loop, from a worker, after publishing what it should look at.
    ///
    /// Writes only when no earlier nudge is still undrained. A write the
    /// kernel refuses is not retried but withdrawn, so the next nudge writes
    /// afresh and what this one published is seen when that one lands.
    pub fn nudge(&self) {
        if let Some(fd) = self.write {
            if self.bell.ring() && crate::fs_write(fd, 0, &[1u8]) != Ok(1) {
                self.bell.withdraw();
            }
        }
    }

    /// The read end to add to the loop's wait-set.
    #[must_use]
    pub const fn read_end(&self) -> Option<u32> {
        self.read
    }

    /// Whether the pipe exists, and so whether workers are worth starting.
    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.read.is_some()
    }

    /// Consume the nudge after the loop's wait reported it — the read blocks
    /// on an empty pipe — and let the next nudge write afresh. What every
    /// nudge so far published is visible once it returns.
    pub fn drain(&self) {
        if let Some(fd) = self.read {
            let mut nudge = [0u8; NUDGE_DRAIN];
            let _ = self.bell.answer(|| crate::fs_read(fd, 0, &mut nudge));
        }
    }
}

/// The pipe goes with the wake, so a program that makes workers as it runs
/// holds no descriptor for one it has let go; the kernel takes a closed read
/// end out of every wait-set watching it.
impl Drop for WorkerWake {
    fn drop(&mut self) {
        for fd in [self.read.take(), self.write.take()].into_iter().flatten() {
            let _ = crate::fs_close(fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock-word protocol is what a reviewer must be able to check by
    /// inspection: the uncontended acquire/release pair never leaves the word
    /// marked contended, so it never pays for a wake syscall.
    #[test]
    fn an_uncontended_lock_cycle_leaves_the_word_free() {
        let mutex = Mutex::new(7u32);
        {
            let guard = mutex.lock();
            assert_eq!(*guard, 7);
            assert_eq!(mutex.state.load(Ordering::Relaxed), LOCKED);
        }
        assert_eq!(mutex.state.load(Ordering::Relaxed), UNLOCKED);
    }

    #[test]
    fn try_lock_takes_a_free_lock_and_declines_a_held_one() {
        let mutex = Mutex::new(0u8);
        let held = mutex.try_lock().expect("a fresh lock is free");
        assert!(
            mutex.try_lock().is_none(),
            "a held lock is declined, never waited on"
        );
        drop(held);
        assert!(mutex.try_lock().is_some());
    }

    #[test]
    fn a_guard_mutates_the_interior_in_place() {
        let mutex = Mutex::new(1u32);
        *mutex.lock() += 41;
        assert_eq!(mutex.into_inner(), 42);
    }

    #[test]
    fn get_mut_reaches_the_interior_without_locking() {
        let mut mutex = Mutex::new(5u32);
        *mutex.get_mut() = 6;
        assert_eq!(mutex.state.load(Ordering::Relaxed), UNLOCKED);
        assert_eq!(mutex.into_inner(), 6);
    }

    /// Every notification changes the word a waiter compares against, which is
    /// what makes a notification landing between the mutex release and the park
    /// impossible to lose.
    #[test]
    fn every_notification_changes_the_word_waiters_compare() {
        let cv = Condvar::new();
        let start = cv.notifications.load(Ordering::Relaxed);
        cv.bump();
        assert_ne!(cv.notifications.load(Ordering::Relaxed), start);
        let after_one = cv.notifications.load(Ordering::Relaxed);
        cv.bump();
        assert_ne!(cv.notifications.load(Ordering::Relaxed), after_one);
    }

    #[test]
    fn a_timeout_is_clamped_so_it_can_never_read_as_no_timeout() {
        assert_eq!(timeout_nanos(Duration64::from_nanos(0)), 0);
        assert_eq!(timeout_nanos(Duration64::from_nanos(1_500)), 1_500);
        // A span whose nanosecond count saturates must still name a *finite*
        // timeout, never the "no timeout" sentinel.
        let huge = timeout_nanos(Duration64::from_secs(i64::MAX));
        assert_eq!(huge, MAX_TIMEOUT_NS);
        assert_ne!(huge, NO_TIMEOUT_NS);
        // A negative span is already elapsed.
        assert_eq!(timeout_nanos(Duration64::from_secs(-1)), 0);
    }

    #[test]
    fn a_futex_result_decodes_success_and_every_refusal() {
        assert_eq!(futex_error(0), None);
        assert_eq!(
            futex_error(Errno::TimedOut.to_syscall()),
            Some(Errno::TimedOut)
        );
        assert_eq!(
            futex_error(Errno::WouldBlock.to_syscall()),
            Some(Errno::WouldBlock)
        );
        // A discriminant this build does not know is still reported as a
        // refusal, never silently read as success.
        assert!(futex_error(-9_999).is_some());
    }

    #[test]
    fn only_a_real_deadline_expiry_reads_as_timed_out() {
        assert!(WaitTimeoutResult(true).timed_out());
        assert!(!WaitTimeoutResult(false).timed_out());
    }

    /// A waiting thread stays parked until it is notified, where a host that
    /// refused every futex call returned it at once.
    #[test]
    fn a_wait_parks_until_it_is_notified() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        const WAITING: u32 = 1;
        const NOTIFIED: u32 = 2;
        let pair = Arc::new((Mutex::new(0), Condvar::new()));
        let (said, heard) = mpsc::channel();
        let waiter = {
            let pair = Arc::clone(&pair);
            std::thread::spawn(move || {
                let (stage, notice) = &*pair;
                let mut held = stage.lock();
                *held = WAITING;
                let _ = said.send(*held);
                let held = notice.wait(held);
                let _ = said.send(*held);
            })
        };
        assert_eq!(heard.recv_timeout(Duration::from_secs(60)), Ok(WAITING));
        assert_eq!(
            heard.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "still parked"
        );
        let (stage, notice) = &*pair;
        *stage.lock() = NOTIFIED;
        notice.notify_one();
        assert_eq!(heard.recv_timeout(Duration::from_secs(60)), Ok(NOTIFIED));
        waiter.join().expect("the waiter ends");
    }

    /// However many answers land while the loop is busy, the pipe gets one
    /// byte until the loop drains, and the next nudge writes again: a pipe that
    /// filled would block the worker, or the loop nudging itself.
    #[test]
    fn nudges_between_drains_write_one_byte() {
        const READ: u32 = 4;
        const WRITE: u32 = 5;
        let wake = WorkerWake {
            write: Some(WRITE),
            read: Some(READ),
            bell: tairix_sync::Doorbell::new(),
        };
        tairix_abi_trap::seam::arm(1);
        for _ in 0..3 {
            wake.nudge();
        }
        wake.drain();
        for _ in 0..2 {
            wake.nudge();
        }
        let traps: alloc::vec::Vec<_> = tairix_abi_trap::seam::calls()
            .iter()
            .map(|(number, args)| (*number, args[0]))
            .collect();
        assert_eq!(
            traps,
            [
                (crate::NUM_FS_WRITE, u64::from(WRITE)),
                (crate::NUM_FS_READ, u64::from(READ)),
                (crate::NUM_FS_WRITE, u64::from(WRITE)),
            ]
        );
    }

    /// A nudge whose write the kernel refuses leaves the next nudge to write,
    /// rather than the bell rung with no byte on its way and every later nudge
    /// lost.
    #[test]
    fn a_refused_nudge_leaves_the_next_to_write() {
        const READ: u32 = 4;
        const WRITE: u32 = 5;
        let wake = WorkerWake {
            write: Some(WRITE),
            read: Some(READ),
            bell: tairix_sync::Doorbell::new(),
        };
        let refused = tairix_abi_trap::seam::refusal(tairix_abi::Errno::OutOfMemory);
        tairix_abi_trap::seam::arm_script(&[refused], 1);
        wake.nudge();
        wake.nudge();
        wake.nudge();
        let writes = tairix_abi_trap::seam::calls()
            .iter()
            .filter(|(number, _)| *number == crate::NUM_FS_WRITE)
            .count();
        assert_eq!(writes, 2, "the refused write and the one after it");
    }
}
