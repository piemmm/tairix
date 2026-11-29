//! The device-IRQ verticals (`plans/WIRING.md` W3-B, `plans/PI.md` P11) on the
//! aarch64 `virt` board, on the port alone: the PL031 real-time clock's SPI,
//! discovered from the tree with its register window, is routed through the
//! GIC to the boot CPU and fired into a kernel-neutral `IrqTable`, which masks
//! the line before its waiter can see the wake.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod rtc;
#[cfg(itest_aarch64)]
pub use rtc::{Rtc, Step, OWNER};
