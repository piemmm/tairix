//! WIRING QEMU integration test: the keypress vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! riscv64 `virt` board, decoding a key the runner injects through the
//! monitor.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::KEYPRESS);

#[cfg(not(itest_riscv64))]
fn main() {}
