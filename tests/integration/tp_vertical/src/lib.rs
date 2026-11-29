//! The riscv64 thread-pointer vertical: `tp` is both the psABI thread pointer
//! U-mode writes freely and the port's per-hart kernel anchor, so the trap
//! vector must spill the program's value and reload the kernel's before
//! anything reads it. The adversarial probe writes a hostile `tp` before each
//! trap; the kernel must read its own hart identity at every one, and the
//! probe must get its own value back.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
extern crate alloc;

#[cfg(itest_riscv64)]
mod vertical;
#[cfg(itest_riscv64)]
pub use vertical::TpIsolation;
