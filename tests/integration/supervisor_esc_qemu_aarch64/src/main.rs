//! `plans/NEW-SUPERVISOR.md` §7 QEMU integration test: boot the production
//! aarch64 `tairix-kernel` pipeline on the `virt` board with a planted
//! whole-disk encrypted-root image, press **`ESC`** at the pre-mount boot
//! screen to drop into the in-kernel **pre-boot Supervisor** REPL, run a
//! read-only command, `continue` back to the normal unlock, and prove the
//! resumed unlock still mounts the encrypted `ARXFS` root.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_unlock_vertical::UsersDbInstalled);

#[cfg(not(itest_aarch64))]
fn main() {}
