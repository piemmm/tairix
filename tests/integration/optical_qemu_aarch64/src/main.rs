//! `plans/DEVICES.md` USB optical vertical: boot the production aarch64
//! `tairix-kernel` pipeline against a root disk whose read-only `/System`
//! volume carries the signed xHCI, USB mass-storage and volume-manager
//! drivers and the test-only `optical` fixture, with a USB optical drive on
//! QEMU's xHCI controller holding a RISC OS disc
//! (`tairix_test_iso9660_image::riscos_disc`).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_optical::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
