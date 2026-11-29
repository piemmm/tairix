//! `plans/TELNET.md` QEMU integration test: boot the *production* aarch64
//! `tairix-kernel` pipeline on the `virt` board with the planted whole-disk
//! encrypted-root image, a virtio-net device attached, and the harness-side
//! **telnet-server** peer on its `dgram` netdev, then prove the RFC 854
//! client end to end over the live two-process network — the `telnet` command
//! process, the network stack, and the virtio-net driver each in its own
//! address space.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    /// The client's audited `comm`: the command word the runner types.
    const TELNET_COMMAND: &str = "telnet";

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[TELNET_COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
