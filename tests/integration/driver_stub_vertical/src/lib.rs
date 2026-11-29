//! The driver verticals (`PLAN.md` Stage 4.HW; `plans/USB.md` U1): the signed
//! stub driver of `tests/integration/driver_register_program`, autoloaded for
//! a discovered node through the production device manager, signed spawn
//! loader and driver spawn.
//!
//! * `DriverSpawn` — the stub finds its reply port by name, checks the one
//!   register-window grant its node requested, and replies over production
//!   IPC with the handle the kernel expects, then exits 0;
//! * `DriverUnload` — the stub, admitted but never run, is torn down
//!   through the production unload, which reclaims its task and capability
//!   record and refuses a second unload as unknown.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{DriverSpawn, DriverUnload};
