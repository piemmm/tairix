//! `plans/PI.md` P11 Chunk B-2 QEMU integration test: the root-unlock
//! vertical (`tests/integration/virtio_qemu_support`) over the production
//! boot on the aarch64 `virt` board, over the virtio-MMIO bus.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::ROOT_UNLOCK);

#[cfg(not(itest_aarch64))]
fn main() {}
