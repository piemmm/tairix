//! `plans/TIMESYNC.md` TS-6 QEMU integration test: network time switched off
//! and back on while `timed` runs.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_timesync_vertical::NetworkTimeSwitched);

#[cfg(not(itest_aarch64))]
fn main() {}
