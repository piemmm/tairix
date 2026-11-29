//! The IOM16 vertical behind a RISC-V IOMMU translating at the second stage,
//! on a `virt` board whose interrupts are an APLIC and the hart's IMSIC file
//! (`plans/IOMMU.md` IOM18.3, IOM18.4): the keyboard's MSI-X lands in a
//! memory-resident interrupt file of its own, whose notice reaches its driver.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel;

#[cfg(itest_riscv64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Stage, Tables};

/// The unit walks the stage the kernel takes of one walking tables; each PCI
/// function's messages are confined to its own file, the unit raising its
/// notice in the hart's, which takes every identity in any mode; its
/// registers lie where the board fixes them, in a node the tree holds.
#[cfg(itest_riscv64)]
const RUN: Run = Run {
    interrupts: Interrupts::Remapped { extended: None },
    tables: Tables::Walked(Stage::Second),
    faults: Faults::Served,
    registers: Registers::AtOrAbove(0),
};

#[cfg(not(itest_riscv64))]
fn main() {}
