//! The window-backed kthread stack verticals (`plans/OPEN-DEFECTS.md` D82),
//! over the production boot: once the boot completes, a stack drawn from the
//! tier it installed lies in the kernel remap window, and a kthread spawned on
//! it faults synchronously, on its own stack, the moment it stores into the
//! unmapped guard slot below it, not at its next reschedule as the
//! software-canary fallback would catch it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

mod stack;
pub use stack::{Published, Stack, Step};

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{claim_fault_slot, Overrun, Port};
