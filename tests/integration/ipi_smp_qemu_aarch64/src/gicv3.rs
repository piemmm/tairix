//! The IPI vertical (`tests/integration/smp_vertical`) on a four-core GICv3
//! `virt` board: each SGI raised through `ICC_SGI1R_EL1` to a secondary's
//! redistributor (`plans/IOMMU.md` IOM18.1).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;

    include!(concat!(env!("OUT_DIR"), "/gicv3_tree.rs"));

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(_boot: Boot) -> ! {
        tairix_test_smp_vertical::ipi(DTB_BLOB)
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
