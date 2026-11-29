//! The MI3 vertical behind a `virtio-iommu-pci` on the ECAM host.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(itest_aarch64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Tables};

/// The unit keeps its domains' translations itself; the board's interrupts
/// arrive on the GICv2's wired lines.
#[cfg(itest_aarch64)]
const RUN: Run = Run {
    interrupts: Interrupts::Wired,
    tables: Tables::Kept,
    faults: Faults::Served,
    registers: Registers::Unjudged,
};

/// The tree of the board this binary boots.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/virtio_tree.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
