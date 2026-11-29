//! `plans/STRESSTEST.md` ST4 QEMU integration test: boot the *production*
//! aarch64 `tairix-kernel` pipeline on the `virt` board with the planted
//! whole-disk encrypted-root image, log in as the seeded `root` account,
//! start **`sysmon`** on the console, drive a refresh, watch the rendered
//! kernel-statistics figures on the transcript, and quit back to an intact
//! shell prompt.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    /// The monitor's audited `comm`: the command word the runner types.
    const MONITOR_COMM: &str = "sysmon";

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[MONITOR_COMM]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
