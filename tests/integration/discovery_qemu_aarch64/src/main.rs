//! `plans/ZEROCONF.md` Z4 QEMU integration test: boot the *production*
//! aarch64 `tairix-kernel` pipeline on the `virt` board with the planted
//! whole-disk encrypted-root image, a virtio-net device attached, and the
//! harness-side **multicast DNS responder** on its `dgram` netdev, then prove
//! link-local discovery end to end: `dns-sd` through `lib/discovery`, the
//! discovery channel, `discoveryd`'s front, and the capability-empty decoder
//! that parsed the peer's datagrams.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    /// The lookup tool's audited `comm`: the command word the runner types.
    const DNS_SD_COMMAND: &str = "dns-sd";

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[DNS_SD_COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
