//! Loom models of the host futex's wait table.
//!
//! The table is built over loom's own locks, condition variables and atomics
//! under `--cfg loom`, so the models drive the real `wait` and `wake`: a wake
//! that missed its waiter would leave the model deadlocked. Driven by
//! `cargo xtask loom`; directly, that is:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p tairix-abi-trap --test loom --release
//! ```

#![cfg(loom)]

use core::sync::atomic::{AtomicU32, Ordering};

use loom::sync::Arc;
use loom::thread;
use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi_trap::futex;

/// Wait while `word` holds `expected`, as a lock's slow path does.
fn wait_while(word: &AtomicU32, expected: u32) {
    while word.load(Ordering::SeqCst) == expected {
        let _ = futex::wait(word, expected, NO_TIMEOUT_NS);
    }
}

/// A word changed and then woken reaches a waiter whichever comes first: its
/// check, its park, or neither.
#[test]
fn a_wake_after_the_word_changes_is_never_lost() {
    loom::model(|| {
        let word = Arc::new(AtomicU32::new(0));
        let changing = Arc::clone(&word);
        let waker = thread::spawn(move || {
            changing.store(1, Ordering::SeqCst);
            assert!(
                futex::wake(&changing, 1) <= 1,
                "a wake of one wakes one at most"
            );
        });
        wait_while(&word, 0);
        waker.join().expect("the waker ends");
    });
}

/// Waiters parked on one word are each reached by a wake of one, and no wake
/// rouses two. The word is no loom object, so a change to it lands only where
/// its thread's own loom operations happen to put it; a word that never
/// changes parks every waiter whatever order they arrive in.
#[test]
fn wakes_of_one_reach_each_parked_waiter_once() {
    const WAITERS: u64 = 2;
    loom::model(|| {
        let word = Arc::new(AtomicU32::new(0));
        let waiters: [_; WAITERS as usize] = core::array::from_fn(|_| {
            let word = Arc::clone(&word);
            thread::spawn(move || futex::wait(&word, 0, NO_TIMEOUT_NS))
        });
        let mut woken = 0;
        while woken < WAITERS {
            let now = futex::wake(&word, 1);
            assert!(now <= 1, "a wake of one wakes one at most");
            woken += now;
            thread::yield_now();
        }
        for waiter in waiters {
            assert_eq!(
                waiter.join().expect("each waiter ends"),
                0,
                "woken, not refused"
            );
        }
    });
}
