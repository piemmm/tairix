//! Stage W11-B QEMU integration test: the keypress vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! aarch64 `virt` board, decoding a key the runner injects through the
//! monitor.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::KEYPRESS);

#[cfg(not(itest_aarch64))]
fn main() {}
