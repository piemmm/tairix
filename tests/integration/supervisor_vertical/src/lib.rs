//! The memtest-takeover vertical (`plans/NEW-SUPERVISOR.md`), judged over
//! the production boot: once the boot completes, the Supervisor's destructive
//! whole-memory test takes the machine over — quiescing the other CPUs,
//! masking interrupts, stopping the watchdog and flattening paging — and
//! reports to the console until the runner reads its end.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod takeover;
#[cfg(freestanding)]
pub use takeover::{MemtestTakeover, Step};
