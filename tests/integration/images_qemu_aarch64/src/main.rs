//! `plans/DISK-IMAGES.md` DI7 and `plans/ARCHIVES.md` AR11 vertical: boot
//! the production aarch64 `tairix-kernel` pipeline against a root disk whose
//! read-only `/System` volume carries the signed AmigaDOS, ADFS, ISO 9660 and
//! archive drivers and the test-only `images` fixture, and whose root volume
//! holds an Acorn ADFS floppy, an AmigaDOS floppy, the RISC OS disc and an
//! archive of each format in the user's home.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_images::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
