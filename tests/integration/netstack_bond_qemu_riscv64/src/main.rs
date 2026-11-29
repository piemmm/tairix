//! `plans/NETWORK.md` N9b-3-2-β-2-ii-b-bond QEMU integration test: boot the
//! production riscv64 (QEMU `virt`) `tairix-kernel` pipeline against
//! the shared `bond-net-root` whole-disk image — whose always-readable
//! `/System` volume carries the **kernel-signed virtio-net driver bundle**
//! (cross-compiled for riscv64) and a planted
//! `/System/Defaults/Network/network.conf` composing an **active-backup bond**
//! over two NICs — with **two** `virtio-net-device`s attached on the
//! `virtio,mmio` transports and the harness-side **bond** link peer serving
//! both wires, and prove live link-aggregation **failover** end to end over
//! the riscv64 virtio-**MMIO** + PLIC device-IRQ path.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_netstack_vertical::BondFailover);

#[cfg(not(itest_riscv64))]
fn main() {}
