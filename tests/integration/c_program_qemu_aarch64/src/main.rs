//! `CC5` QEMU integration test: the C-ABI vertical
//! (`tests/integration/c_abi_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_c_abi_vertical::CAbi);

#[cfg(not(itest_aarch64))]
fn main() {}
