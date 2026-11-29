//! The FIQ masked-section self-sample on a GICv3 `virt` board: the cadence a
//! Group 0 interrupt of the boot CPU's redistributor, acknowledged through
//! `ICC_IAR0_EL1` (`plans/IOMMU.md` IOM18.1).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
#[path = "kernel.rs"]
mod kernel;

/// The GICv3 `virt` board's tree.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/gicv3_tree.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
