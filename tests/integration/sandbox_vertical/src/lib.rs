//! The parser-sandbox seam vertical (`docs/src/security/sandbox.md`;
//! `plans/APPS.md` S8b), over the kernel sandbox spawn mode.
//!
//! The parent role of `tests/integration/sandbox_program` spawns each
//! sandboxed worker through the seam's production launcher (`pipe_create` +
//! `SpawnAttach::sandbox` + `spawn` + `wait`) and drives container and
//! instruction decode through a sandboxed decode worker, real crash
//! containment, the syscall wall from the inside, the duplex session from a
//! wait-set, and a supervised stream whose paced replacement is a timed park.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::Sandbox;
