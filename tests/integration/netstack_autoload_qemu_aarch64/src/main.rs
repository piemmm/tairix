//! `plans/NETWORK.md` N4e-β QEMU integration test: boot the production
//! aarch64 `tairix-kernel` pipeline on the `virt` board against the shared
//! autoload-root disk, whose read-only `/System` store carries the
//! kernel-signed virtio-net driver bundle, with a `virtio-net-device` and the
//! harness-side `netstack_peer` link peer attached, and prove the two-process
//! network path end to end.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_aarch64))]
fn main() {}
