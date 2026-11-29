//! `ST2` QEMU integration test: the four-CPU memory-pinning and migration vertical
//! (`tests/integration/mem_pin_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_mem_pin_vertical::MemPinMigration);

#[cfg(not(itest_aarch64))]
fn main() {}
