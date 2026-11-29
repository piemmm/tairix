//! The port layer every freestanding QEMU test kernel stands on.
//!
//! A test kernel holds its vertical; this crate supplies, once per port, what
//! every vertical needs from the board: `kernel_main` with the port's entry
//! ABI (`entry!`), a panic handler reporting through the port's serial
//! console (`serial_panic!`), the global allocator (`heap!`), the console
//! (`note`), the finisher (`pass`, `fail`, `finish`), and where its own
//! memory lies physically (`frame_phys`). It links nothing behind the port,
//! so a kernel proving the port alone stays one.
//!
//! Every item is freestanding-only, so a host build compiles the crate empty
//! and these name no item the host documents.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod common;
#[cfg(freestanding)]
pub use common::*;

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
