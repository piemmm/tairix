//! WIRING Stage W6 QEMU integration test: the cross-CPU TLB shootdown
//! (`tests/integration/smp_vertical`) on the two-core aarch64 `virt` board.
//! Its inner-shareable `tlbi` reaches every core with no acknowledge, and the
//! run's model offers PAN, which both cores must hold.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(_boot: Boot) -> ! {
        tairix_test_smp_vertical::shootdown(DTB_BLOB)
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
