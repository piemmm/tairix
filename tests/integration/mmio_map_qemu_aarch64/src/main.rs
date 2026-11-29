//! PI P10 5d-0-ii QEMU integration test: the mmio vertical
//! (`tests/integration/mmio_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(
    tairix_test_mmio_vertical::MmioMap<tairix_test_mmio_vertical::VirtAarch64>
);

#[cfg(not(itest_aarch64))]
fn main() {}
