//! `D1591` QEMU integration test: the floating-point isolation vertical
//! (`tests/integration/fp_vertical`) on a QEMU x86_64 model whose basic
//! `CPUID` leaves stop at 2.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_fp_vertical::FpCappedCpuid);

#[cfg(not(itest_x86_64))]
fn main() {}
