//! `plans/NETWORK.md` N4e-riscv64 QEMU integration test: boot the production
//! riscv64 (QEMU `virt`) `tairix-kernel` pipeline against the shared
//! whole-disk autoload-root image — whose always-readable `/System` volume
//! carries the **kernel-signed virtio-net driver bundle** in its `Drivers/`
//! store (cross-compiled for riscv64) alongside the input and display bundles
//! — with a `virtio-net-device` attached on the `virtio,mmio` transport and
//! the harness-side `netstack_peer` link peer on the QEMU `dgram` netdev, and
//! prove the full **two-process** network path end to end over the riscv64
//! PLIC device-IRQ path.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_riscv64))]
fn main() {}
