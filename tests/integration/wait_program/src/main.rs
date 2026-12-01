//! SPAWN stage `SP6b` fixture program: the wait vertical's
//! (`tests/integration/wait_vertical`) one program image, in two roles.
//!
//! * `child` ends with the wire's `CHILD_EXIT_CODE` a little after the end
//!   of its standard input, a pipe its parent holds;
//! * `parent` spawns the child, takes its time, finds it still running,
//!   releases it and waits for any child, which must reap the child it
//!   spawned with that status intact.
//!
//! Each failure exits with a distinct status, which the vertical reports. On
//! the host it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::{FdWire, Reap, SpawnAttach, STDIN, STD_STREAM_COUNT, WAIT_PID_ANY};
    use tairix_rt::io::{Read, Stdin};
    use tairix_test_wait_wire::{Role, CHILD_EXIT_CODE};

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
    /// The pipe the child is held by could not be made or let go.
    const FAIL_PIPE: i32 = 15;

    /// How long the parent takes before it looks at the child: longer than a
    /// child that ended by itself on a timer would have lived.
    const LOOK_AFTER_NS: u64 = 20_000_000;
    /// How long the child lingers once let go, so a parent going straight to
    /// `wait` parks there; one that comes later reaps it at once, as `wait`
    /// must too.
    const LINGER_NS: u64 = 10_000_000;

    fn main() -> i32 {
        match tairix_rt::arg(1).and_then(Role::of_word) {
            Some(Role::Parent) => reap_any(),
            Some(Role::Child) => held(),
            None => FAIL_ROLE,
        }
    }

    /// Read standard input to its end, which comes only when the parent lets
    /// it go, then end with the status the parent reaps.
    fn held() -> i32 {
        let mut byte = [0];
        while matches!(Stdin.read(&mut byte), Ok(read) if read > 0) {}
        tairix_rt::park_ns(LINGER_NS);
        CHILD_EXIT_CODE
    }

    /// Spawn the child held by a pipe, find it running however long the
    /// parent took to look, let it go, and reap whichever child ends.
    fn reap_any() -> i32 {
        let Ok((read_end, write_end)) = tairix_rt::pipe_create() else {
            return FAIL_PIPE;
        };
        let mut wires = [FdWire::Inherit; STD_STREAM_COUNT];
        wires[STDIN as usize] = FdWire::Handle(read_end);
        let pid = tairix_rt::spawn_in(
            Role::Child.path().as_bytes(),
            &SpawnAttach {
                wires,
                ..SpawnAttach::INHERIT
            },
        );
        // The child holds a counted clone of the read end.
        let _ = tairix_rt::fs_close(read_end);
        if pid <= 0 {
            return FAIL_SPAWN;
        }
        tairix_rt::park_ns(LOOK_AFTER_NS);
        if tairix_rt::try_reap(pid) != Reap::Running {
            return FAIL_NOT_RUNNING;
        }
        if tairix_rt::fs_close(write_end) < 0 {
            return FAIL_PIPE;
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
