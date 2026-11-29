//! The syscall-register vertical, on every port.
//!
//! The trap convention (`lib/abi-trap`) promises that a syscall gives back
//! every register but its result's, and every compiled wrapper relies on it:
//! a port whose entry stub left kernel residue there would miscompile each
//! call site and leak kernel state to user mode. A probe loads a sentinel into
//! every general register it may set and traps once; the watch requires
//! the arguments to arrive marshalled exactly and answers, and the probe
//! passes only if every register came back whole with the answer in the
//! result register.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::SyscallRegs;
