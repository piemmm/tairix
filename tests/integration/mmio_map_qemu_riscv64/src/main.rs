//! PI P10 5d-0-ii QEMU integration test: the mmio vertical
//! (`tests/integration/mmio_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(
    tairix_test_mmio_vertical::MmioMap<tairix_test_mmio_vertical::VirtRiscv64>
);

#[cfg(not(itest_riscv64))]
fn main() {}
