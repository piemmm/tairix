//! `Stage 4.HW` QEMU integration test: the driver-spawn vertical
//! (`tests/integration/driver_stub_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_driver_stub_vertical::DriverSpawn);

#[cfg(not(itest_riscv64))]
fn main() {}
