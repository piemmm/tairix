//! The referenced-bit vertical (`plans/SWAPSWAPSWAP.md`), on the port alone:
//! the per-page referenced bit the cold-page clock scan
//! (`kernel/mem::coldscan`) decides by, read and cleared through
//! `tairix_arch_api::mmu::AddressSpace::test_and_clear_accessed` on real
//! (emulated) translation, where the host page-table double cannot show it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{run, Port, Step};
