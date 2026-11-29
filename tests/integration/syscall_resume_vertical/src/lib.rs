//! The syscall-continuation vertical (`plans/FIX-SYSCALL.md`), on every port:
//! a call that completes while a preemption is owed suspends its task with the
//! result held on the task's kernel stack, the CPU runs another task that
//! parks, and the suspended task resumes with its result intact.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::SyscallResume;
