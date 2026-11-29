//! `M1` QEMU integration test: the demand-paged file-mapping vertical
//! (`tests/integration/file_map_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_file_map_vertical::FileMap);

#[cfg(not(itest_aarch64))]
fn main() {}
