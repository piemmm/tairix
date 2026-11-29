//! Stage 5 end-to-end QEMU integration test: the FAT32 vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! QEMU x86_64 machine, over the virtio-PCI bus.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::FAT32_VOLUME);

#[cfg(not(itest_x86_64))]
fn main() {}
