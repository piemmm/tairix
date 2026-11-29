//! The MI3 vertical behind a `virtio-iommu-pci`, its topology read from the
//! ACPI VIOT.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel;

#[cfg(itest_x86_64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Tables};

/// A virtio-iommu remaps no interrupt and keeps its domains' translations
/// itself. QEMU's has no MSI-X, and its INTx is routed only through ACPI's
/// `_PRT`, which the port does not read, so nothing hears its faults.
#[cfg(itest_x86_64)]
const RUN: Run = Run {
    interrupts: Interrupts::Unremapped,
    tables: Tables::Kept,
    faults: Faults::Unheard,
    registers: Registers::Unjudged,
};

#[cfg(not(itest_x86_64))]
fn main() {}
