//! `plans/NEW-SUPERVISOR.md` §9 Stage E QEMU integration test: boot the
//! production riscv64 `virt` pipeline and drive the pre-boot Supervisor's
//! one-way **`memtest` takeover**, proving the riscv64
//! `MachineTakeover` mechanism takes the whole machine over, tests all of
//! RAM, and ends in a **machine reset**.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_supervisor_vertical::MemtestTakeover);

#[cfg(not(itest_riscv64))]
fn main() {}
