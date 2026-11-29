//! `plans/TIMESYNC.md` TS-3 QEMU integration test: boot the production
//! riscv64 `tairix-kernel` pipeline on the `virt` board against the shared
//! `rtc-root` whole-disk image — whose read-only `/System` volume carries the
//! **kernel-signed Goldfish clock-chip driver bundle** and no other driver —
//! and prove the wall clock is established from the board's own clock chip.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_timesync_vertical::RtcClockSet);

#[cfg(not(itest_riscv64))]
fn main() {}
