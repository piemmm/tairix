//! Stage W11 QEMU integration test: the block vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! aarch64 `virt` board, over the virtio-MMIO bus.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::BLOCK);

#[cfg(not(itest_aarch64))]
fn main() {}
