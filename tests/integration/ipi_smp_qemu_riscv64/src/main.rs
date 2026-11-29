//! Stage 3c QEMU integration test: the IPI vertical
//! (`tests/integration/smp_vertical`) on the two-hart riscv64 `virt` board,
//! whichever hart OpenSBI boots on. The other hart, started through SBI HSM,
//! takes its own supervisor-timer interrupt and the SBI IPI raised at it.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(boot: Boot) -> ! {
        tairix_test_smp_vertical::ipi(boot)
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
