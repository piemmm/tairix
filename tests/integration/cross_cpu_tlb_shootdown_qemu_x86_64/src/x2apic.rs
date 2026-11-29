//! WIRING Stage W6 QEMU integration test: the cross-CPU TLB shootdown
//! (`tests/integration/smp_vertical`) with its AP cold-plugged at an x2APIC id
//! past the eight bits xAPIC names (`plans/OPEN-DEFECTS.md` D679), which the
//! run fails without.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;
    use tairix_test_smp_vertical::{shootdown, Ap};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(boot: Boot) -> ! {
        shootdown(boot, Ap::PastXapic)
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
