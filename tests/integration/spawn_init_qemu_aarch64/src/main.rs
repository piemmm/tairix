//! `SP3` QEMU integration test: the spawn-init vertical
//! (`tests/integration/spawn_init_vertical`) over the production boot on the
//! aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_spawn_init_vertical::SpawnInit,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_aarch64))]
fn main() {}
