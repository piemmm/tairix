//! The scheduling vertical (`PLAN.md` P-series; `plans/SPAWN.md` `SP2`), on
//! every port:
//!
//! * two yielder processes share the CPU, each yield returning to it;
//! * a pair of threads that issue no syscall, each spinning until the other
//!   advances, finishes only because the timer preempts each in turn;
//! * a lone spinner, with nothing to switch to, is never preempted: the
//!   kernel is tickless and leaves the timer unarmed;
//! * yet a reschedule IPI it takes in user mode, which is not a tick,
//!   preempts it exactly once;
//! * two kernel threads, one holding interrupt taking masked, hand the CPU
//!   back and forth, each resuming under its own mask.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod kthread;
#[cfg(freestanding)]
pub use kthread::KthreadSwitch;
#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{PreemptWake, Sched};
