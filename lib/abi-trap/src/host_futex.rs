//! The host's futex: the threads parked on words, keyed by address.
//!
//! A host test process is one TAIRiX process, so the table is that process's
//! futex key space, held for its whole life as the kernel holds a process's.
//! Each waiter is a node on its own thread's stack, linked into its bucket's
//! queue while it waits, with a condition variable of its own so a wake rouses
//! only the waiters it takes. It holds any number, and on a host whose locks
//! allocate nothing, as Linux's do, takes nothing from the heap: a test
//! metering its own allocations sees none of it, and no wait fails for want of
//! memory.

use core::ptr;
use core::sync::atomic::AtomicU32;
#[cfg(not(loom))]
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(loom)]
use loom::sync::{Condvar, Mutex, MutexGuard};
use std::sync::PoisonError;
#[cfg(not(loom))]
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::Errno;

/// The bits of a word's mixed address that choose its bucket.
const BUCKET_BITS: u32 = 6;

tairix_sync::global! {
    static TABLE: Table = Table::new();
}

struct Table {
    buckets: [Bucket; 1 << BUCKET_BITS],
}

struct Bucket {
    queue: Mutex<Queue>,
    /// Signalled as a thread parks, for a test waiting to see it.
    #[cfg(test)]
    arrived: Condvar,
}

