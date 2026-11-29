//! The CPUs and RAM the SMP and physical-map verticals' runs give a kernel:
//! a guest's build describes them in its tree or sizes its run by them, and
//! the runner starts the machine with them, so the two cannot drift.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The CPUs the aarch64 IPI run starts, the boot CPU among them.
pub const IPI_CPUS: u32 = 4;

/// The CPUs a TLB-shootdown run starts: its handshake serves one secondary.
pub const TLB_CPUS: u32 = 2;

/// The CPUs the scheduler stress requires.
pub const STRESS_CPUS: u32 = 4;

/// The RAM a physical-map run gives, in mebibytes: enough that RAM spans
/// gigapages above the one holding the kernel image.
pub const PHYSMAP_RAM_MIB: u32 = 3072;
