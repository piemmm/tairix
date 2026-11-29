//! `D359` QEMU integration test: the floating-point isolation vertical
//! (`tests/integration/fp_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_fp_vertical::Fp);

#[cfg(not(itest_aarch64))]
fn main() {}
