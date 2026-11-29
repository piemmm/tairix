//! The wait vertical (`plans/SPAWN.md` `SP6b`): a parent spawns its child
//! through the production `spawn` syscall and blocks in the production `wait`
//! for any child, which must answer the child it spawned with the status that
//! child ended with.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::Wait;
