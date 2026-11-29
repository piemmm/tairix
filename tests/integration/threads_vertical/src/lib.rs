//! The threads vertical (`plans/THREADS.md` `T3b-u`;
//! `docs/src/architecture/threads.md`): lightweight threads end to end on the
//! production kernel, on every port.
//!
//! The parent role of `tests/integration/threads_program` spawns and reaps
//! each child role through the production `spawn` and `wait` syscalls, which
//! run the production dispatch hook over the production live-space, wait and
//! signal producers:
//!
//! * `counter` — threads over one address space increment a shared counter
//!   under a futex mutex and are each joined for their tally, proving the
//!   shared heap and the kernel's clear-on-exit wake;
//! * `rendezvous` — a condition-variable wait a worker's notification ends;
//! * `tls` — each thread reads its own magic through its psABI thread pointer,
//!   before and after a trap;
//! * `exitearly` — a thread ending itself with `thread_exit` releases its
//!   joiner through the kernel's word;
//! * `parallel` — a `lib/parallel` pool's divided pass matches the same pass
//!   run on one thread, round after round;
//! * `reapchild` — a child reaped from a thread that is not the leader;
//! * `groupexit` — a group exit that must reach a sibling parked in the
//!   kernel;
//! * then a session killed through its anchor must end whole, and nothing
//!   outside it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::Threads;
