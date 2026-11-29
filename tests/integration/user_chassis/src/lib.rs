//! The production kernel composition a QEMU vertical runs its user programs
//! on.
//!
//! `registry_kernel!` is a vertical's whole kernel: it brings the board up,
//! composes the scheduler, dispatch hook, process wait and signal producers,
//! hardware tree, live MMIO and DMA producers with the DMA quarantine, spawn
//! services and session reaper as the boot path does, and runs the
//! vertical's `Vertical::run` over them — typically a program spawned through
//! the production spawn seam and reaped by the production dispatch loop,
//! passing only on an exit of 0. A vertical may `Watch` each syscall its
//! programs make and `Audit` the kernel's security decisions.
//!
//! Every item is freestanding-only, so a host build compiles the crate empty
//! and these name no item the host documents.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod compose;
#[cfg(freestanding)]
pub use compose::*;
#[cfg(freestanding)]
mod watch;
#[cfg(freestanding)]
pub use watch::{Call, Watch};

#[cfg(itest_aarch64)]
mod port_aarch64;
#[cfg(itest_aarch64)]
pub use port_aarch64::*;

#[cfg(itest_riscv64)]
mod port_riscv64;
#[cfg(itest_riscv64)]
pub use port_riscv64::*;

#[cfg(itest_x86_64)]
mod port_x86_64;
#[cfg(itest_x86_64)]
pub use port_x86_64::*;
