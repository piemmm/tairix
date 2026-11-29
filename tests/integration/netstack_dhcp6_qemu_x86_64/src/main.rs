//! `plans/DHCP.md` D4c QEMU integration test: boot the production x86_64
//! `tairix-kernel` pipeline against the shared `dhcp6-net-root` whole-disk
//! image — whose read-only `/System` volume carries the **kernel-signed
//! virtio-net driver bundle** (cross-compiled for x86_64) and a planted
//! `/System/Defaults/Network/network.conf` — with a `virtio-net-pci` device
//! attached on the PCI bus and the harness-side **DHCPv6-server** link peer on
//! the QEMU `dgram` netdev, and prove RFC 8415 dynamic IPv6 addressing end to
//! end over the x86_64 virtio-**PCI** + MSI-X device-IRQ path.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_x86_64))]
fn main() {}
