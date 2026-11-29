//! `plans/TIMESYNC.md` TS-7 QEMU integration test: boot the production aarch64
//! `tairix-kernel` pipeline on the `virt` board against the shared
//! `dhcp-net-root` whole-disk image — whose read-only `/System` volume carries
//! the **kernel-signed virtio-net driver bundle** and a planted
//! `/System/Defaults/Network/network.conf` selecting `ipv4.method dhcp`, and
//! which carries **no configured time server at all** — with a
//! `virtio-net-device` attached and the harness-side
//! **DHCP-server-plus-NTP-server** link peer on the QEMU `dgram` netdev, and
//! prove the wall clock is established from the time server the *lease* named.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_timesync_vertical::NtpClockSet);

#[cfg(not(itest_aarch64))]
fn main() {}
