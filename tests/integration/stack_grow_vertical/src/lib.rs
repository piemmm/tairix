//! The demand-grown user stack vertical (`plans/SPAWN.md` `SP11c`, `SP11e`;
//! `docs/src/architecture/memory.md` §7c), on every port.
//!
//! The parent role of `tests/integration/stack_grow_program` spawns and reaps
//! each child role through the production `spawn` and `wait` syscalls, every
//! user fault running the production stack-growth resolver over the
//! production live-space producer:
//!
//! * `grow` — recurses far past the eagerly committed stack top, verifying
//!   every frame's bytes survive the fault-driven growth, exits 0;
//! * `limit` — lowers its own `StackBytes` soft bound via `rlimit_set`, then
//!   recurses past it: the growth path refuses the bound and the kernel
//!   fault-kills it;
//! * `guard` — reads the unmapped guard page below the reserved span:
//!   fault-killed, the structural defence intact.
//!
//! Each role's parameters derive from the kernel's one stack policy
//! (`tairix_kernel::spawn_layout`).
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::StackGrow;
