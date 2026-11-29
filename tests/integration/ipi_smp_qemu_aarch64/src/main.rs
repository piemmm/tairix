//! WIRING Stage W6 QEMU integration test: the IPI vertical
//! (`tests/integration/smp_vertical`) on the four-core aarch64 `virt` board
//! with a GICv2. Each secondary core, started over the PSCI conduit the tree
//! declares, takes its own generic-timer PPI and the SGI the boot core raises
//! at it, through the GIC the tree names (`plans/PI.md` P3, P5).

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
        tairix_test_smp_vertical::ipi(DTB_BLOB)
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
