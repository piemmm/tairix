//! `plans/DHCP.md` D4c QEMU integration test: boot the production riscv64
//! (QEMU `virt`) `tairix-kernel` pipeline against the shared
//! `dhcp6-net-root` whole-disk image — whose always-readable `/System` volume
//! carries the **kernel-signed virtio-net driver bundle** (cross-compiled for
//! riscv64) and a planted `/System/Defaults/Network/network.conf` — with a
//! `virtio-net-device` attached on the `virtio,mmio` transport and the
//! harness-side **DHCPv6-server** link peer on the QEMU `dgram` netdev, and
//! prove RFC 8415 dynamic IPv6 addressing end to end over the riscv64
//! virtio-**MMIO** + PLIC device-IRQ path.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_riscv64))]
fn main() {}
