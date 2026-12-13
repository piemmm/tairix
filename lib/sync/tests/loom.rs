//! Loom model-checking harness.
//!
//! Driven by `cargo xtask loom`, which is the only thing that builds this
//! file: `loom` replaces the primitives' atomics wholesale, so it needs a
//! whole-crate rebuild under its own `--cfg` and cannot ride the ordinary
//! test pass. Directly, that is:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p tairix-sync --test loom --release
//! ```
//!
//! Without the `loom` cfg the file compiles to an empty test binary, so the
//! default `cargo test` workflow stays fast.
//!
//! Each test below exercises a small N-way interleaving (two or three
//! threads, a handful of operations each) — enough to catch missed
//! `Acquire`/`Release` pairings without blowing up the state space.

#![cfg(loom)]

use loom::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use loom::sync::Arc;
use loom::thread;

use tairix_sync::{claims, Doorbell, McsLock, McsNode, OnceCell, RwLock, SeqLock, SpinLock};

#[test]
fn loom_spinlock_mutual_exclusion() {
    loom::model(|| {
        let lock = Arc::new(SpinLock::new(0u32));
        let l1 = lock.clone();
        let t1 = thread::spawn(move || {
            *l1.lock() += 1;
        });
        *lock.lock() += 1;
        t1.join().unwrap();
        // Read back through the lock rather than `into_inner`: the `Arc` the
        // spawned thread shared is still alive, so the value cannot be moved
        // out of it.
        assert_eq!(*lock.lock(), 2);
    });
}

#[test]
fn loom_rwlock_writer_preference() {
    loom::model(|| {
        let lock = Arc::new(RwLock::new(0u32));
        let l1 = lock.clone();
        let t1 = thread::spawn(move || {
            *l1.write() = 1;
        });
        // Concurrent reader: must observe either 0 (before write) or 1.
        let observed = *lock.read();
        assert!(observed == 0 || observed == 1);
        t1.join().unwrap();
        assert_eq!(*lock.read(), 1);
    });
}

#[test]
fn loom_mcs_lock_fifo() {
    loom::model(|| {
        let lock = Arc::new(McsLock::new(0u32));
        let l1 = lock.clone();
        let t1 = thread::spawn(move || {
            let mut node = McsNode::new();
            *l1.lock(&mut node) += 1;
        });
        let mut node = McsNode::new();
        *lock.lock(&mut node) += 1;
        drop(node);
        t1.join().unwrap();
    });
}

#[test]
fn loom_seqlock_reader_writer() {
    loom::model(|| {
        let s = Arc::new(SeqLock::new(0u32));
        let s1 = s.clone();
        let writer = thread::spawn(move || {
            // SAFETY: this thread is the sole writer.
            unsafe {
                s1.write(7);
            }
        });
        let v = s.read();
        // Either the pre-write value or the post-write value, never
        // anything else.
        assert!(v == 0 || v == 7);
        writer.join().unwrap();
        assert_eq!(s.read(), 7);
    });
}

#[test]
fn loom_seqlock_never_returns_a_torn_payload() {
    loom::model(|| {
        let s = Arc::new(SeqLock::new((0u64, 0u64)));
        let s1 = s.clone();
        let writer = thread::spawn(move || {
            // SAFETY: this thread is the sole writer.
            unsafe {
                s1.write((1, 1));
            }
        });
        let (low, high) = s.read();
        assert_eq!(low, high, "a payload two writes contributed to");
        writer.join().unwrap();
    });
}

#[test]
fn loom_oncecell_single_init() {
    loom::model(|| {
        let cell: Arc<OnceCell<u32>> = Arc::new(OnceCell::new());
        let c1 = cell.clone();
        let t1 = thread::spawn(move || {
            let _ = c1.get_or_try_init::<_, ()>(|| Ok(11));
        });
        let _ = cell.get_or_try_init::<_, ()>(|| Ok(22));
        t1.join().unwrap();
        let v = cell.get().unwrap().unwrap();
        assert!(*v == 11 || *v == 22);
    });
}

#[test]
fn loom_racing_claims_never_share_a_bit() {
    loom::model(|| {
        let words = Arc::new([AtomicU64::new(0)]);
        let theirs = {
            let words = words.clone();
            thread::spawn(move || claims::claim_lowest(&*words, 2))
        };
        let mine = claims::claim_lowest(&*words, 2);
        let theirs = theirs.join().unwrap();
        assert!(
            mine.is_some() && theirs.is_some(),
            "two bits for two claims"
        );
        assert_ne!(mine, theirs, "two claims took one bit");
    });
}