impl Bucket {
    tairix_sync::const_fn! {
        fn new() -> Self {
            Self {
                queue: Mutex::new(Queue::new()),
                #[cfg(test)]
                arrived: Condvar::new(),
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One thread parked on a word: on its own stack, and linked into its
/// bucket's queue, for as long as it waits. Its links and `woken` change only
/// under the bucket's lock.
struct Waiter {
    key: usize,
    woken: AtomicBool,
    prev: AtomicPtr<Waiter>,
    next: AtomicPtr<Waiter>,
    roused: Condvar,
}

impl Waiter {
    tairix_sync::const_fn! {
        fn new(key: usize) -> Self {
            Self {
                key,
                woken: AtomicBool::new(false),
                prev: AtomicPtr::new(ptr::null_mut()),
                next: AtomicPtr::new(ptr::null_mut()),
                roused: Condvar::new(),
            }
        }
    }
}

/// Ends the process should a waiting frame unwind while its node is linked,
/// which would leave the queue pointing into a dead frame. Forgotten on every
/// return.
struct LinkedFrame;

impl Drop for LinkedFrame {
    fn drop(&mut self) {
        std::process::abort();
    }
}

/// A bucket's parked threads, oldest first.
struct Queue {
    head: AtomicPtr<Waiter>,
    tail: AtomicPtr<Waiter>,
}

impl Queue {
    tairix_sync::const_fn! {
        fn new() -> Self {
            Self {
                head: AtomicPtr::new(ptr::null_mut()),
                tail: AtomicPtr::new(ptr::null_mut()),
            }
        }
    }

    /// Link `waiter` behind every thread parked before it.
    ///
    /// # Safety
    ///
    /// Under the bucket's lock; `waiter` stays where it is until it is
    /// unlinked, under that lock, before it goes.
    unsafe fn push(&self, waiter: &Waiter) {
        let at = ptr::from_ref(waiter).cast_mut();
        let tail = self.tail.load(Ordering::Relaxed);
        waiter.prev.store(tail, Ordering::Relaxed);
        waiter.next.store(ptr::null_mut(), Ordering::Relaxed);
        // SAFETY: a linked waiter stays where it is while linked, and the
        // caller holds the bucket's lock.
        match unsafe { tail.as_ref() } {
            Some(tail) => tail.next.store(at, Ordering::Relaxed),
            None => self.head.store(at, Ordering::Relaxed),
        }
        self.tail.store(at, Ordering::Relaxed);
    }

    /// Unlink `waiter`, which is linked.
    ///
    /// # Safety
    ///
    /// Under the bucket's lock, `waiter` linked into this queue.
    unsafe fn unlink(&self, waiter: &Waiter) {
        let (prev, next) = (
            waiter.prev.load(Ordering::Relaxed),
            waiter.next.load(Ordering::Relaxed),
        );
        // SAFETY: its neighbours are linked, so stay where they are, and the
        // caller holds the bucket's lock.
        match unsafe { prev.as_ref() } {
            Some(prev) => prev.next.store(next, Ordering::Relaxed),
            None => self.head.store(next, Ordering::Relaxed),
        }
        // SAFETY: as above.
        match unsafe { next.as_ref() } {
            Some(next) => next.prev.store(prev, Ordering::Relaxed),
            None => self.tail.store(prev, Ordering::Relaxed),
        }
    }

    /// Wake up to `count` of the threads parked on `key`, oldest first,
    /// answering how many.
    fn wake(&self, key: usize, count: u32) -> u32 {
        let mut woken = 0;
        let mut at = self.head.load(Ordering::Relaxed);
        while woken < count {
            // SAFETY: a linked waiter stays where it is while linked, and the
            // caller holds the bucket's lock (`self` is reached through it).
            let Some(waiter) = (unsafe { at.as_ref() }) else {
                break;
            };
            at = waiter.next.load(Ordering::Relaxed);
            if waiter.key == key {
                // SAFETY: `waiter` is linked here, under the bucket's lock.
                unsafe { self.unlink(waiter) };
                waiter.woken.store(true, Ordering::Relaxed);
                // It returns only once it has the lock again, after this one is
                // let go, so nothing here outlives its frame.
                waiter.roused.notify_one();
                woken += 1;
            }
        }
        woken
    }

    #[cfg(test)]
    fn parked(&self, key: usize) -> usize {
        let mut parked = 0;
        let mut at = self.head.load(Ordering::Relaxed);
        // SAFETY: as in `wake`.
        while let Some(waiter) = unsafe { at.as_ref() } {
            parked += usize::from(waiter.key == key);
            at = waiter.next.load(Ordering::Relaxed);
        }
        parked
    }
}

/// [`crate::futex::wait`] on the host.
pub(crate) fn wait(word: &AtomicU32, expected: u32, timeout_ns: u64) -> u64 {
    TABLE.wait(word, expected, timeout_ns)
}

/// [`crate::futex::wake`] on the host.
pub(crate) fn wake(word: &AtomicU32, count: u32) -> u64 {
    TABLE.wake(word, count)
}

impl Table {
    tairix_sync::const_fn! {
        fn new() -> Self {
            Self {
                #[cfg(not(loom))]
                buckets: [const { Bucket::new() }; 1 << BUCKET_BITS],
                #[cfg(loom)]
                buckets: core::array::from_fn(|_| Bucket::new()),
            }
        }
    }

    /// The bucket of the word at `key`: a Fibonacci hash's top bits, so
    /// words at one offset in like-aligned objects spread over every bucket.
    fn bucket(&self, key: usize) -> &Bucket {
        const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
        let mixed = u64::try_from(key).unwrap_or_default().wrapping_mul(GOLDEN);
        let index = usize::try_from(mixed >> (u64::BITS - BUCKET_BITS)).unwrap_or_default();
        &self.buckets[index]
    }

    fn wait(&self, word: &AtomicU32, expected: u32, timeout_ns: u64) -> u64 {
        let key = word.as_ptr().addr();
        let bucket = self.bucket(key);
        let mut queue = bucket.lock();
        // Read under the bucket's lock: a waker changes the word before it takes
        // the lock, so its wake cannot fall between this read and the park.
        if word.load(Ordering::SeqCst) != expected {
            return crate::refusal(Errno::WouldBlock);
        }
        if timeout_ns == 0 {
            return crate::refusal(Errno::TimedOut);
        }
        let deadline = (timeout_ns != NO_TIMEOUT_NS)
            .then(|| Instant::now().checked_add(Duration::from_nanos(timeout_ns)))
            .flatten();
        let me = Waiter::new(key);
        // SAFETY: under the bucket's lock; `me` stays on this frame until a
        // wake unlinks it or, timing out, it unlinks itself, under the lock,
        // and `linked` ends the process should the frame unwind between.
        unsafe { queue.push(&me) };
        let linked = LinkedFrame;
        #[cfg(test)]
        bucket.arrived.notify_all();
        loop {
            if me.woken.load(Ordering::Relaxed) {
                core::mem::forget(linked);
                return 0;
            }
            queue = match deadline {
                None => me
                    .roused
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        // SAFETY: not woken, so still linked; the lock is held.
                        unsafe { queue.unlink(&me) };
                        core::mem::forget(linked);
                        return crate::refusal(Errno::TimedOut);
                    }
                    me.roused
                        .wait_timeout(queue, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
    }

    fn wake(&self, word: &AtomicU32, count: u32) -> u64 {
        let key = word.as_ptr().addr();
        u64::from(self.bucket(key).lock().wake(key, count))
    }
}

/// Whether `count` threads are parked on `word` in the process's table
/// within a minute.
#[cfg(all(test, feature = "host-seam"))]
pub(crate) fn parked(word: &AtomicU32, count: usize) -> bool {
    TABLE.parked(word, count)
}

#[cfg(test)]
impl Table {
    /// Whether `count` threads are parked on `word` within a minute.
    fn parked(&self, word: &AtomicU32, count: usize) -> bool {
        let key = word.as_ptr().addr();
        let bucket = self.bucket(key);
        let (queue, waited) = bucket
            .arrived
            .wait_timeout_while(bucket.lock(), Duration::from_secs(60), |queue| {
                queue.parked(key) < count
            })
            .unwrap_or_else(PoisonError::into_inner);
        drop(queue);
        !waited.timed_out()
    }
}

#[cfg(test)]
mod tests {
    use std::boxed::Box;
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::vec::Vec;

    use super::*;

    /// Longer than any test should take, short enough that a failure ends.
    const LONG: Duration = Duration::from_secs(60);

    /// A table of a test's own, so no other test's waiters share its buckets.
    fn table() -> Arc<Table> {
        Arc::from(Box::new(Table::new()))
    }

    /// A thread waiting in `table` on `word` with no timeout, which says
    /// `name` and its answer once its wait has ended.
    fn waiter(
        table: &Arc<Table>,
        word: &Arc<AtomicU32>,
        name: u16,
        said: &mpsc::Sender<(u16, u64)>,
    ) -> thread::JoinHandle<()> {
        let (table, word, said) = (Arc::clone(table), Arc::clone(word), said.clone());
        thread::spawn(move || {
            let _ = said.send((name, table.wait(&word, 0, NO_TIMEOUT_NS)));
        })
    }

    #[test]
    fn a_word_that_changed_refuses_the_wait_at_once() {
        let word = AtomicU32::new(1);
        assert_eq!(
            table().wait(&word, 0, NO_TIMEOUT_NS),
            crate::refusal(Errno::WouldBlock)
        );
    }

    #[test]
    fn a_zero_timeout_times_out_at_once() {
        let word = AtomicU32::new(0);
        assert_eq!(table().wait(&word, 0, 0), crate::refusal(Errno::TimedOut));
    }

    #[test]
    fn a_timed_wait_times_out_once_its_time_has_passed() {
        let (table, word) = (table(), AtomicU32::new(0));
        let started = Instant::now();
        assert_eq!(
            table.wait(&word, 0, 10_000_000),
            crate::refusal(Errno::TimedOut)
        );
        assert!(started.elapsed() >= Duration::from_millis(10));
        let key = word.as_ptr().addr();
        assert_eq!(table.bucket(key).lock().parked(key), 0, "it left the queue");
        assert_eq!(table.wake(&word, u32::MAX), 0);
    }

    #[test]
    fn a_waiter_parks_until_it_is_woken() {
        let (table, word) = (table(), Arc::new(AtomicU32::new(0)));
        let (said, heard) = mpsc::channel();
        let waiting = waiter(&table, &word, 1, &said);
        assert!(table.parked(&word, 1));
        assert!(!waiting.is_finished(), "parked, not returned");
        assert_eq!(table.wake(&word, 1), 1);
        assert_eq!(heard.recv_timeout(LONG), Ok((1, 0)));
        waiting.join().expect("the waiter ends");
    }

    #[test]
    fn a_wake_goes_to_the_oldest_waiters_first() {
        let (table, word) = (table(), Arc::new(AtomicU32::new(0)));
        let (said, heard) = mpsc::channel();
        let mut waiting = Vec::new();
        for name in 1..=3 {
            waiting.push(waiter(&table, &word, name, &said));
            assert!(table.parked(&word, usize::from(name)));
        }
        assert_eq!(table.wake(&word, 2), 2);
        let mut first = [heard.recv_timeout(LONG), heard.recv_timeout(LONG)]
            .map(|woken| woken.expect("two are woken"));
        first.sort_unstable();
        assert_eq!(first, [(1, 0), (2, 0)]);
        assert!(table.parked(&word, 1), "the newest still parked");
        assert_eq!(table.wake(&word, u32::MAX), 1);
        assert_eq!(heard.recv_timeout(LONG), Ok((3, 0)));
        for waiter in waiting {
            waiter.join().expect("each waiter ends");
        }
    }

    #[test]
    fn a_wake_with_no_one_parked_wakes_no_one() {
        assert_eq!(table().wake(&AtomicU32::new(0), u32::MAX), 0);
    }

    #[test]
    fn words_sharing_a_bucket_keep_their_waiters_apart() {
        let table = table();
        // One word more than there are buckets: two of them share one.
        let words: Arc<Vec<AtomicU32>> =
            Arc::new((0..=1 << BUCKET_BITS).map(|_| AtomicU32::new(0)).collect());
        let (one, other) = (0..words.len())
            .flat_map(|a| (a + 1..words.len()).map(move |b| (a, b)))
            .find(|&(a, b)| {
                core::ptr::eq(
                    table.bucket(words[a].as_ptr().addr()),
                    table.bucket(words[b].as_ptr().addr()),
                )
            })
            .expect("two words share a bucket");
        let (said, heard) = mpsc::channel();
        let (parking, parked_words) = (Arc::clone(&table), Arc::clone(&words));
        let waiting = thread::spawn(move || {
            let _ = said.send(parking.wait(&parked_words[one], 0, NO_TIMEOUT_NS));
        });
        assert!(table.parked(&words[one], 1));
        assert_eq!(table.wake(&words[other], u32::MAX), 0);
        assert!(table.parked(&words[one], 1), "still parked");
        assert_eq!(table.wake(&words[one], 1), 1);
        assert_eq!(heard.recv_timeout(LONG), Ok(0));
        waiting.join().expect("the waiter ends");
    }

    /// Far more waiters than a bucket of fixed places ever held all park on
    /// one word, and all are woken: no wait returns early for want of room.
    #[test]
    fn any_number_of_waiters_park_on_one_word() {
        const WAITERS: u16 = 200;
        let (table, word) = (table(), Arc::new(AtomicU32::new(0)));
        let (said, heard) = mpsc::channel();
        let waiting: Vec<_> = (0..WAITERS)
            .map(|name| waiter(&table, &word, name, &said))
            .collect();
        assert!(table.parked(&word, usize::from(WAITERS)));
        assert!(heard.try_recv().is_err(), "none returned before its wake");
        assert_eq!(table.wake(&word, u32::MAX), u64::from(WAITERS));
        for waiter in waiting {
            waiter.join().expect("each waiter ends");
        }
        assert_eq!(
            heard.try_iter().filter(|&(_, woken)| woken == 0).count(),
            usize::from(WAITERS)
        );
    }

    /// A waiter leaving the middle of its queue leaves the rest linked and
    /// in order.
    #[test]
    fn a_waiter_leaving_the_middle_of_its_queue_leaves_the_rest_in_order() {
        let queue = Queue::new();
        let (first, middle, last) = (Waiter::new(7), Waiter::new(7), Waiter::new(7));
        // SAFETY: the three stay on this frame, after the queue, so outlive
        // every use of it.
        unsafe {
            queue.push(&first);
            queue.push(&middle);
            queue.push(&last);
            queue.unlink(&middle);
        }
        assert_eq!(queue.parked(7), 2);
        assert_eq!(queue.wake(7, 1), 1);
        let woken = |waiter: &Waiter| waiter.woken.load(Ordering::Relaxed);
        assert!(woken(&first) && !woken(&last), "the oldest first");
        assert_eq!(queue.wake(7, 1), 1);
        assert!(woken(&last) && !woken(&middle));
        assert_eq!(queue.parked(7), 0);
        assert!(queue.head.load(Ordering::Relaxed).is_null());
        assert!(queue.tail.load(Ordering::Relaxed).is_null());
    }
}
