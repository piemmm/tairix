//! `plans/NETWORK.md` N4e / `plans/ARCHSUPPORT.md` A4 QEMU integration test:
//! boot the production x86_64 `tairix-kernel` pipeline against the shared
//! whole-disk autoload-root image — whose always-readable `/System` volume
//! carries the **kernel-signed virtio-net driver bundle** in its `Drivers/`
//! store (cross-compiled for x86_64) alongside the input and display bundles
//! — with a `virtio-net-pci` device attached on the PCI bus and the
//! harness-side `netstack_peer` link peer on the QEMU `dgram` netdev, and
//! prove the full **two-process** network path end to end over the x86_64
//! virtio-**PCI** + MSI-X device-IRQ path.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_x86_64))]
fn main() {}
