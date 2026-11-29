//! The production demand-paged file-mapping vertical (`plans/APPS.md` M1;
//! `docs/src/architecture/memory.md` §7o).
//!
//! The production dispatch hook gains the live-space producer as its file
//! mapper and a read-only filesystem double serving the one fixture file
//! (`tairix_test_file_map_wire`). The parent role of
//! `tests/integration/file_map_program` spawns and reaps each child role
//! through the production `spawn` and `wait` syscalls:
//!
//! * `verify` — demand-faults the first, an interior and the end-of-file
//!   straddle page, read-verifies the bytes and the zero fill, proves the
//!   mapping survives `fs_close`, hands an untouched mapped page to `fs_open`
//!   (the copy-path fault-resolution proof), unmaps, exits 0;
//! * `wild` — reads a mapping it unmapped: fault-killed;
//! * `store` — stores to a resident page of the read-only mapping: the
//!   write-fault gate kills it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod fixture_fs;
#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::FileMap;
