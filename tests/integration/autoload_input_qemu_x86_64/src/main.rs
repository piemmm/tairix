//! `plans/ARCHSUPPORT.md` A4 QEMU integration test: boot the production
//! x86_64 `tairix-kernel` pipeline with a planted whole-disk encrypted-root
//! image that carries the **kernel-signed virtio-input keyboard driver
//! bundle** in its always-readable `/System` store, plus an attached
//! `virtio-keyboard-pci` device, and prove the full **driver-loading-by-
//! discovery autoload path** over the virtio-**PCI** bus: one user-space
//! driver instance for the discovered virtio-input node delivering a typed
//! key to the kernel input-focus arbiter.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_input_vertical::KeyDelivered,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_x86_64))]
fn main() {}
