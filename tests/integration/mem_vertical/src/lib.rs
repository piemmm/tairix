//! The memory verticals, on every port:
//!
//! * `MemMap` (`plans/SPAWN.md` `SP5b-2`) — a program maps anonymous memory
//!   where the kernel places it, gives it back with a pattern in it, maps a
//!   range `FIXED`, which must read as zeros as the first did, verifies a
//!   pattern there and releases it; its read of the released range
//!   must kill it, audited as a read fault;
//! * `Heap` — `tairix-rt`'s `mem_map`-backed allocator, driven through boxes,
//!   vectors, reuse, growth and a trim, must give a range back and have no
//!   release refused.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{Heap, MemMap};
