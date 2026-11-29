//! The scheduler-drive vertical (`plans/WIRING.md` W7), on the port alone: a
//! context switch through the Arch HAL round-trips, a live MLFQ scheduler
//! dispatches a batch of tasks with the port's IPI live, and the port's timer
//! then drives the idle scheduler. It is the MLFQ policy's QEMU coverage on
//! aarch64 and riscv64.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{run, Port, Step, CPUS};
