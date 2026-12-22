//! `plans/WIRELESS.md` W11 QEMU integration test: the production aarch64
//! pipeline against the `wifi-net-root` disk, whose fixture radio joins the
//! simulated WPA2 and WPA3 networks the serial script asks it to, each over the
//! harness's DHCP-server peer.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_itest_boot_chassis::Unjudged);

#[cfg(not(itest_aarch64))]
fn main() {}
