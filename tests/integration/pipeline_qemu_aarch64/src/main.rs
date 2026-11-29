//! `plans/SPAWN.md` `SP10b` QEMU integration test: boot the *production*
//! aarch64 `tairix-kernel` pipeline on the `virt` board with the planted
//! whole-disk encrypted-root image, log in as the seeded `root` account,
//! and drive the spawned shell through real **pipelines and redirections**
//! over the spawn attach block and kernel pipes.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    /// The scripted round trip's last tool, `cat < /Users/root/nums.txt`.
    const FINAL_TOOL_COMM: &str = "cat";

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[FINAL_TOOL_COMM]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
