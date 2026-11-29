//! The MI3 vertical behind a `virtio-iommu-pci` on the ECAM host.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel;

#[cfg(itest_riscv64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Tables};

/// The unit keeps its domains' translations itself; the board's interrupts
/// arrive on wires through the PLIC, which no unit remaps.
#[cfg(itest_riscv64)]
const RUN: Run = Run {
    interrupts: Interrupts::Wired,
    tables: Tables::Kept,
    faults: Faults::Served,
    // Past 4 GiB, in the host's 64-bit window, which only the kernel half's
    // device leaves reach.
    registers: Registers::AtOrAbove(1 << 32),
};

#[cfg(not(itest_riscv64))]
fn main() {}
