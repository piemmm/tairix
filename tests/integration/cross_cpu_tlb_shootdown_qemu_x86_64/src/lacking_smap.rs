//! WIRING Stage W14 QEMU integration test: an AP offering no SMAP beside a
//! boot CPU that holds it is refused for that and dropped from the map, never
//! running the kernel's entry (`plans/OPEN-DEFECTS.md` D1592).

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
        shootdown(boot, Ap::LackingSmap)
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
