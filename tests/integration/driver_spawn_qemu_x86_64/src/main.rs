//! `Stage 4.HW` QEMU integration test: the driver-spawn vertical
//! (`tests/integration/driver_stub_vertical`) on the QEMU x86_64 machine.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_driver_stub_vertical::DriverSpawn);

#[cfg(not(itest_x86_64))]
fn main() {}
