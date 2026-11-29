//! What the anonymous-memory vertical's kernel hands its program
//! (`tests/integration/mem_map_program`).
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of its argument vector, whose second is
/// the address its `FIXED` map is made at.
pub const PROGRAM: &[u8] = b"mm";

/// The pages each region spans: two, so the pattern crosses a page boundary.
pub const REGION_PAGES: usize = 2;
