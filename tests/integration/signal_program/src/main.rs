//! SPAWN stage `SP7` / `plans/STRESSTEST.md` `ST3` fixture program: the
//! signal vertical's (`tests/integration/signal_vertical`) one program image,
//! in three roles.
//!
//! * `parent` spawns the child, stops it and reaps the stop, continues it,
//!   terminates it, and reaps the termination's status;
//! * `child` spins, never blocking, so each signal lands on a running or
//!   queued task;
//! * `intake` opts in to signal intake, waits on the signal wait-set member
//!   for the first interrupt, takes it, then parks with the rest undrained.
//!
//! Each failure exits with a distinct status, which the vertical reports. On
//! the host it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::{Signal, SignalIntakeOp, WaitFlags, WaitSourceKind, WaitStatus};
    use tairix_rt::WaitSet;
    use tairix_test_signal_wire::Role;

    /// No role word, or one the image does not run.
    const FAIL_ROLE: i32 = 9;

    fn main() -> i32 {
        match tairix_rt::arg(1).and_then(Role::of_word) {
            Some(Role::Parent) => parent(),
            Some(Role::Child) => loop {
                core::hint::spin_loop();
            },
            Some(Role::Intake) => intake(),
            None => FAIL_ROLE,
        }
    }

    fn parent() -> i32 {
        let child = tairix_rt::spawn(Role::Child.path().as_bytes());
        if child <= 0 {
            return 20;
        }
        if tairix_rt::signal(child, Signal::Stop) != 0 {
            return 21;
        }
        let mut status = WaitStatus::Exited(-1);
        let reaped = tairix_rt::wait(child, &mut status, WaitFlags::STOPPED);
        if reaped < 0 {
            return 22;
        }
        if reaped != child {
            return 23;
        }
        if status != WaitStatus::Stopped(Signal::Stop) {
            return 24;
        }
        if tairix_rt::signal(child, Signal::Continue) != 0 {
            return 25;
        }
        if tairix_rt::signal(child, Signal::Terminate) != 0 {
            return 26;
        }
        let mut code = -1;
        if tairix_rt::wait_exit(child, &mut code) < 0 {
            return 27;
        }
        if Some(code) != Signal::Terminate.termination_status() {
            return 28;
        }
        0
    }

    fn intake() -> i32 {
        if tairix_rt::signal_intake(SignalIntakeOp::Enable) != 0 {
            return 30;
        }
        let Ok(set) = WaitSet::create() else {
            return 31;
        };
        if set.add(WaitSourceKind::Signal, 0, 0).is_err() {
            return 32;
        }
        if set.wait_until(u64::MAX) != Ok(Some(0)) {
            return 33;
        }
        if tairix_rt::signal_intake(SignalIntakeOp::Take) != i64::from(Signal::Interrupt.as_u32()) {
            return 34;
        }
        // The next interrupt waits undrained, and the one after finds the
        // slot taken and ends the task with the default action; a park that
        // returns at all has failed.
        let _ = tairix_rt::park_forever();
        35
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
