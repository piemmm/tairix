//! The CPUs a production-boot vertical's run gives a kernel whose boot starts
//! its secondaries: the runner starts [`CPUS`], an aarch64 build describes as
//! many in its tree, and the kernel requires every one to come online.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The CPUs the run starts, the boot CPU among them.
pub const CPUS: u32 = 4;
