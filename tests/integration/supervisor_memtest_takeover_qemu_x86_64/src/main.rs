//! `plans/NEW-SUPERVISOR.md` §9 Stage E QEMU integration test: boot the
//! production x86_64 `tairix-kernel` pipeline and drive the pre-boot
//! Supervisor's one-way **`memtest` takeover**, proving the
//! x86_64 `MachineTakeover` mechanism takes the whole machine over and tests
//! all of RAM continuously. The x86_64 sibling of the aarch64/riscv64 takeover
//! verticals.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_supervisor_vertical::MemtestTakeover);

#[cfg(not(itest_x86_64))]
fn main() {}
