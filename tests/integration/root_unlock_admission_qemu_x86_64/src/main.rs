//! `plans/OPEN-DEFECTS.md` D7 + D8 QEMU integration test: boot the production
//! x86_64 `tairix-kernel` pipeline with a planted whole-disk encrypted-root
//! image and prove the **virtio-blk-PCI MSI-X disk-completion interrupt**
//! drives the two-kthread admission path all the way through the interactive
//! encrypted-root unlock and the users-database install — the regression for
//! both the D7 triple fault (reaching the read-only `/System` mount) and the
//! D8 admission read stall (reaching the users-DB install).

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(tairix_test_unlock_vertical::UsersDbInstalled);

#[cfg(not(itest_x86_64))]
fn main() {}
