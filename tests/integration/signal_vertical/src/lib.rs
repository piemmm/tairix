//! The signal vertical (SPAWN stage `SP7`; `plans/STRESSTEST.md` `ST3`), on
//! every port:
//!
//! * a parent stops its spinning child and reaps the stop, continues it,
//!   terminates it, and reaps the termination's status, all through the
//!   production `signal` and `wait` syscalls;
//! * interrupts pushed through a console's production line discipline reach
//!   the process holding its foreground: the first is observed through signal
//!   intake, the second is left pending undrained, and the third, finding the
//!   slot taken, ends the process with the default action.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::Signals;
