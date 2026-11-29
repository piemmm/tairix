//! The IOM15 vertical behind an `SMMUv3` at stage 2, on a GICv3 `virt` board
//! with its ITS (`plans/IOMMU.md` IOM18.1, IOM18.2): the keyboard's MSI-X
//! reaches the arbiter as an LPI through its own domain.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(itest_aarch64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Stage, Tables};

/// The unit walks the stage the kernel takes of one offering both; each PCI
/// function's MSI-X arrives through the ITS, confined to the LPIs its routes
/// were given, its doorbell mapped in its domain, and a GICv3 CPU interface
/// takes every LPI in any mode.
#[cfg(itest_aarch64)]
const RUN: Run = Run {
    interrupts: Interrupts::Remapped { extended: None },
    tables: Tables::Walked(Stage::Second),
    faults: Faults::Served,
    registers: Registers::Unjudged,
};

/// The tree of the board this binary boots.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/gicv3_tree.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
