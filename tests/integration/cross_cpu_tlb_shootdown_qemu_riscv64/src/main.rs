//! WIRING Stage W6 QEMU integration test: the cross-CPU TLB shootdown
//! (`tests/integration/smp_vertical`) on the two-hart riscv64 `virt` board,
//! whose remote fence is an SBI RFENCE call the firmware must honour for a
//! live hart.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(boot: Boot) -> ! {
        tairix_test_smp_vertical::shootdown(boot)
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
