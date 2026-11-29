//! The scheduling vertical's (`tests/integration/sched_vertical`) one program
//! image, in five roles:
//!
//! * `yielder` yields a fixed number of times and ends;
//! * `pair` runs two threads that each spin, issuing no syscall, until the
//!   other has advanced: on one CPU only an involuntary preemption lets the
//!   other run, so the pair ends only if the scheduler preempts;
//! * `solo` spins alone, issuing no syscall;
//! * `struck` makes one `clock_get`, then spins as `solo` does;
//! * `parent` runs two yielders side by side, then the pair.
//!
//! Each failure exits with a distinct status, which the vertical reports. On
//! the host it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod program {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU32, Ordering};

    use tairix_rt::thread::Thread;
    use tairix_test_program_support::run_child;
    use tairix_test_sched_wire::{Role, HANDOFFS, SOLO_SPINS, YIELDERS, YIELDS};

    /// No role word, or one the image does not run.
    const FAIL_ROLE: i32 = 9;
    /// `spawn` refused a yielder.
    const FAIL_SPAWN: i32 = 10;
    /// `wait` refused a yielder.
    const FAIL_WAIT: i32 = 11;
    /// A yielder ended with another status.
    const FAIL_YIELDER: i32 = 12;
    /// The pair's second thread could not start.
    const FAIL_THREAD: i32 = 13;
    /// The pair's second thread could not be joined.
    const FAIL_JOIN: i32 = 14;
    /// The parent's run of the pair, from this code on.
    const FAIL_PAIR: i32 = 20;

    fn main() -> i32 {
        match tairix_rt::arg(1).and_then(Role::of_word) {
            Some(Role::Parent) => parent(),
            Some(Role::Yielder) => {
                for _ in 0..YIELDS {
                    tairix_rt::yield_now();
                }
                0
            }
            Some(Role::Pair) => pair(),
            Some(Role::Solo) => {
                spin(SOLO_SPINS);
                0
            }
            Some(Role::Struck) => {
                let _ = tairix_rt::clock_get();
                spin(SOLO_SPINS);
                0
            }
            None => FAIL_ROLE,
        }
    }

    fn parent() -> i32 {
        let mut pids = [0; YIELDERS];
        for pid in &mut pids {
            *pid = tairix_rt::spawn(Role::Yielder.path().as_bytes());
            if *pid <= 0 {
                return FAIL_SPAWN;
            }
        }
        for pid in pids {
            let mut status = 0;
            if tairix_rt::wait_exit(pid, &mut status) < 0 {
                return FAIL_WAIT;
            }
            if status != 0 {
                return FAIL_YIELDER;
            }
        }
        match run_child(Role::Pair.path(), 0) {
            Ok(()) => 0,
            Err(failure) => failure.code(FAIL_PAIR),
        }
    }

    fn pair() -> i32 {
        let rounds = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let theirs = Arc::clone(&rounds);
        let Ok(other) = Thread::spawn(move || hand_off(&theirs, 1)) else {
            return FAIL_THREAD;
        };
        hand_off(&rounds, 0);
        match other.join() {
            Ok(()) => 0,
            Err(_) => FAIL_JOIN,
        }
    }

    /// Advance this thread's round, then wait out the other's. The wait spins
    /// rather than blocks because a preemption ending it is what the pair
    /// proves.
    fn hand_off(rounds: &[AtomicU32; 2], me: usize) {
        for round in 1..=HANDOFFS {
            rounds[me].store(round, Ordering::Release);
            while rounds[1 - me].load(Ordering::Acquire) < round {
                core::hint::spin_loop();
            }
        }
    }

    fn spin(iterations: u64) {
        let mut remaining = iterations;
        while remaining > 0 {
            remaining = core::hint::black_box(remaining - 1);
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
