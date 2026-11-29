//! The block-transport fault vertical (`plans/FIX-IO.md` IO2).
//!
//! The fixture `tests/integration/blkio_fault_program`, holding
//! `CAP_IPC_ENDPOINT` alone, exercises the ticketed call endpoint, the
//! per-request deadline, the reply wait-set and the reap and cancel paths,
//! all the shipped kernel objects; a request fails closed at an elapsed
//! deadline the production timer notices.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::BlkioFault;
