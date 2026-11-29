//! `plans/NETWORK.md` N9b-3-2-β-2-ii-b-bond QEMU integration test: boot the
//! production aarch64 `tairix-kernel` pipeline on the `virt` board against
//! the shared `bond-net-root` whole-disk image — whose read-only `/System`
//! volume carries the **kernel-signed virtio-net driver bundle** and a
//! planted `/System/Defaults/Network/network.conf` composing an
//! **active-backup bond** over two NICs — with **two** `virtio-net-device`s
//! attached and the harness-side **bond** link peer serving both wires, and
//! prove live link-aggregation **failover** end to end.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_netstack_vertical::BondFailover);

#[cfg(not(itest_aarch64))]
fn main() {}
