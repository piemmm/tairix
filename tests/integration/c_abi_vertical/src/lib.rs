//! The C-ABI vertical (`plans/CCOMPAT.md` `CC3`/`CC5`), on every port:
//!
//! * a program over crt0 and the `abi-sys` stubs must end with the status its
//!   argument vector names, proving crt0's argument hand-off and its exit;
//! * a program written in C against the generated `include/` headers must
//!   pass every check it makes, its capability query reaching the kernel with
//!   exactly the one argument it passed. Its `clock_get` is answered with the
//!   reading the C source requires, so the 64-bit result path is checked end
//!   to end.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::CAbi;
