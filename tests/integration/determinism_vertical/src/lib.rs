//! The determinism verticals, on the port alone: a fixed workload run on the
//! guest folds into one number that must equal the constant the host suite and
//! every other target assert. The guest's arithmetic is another backend's for
//! another ISA, so a divergence in `f64` lowering, an integer narrowing or a
//! sort's tie-break shows as a different digest and nowhere else; and each
//! target agrees with the constant, not with another target, so none passes by
//! never having run.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
mod wintersun;

#[cfg(freestanding)]
pub use vertical::{run, Claim};
#[cfg(freestanding)]
pub use wintersun::{ClientFrame, Figure, Rules, World};
