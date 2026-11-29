//! `plans/PI.md` P11 Chunk B-2 INCREMENT (2) QEMU integration test: boot
//! the production aarch64 `tairix-kernel` pipeline on the `virt` board with
//! a planted whole-disk encrypted-root image, and prove the **in-kernel
//! root-unlock kthread admission path** mounts the root so `root`/`root`
//! authenticates.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_unlock_vertical::UsersDbInstalled);

#[cfg(not(itest_aarch64))]
fn main() {}
