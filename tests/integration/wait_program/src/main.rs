//! SPAWN stage `SP6b` fixture program: the wait vertical's
//! (`tests/integration/wait_vertical`) one program image, in two roles.
//!
//! * `child` parks a while, then ends with the wire's `CHILD_EXIT_CODE`;
//! * `parent` spawns the child, finds it still running, then blocks in `wait`
//!   for any child, which must reap the child it spawned with that status
//!   intact.
//!
//! Each failure exits with a distinct status, which the vertical reports. On
//! the host it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::{Reap, WAIT_PID_ANY};
    use tairix_test_wait_wire::{Role, CHILD_EXIT_CODE, CHILD_LIFETIME_NS};

    /// No role word, or one the image does not run.
    const FAIL_ROLE: i32 = 9;
    /// `spawn` refused the child.
    const FAIL_SPAWN: i32 = 10;
    /// `wait` refused.
    const FAIL_WAIT: i32 = 11;
    /// `wait` reaped another process than the child.
    const FAIL_PID: i32 = 12;
    /// The child's status did not round-trip.
    const FAIL_STATUS: i32 = 13;
    /// The child had already ended, or was not ours, before the parent waited.
    const FAIL_NOT_RUNNING: i32 = 14;

    fn main() -> i32 {
        match tairix_rt::arg(1).and_then(Role::of_word) {
            Some(Role::Parent) => reap_any(),
            Some(Role::Child) => {
                tairix_rt::park_ns(CHILD_LIFETIME_NS);
                CHILD_EXIT_CODE
            }
            None => FAIL_ROLE,
        }
    }

    /// Spawn the child and reap whichever child ends. The child is still
    /// running when the parent waits, so the reap parks.
    fn reap_any() -> i32 {
        let pid = tairix_rt::spawn(Role::Child.path().as_bytes());
        if pid <= 0 {
            return FAIL_SPAWN;
        }
        if tairix_rt::try_reap(pid) != Reap::Running {
            return FAIL_NOT_RUNNING;
        }
        let mut status = 0;
        let reaped = tairix_rt::wait_exit(WAIT_PID_ANY, &mut status);
        if reaped < 0 {
            return FAIL_WAIT;
        }
        if reaped != pid {
            return FAIL_PID;
        }
        if status != CHILD_EXIT_CODE {
            return FAIL_STATUS;
        }
        0
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
