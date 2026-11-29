//! The user-counters vertical, on the port alone: a CPU the kernel holds
//! gives user code none of its counters, whatever reset or firmware left in
//! the controls. QEMU resets them closed, so the run opens them itself before
//! the port's hold.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{run, Controls, Step};
