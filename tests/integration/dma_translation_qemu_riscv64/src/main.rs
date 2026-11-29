//! The IOM16 vertical behind a RISC-V IOMMU translating at the second stage.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel;

#[cfg(itest_riscv64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Stage, Tables};

/// The unit walks the stage the kernel takes of one walking tables; the
/// board's interrupts arrive on wires through the PLIC, which no unit remaps;
/// its registers lie where the board fixes them, in a node the tree holds.
#[cfg(itest_riscv64)]
const RUN: Run = Run {
    interrupts: Interrupts::Wired,
    tables: Tables::Walked(Stage::Second),
    faults: Faults::Served,
    registers: Registers::AtOrAbove(0),
};

#[cfg(not(itest_riscv64))]
fn main() {}
