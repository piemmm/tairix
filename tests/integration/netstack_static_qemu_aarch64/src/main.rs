//! `plans/NETWORK.md` N9b-3-2-β-2-ii-b QEMU integration test: boot the
//! production aarch64 `tairix-kernel` pipeline on the `virt` board against
//! the shared `static-net-root` whole-disk image — whose read-only `/System`
//! volume carries the **kernel-signed virtio-net driver bundle** and a
//! planted `/System/Defaults/Network/network.conf` — with a
//! `virtio-net-device` attached and the harness-side **static-addressing**
//! link peer on the QEMU `dgram` netdev, and prove the `<iface>.match.node`
//! binding **and** static addressing end to end.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_aarch64))]
fn main() {}
