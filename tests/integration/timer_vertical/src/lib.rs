//! The timer vertical (`PLAN.md` Stage 3): on the port alone, the one-shot
//! timer armed through the Arch HAL `Timer` fires,
//! and its tick callback re-arms it, again and again — TAIRiX is tickless, so
//! nothing but the re-arm makes the next fire.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{run, Step};
