//! The memory-isolation vertical (`PLAN.md` Stages 2 and 3), on the port
//! alone: the MMU, not software, keeps one address space from another's
//! frames. A process can reach another's memory only through an explicit,
//! capability-checked shared-memory object, so a root that does not map a
//! page must fault on it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{run, Port, Step};
