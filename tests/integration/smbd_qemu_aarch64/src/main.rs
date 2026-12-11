//! `plans/SHARING.md` SH12 QEMU integration test: `smbfs` mounting the
//! shares `smbd` serves, over the loopback interface, on the production
//! aarch64 pipeline.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    // The script types the shell's `exit` only once both shares have been let
    // go, so the run ends after every step it asserts.
    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&["unmount"]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
