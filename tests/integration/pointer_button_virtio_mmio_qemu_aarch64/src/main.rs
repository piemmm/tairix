//! QEMU integration test: the pointer-button vertical
//! (`tests/integration/virtio_qemu_support`) over the production boot on the
//! aarch64 `virt` board. It guards the runner's button mask: QEMU's HMP
//! `mouse_button` help mislabels its state bits, so a scripted right-click
//! must reach the guest as `BTN_RIGHT` (`0x111`), never the middle button.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_test_virtio_qemu_support::virtio_kernel!(tairix_test_virtio_qemu_support::POINTER_BUTTON);

#[cfg(not(itest_aarch64))]
fn main() {}
