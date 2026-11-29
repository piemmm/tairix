//! QEMU integration test: the AES-CBC vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! aarch64 `virt` board, the device's cipher text held to the NIST
//! SP 800-38A known answer.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::AES_CBC);

#[cfg(not(itest_aarch64))]
fn main() {}
