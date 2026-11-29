//! The syscall-continuation vertical's program
//! (`tests/integration/syscall_resume_vertical`): two ordinary `clock_get`
//! calls, the first held at the vertical's barrier and the second suspended
//! at its return while another task runs. Each must return the kernel's
//! answer; exit 0 is a pass and each stale result has a status of its own.
//!
//! On the host it is an inert stub.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_test_syscall_resume_wire::{AT_THE_BARRIER, COMPETING, FIRST, HELD, SECOND};

    const STALE_AT_THE_BARRIER: i32 = 1;
    const STALE_AFTER_SUSPENSION: i32 = 2;
    const NO_ROLE: i32 = 3;

    fn main() -> i32 {
        let second_reading = match tairix_rt::arg(1) {
            Some(FIRST) => HELD,
            Some(SECOND) => COMPETING,
            _ => return NO_ROLE,
        };
        if tairix_rt::clock_get() != AT_THE_BARRIER {
            return STALE_AT_THE_BARRIER;
        }
        if tairix_rt::clock_get() != second_reading {
            return STALE_AFTER_SUSPENSION;
        }
        0
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
