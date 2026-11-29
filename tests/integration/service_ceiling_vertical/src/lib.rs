//! The per-service account ceiling vertical (`plans/USERS.md` U4).
//!
//! The compiled system identity table is installed into the spawn-as-user
//! seam and the hardware tree seeded with one node. The parent role of
//! `tests/integration/service_ceiling_program`, holding `CAP_PROC_SPAWN` and
//! `CAP_SPAWN_AS_USER`, switches the `svc` role into the devmgr account
//! through the production `spawn` syscall, under a manifest that requests
//! devmgr's whole ceiling plus every sibling service's defining capability,
//! and propagates its verdict: what survives is the intersection with the
//! account's compiled ceiling.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::ServiceCeiling;