#[test]
fn loom_one_bit_has_exactly_one_winner() {
    loom::model(|| {
        let words = Arc::new([AtomicU64::new(0)]);
        let theirs = {
            let words = words.clone();
            thread::spawn(move || claims::claim_lowest(&*words, 1))
        };
        let mine = claims::claim_lowest(&*words, 1);
        let theirs = theirs.join().unwrap();
        assert_eq!(
            usize::from(mine.is_some()) + usize::from(theirs.is_some()),
            1,
            "one bit must have exactly one winner"
        );
    });
}

/// A doorbell, the work its rings announce, and the carrier its deliveries
/// cross: a pipe, whose read takes every byte written before it.
struct Bell {
    bell: Doorbell,
    work: AtomicUsize,
    carrier: AtomicUsize,
}

impl Bell {
    fn ring(&self) {
        self.work.fetch_add(1, Ordering::Relaxed);
        if self.bell.ring() {
            self.carrier.fetch_add(1, Ordering::Release);
        }
    }

    /// A ring whose delivery, if it owed one, the carrier refused.
    fn ring_refused(&self) {
        self.work.fetch_add(1, Ordering::Relaxed);
        if self.bell.ring() {
            self.bell.withdraw();
        }
    }
}

/// Once the rings stop, either a delivery is on its way to wake the answerer
/// or it has seen every ring's work, and the carrier never holds more than one.
/// The second ring from one thread is what catches an answer made before its
/// take: the bell is left rung with nothing on its way, and that ring is lost.
#[test]
fn loom_a_doorbell_strands_no_ring() {
    loom::model(|| {
        let shared = Arc::new(Bell {
            bell: Doorbell::new(),
            work: AtomicUsize::new(0),
            carrier: AtomicUsize::new(0),
        });
        let twice = {
            let shared = shared.clone();
            thread::spawn(move || {
                shared.ring();
                shared.ring();
            })
        };
        let once = {
            let shared = shared.clone();
            thread::spawn(move || shared.ring())
        };
        // One turn of the answerer, racing the rings: a wait that returned on
        // a delivery takes it, answers, and only then looks at the work.
        let mut seen = 0;
        if shared.carrier.load(Ordering::Relaxed) > 0 {
            shared
                .bell
                .answer(|| shared.carrier.swap(0, Ordering::Acquire));
            seen = shared.work.load(Ordering::Relaxed);
        }
        twice.join().unwrap();
        once.join().unwrap();
        let on_its_way = shared.carrier.load(Ordering::Relaxed);
        assert!(
            on_its_way > 0 || seen == 3,
            "a ring's work was stranded with no delivery on its way"
        );
        assert!(on_its_way <= 1, "the carrier held {on_its_way} deliveries");
    });
}

/// A delivery refused and withdrawn leaves the bell to the next ring: once the
/// rings stop, the work of every ring — the refused one's, and any folded into
/// it — is seen or has a delivery on its way, as long as one ring follows the
/// refusal. Left rung, the bell would ask no later ring to deliver.
#[test]
fn loom_a_refused_delivery_strands_no_later_ring() {
    loom::model(|| {
        let shared = Arc::new(Bell {
            bell: Doorbell::new(),
            work: AtomicUsize::new(0),
            carrier: AtomicUsize::new(0),
        });
        let refused_then_rung = {
            let shared = shared.clone();
            thread::spawn(move || {
                shared.ring_refused();
                shared.ring();
            })
        };
        let once = {
            let shared = shared.clone();
            thread::spawn(move || shared.ring())
        };
        let mut seen = 0;
        if shared.carrier.load(Ordering::Relaxed) > 0 {
            shared
                .bell
                .answer(|| shared.carrier.swap(0, Ordering::Acquire));
            seen = shared.work.load(Ordering::Relaxed);
        }
        refused_then_rung.join().unwrap();
        once.join().unwrap();
        let on_its_way = shared.carrier.load(Ordering::Relaxed);
        assert!(
            on_its_way > 0 || seen == 3,
            "a ring's work was stranded with no delivery on its way"
        );
    });
}

tairix_sync::global! {
    static FRESH: SpinLock<u32> = SpinLock::new(0);
}

// Loom's own visibility arms take a visibility as plain tokens, so each form
// `global!` accepts is built here, where the model checker expands it.
tairix_sync::global! {
    /// The `pub` form: its doc reaches the type loom's expansion declares.
    pub static PUBLIC: SpinLock<u32> = SpinLock::new(1);
}

tairix_sync::global! {
    pub(crate) static SCOPED: SpinLock<u32> = SpinLock::new(2);
}

/// A `global!` static is built afresh by each model execution, both threads
/// racing its first use, so no execution starts from what an earlier one left.
#[test]
fn loom_a_global_is_fresh_in_every_execution() {
    loom::model(|| {
        let peer = thread::spawn(|| *FRESH.lock() += 1);
        *FRESH.lock() += 1;
        peer.join().unwrap();
        assert_eq!(*FRESH.lock(), 2);
        assert_eq!(*PUBLIC.lock() + *SCOPED.lock(), 3);
    });
}
