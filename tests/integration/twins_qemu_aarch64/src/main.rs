//! The twin-volume vertical (the *Twins* rules of
//! `docs/src/filesystem/drives.md`): boot the production aarch64
//! `tairix-kernel` pipeline against a root disk whose read-only `/System`
//! volume carries the signed xHCI, USB mass-storage, volume-manager and FAT32
//! drivers and the test-only `twins` fixture, with two USB sticks on QEMU's
//! xHCI controller each holding a copy of one labelled FAT32 image
//! (`tairix_test_fat32_image::build_labelled_image`).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_twins::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
