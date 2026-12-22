//! `plans/WIRELESS.md` W13 QEMU integration test: the production aarch64
//! pipeline in the graphical world against the `wifi-desktop-root` disk, where
//! the desktop's Wi-Fi panel and join window join the simulated WPA3 network
//! over the harness's DHCP-server peer.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

// At `Debug`, so the input drivers' `irq_bind` records the typed steps wait on
// reach the console.
#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_itest_boot_chassis::Unjudged,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_aarch64))]
fn main() {}
