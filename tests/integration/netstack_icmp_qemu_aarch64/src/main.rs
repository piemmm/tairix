//! The ICMP echo tools QEMU vertical (`plans/NETWORK.md` N8b-2b-β,
//! `plans/NETMAP.md` NM-S3): boot the *production* aarch64 `tairix-kernel`
//! pipeline on the `virt` board with the planted whole-disk encrypted-root
//! image, a virtio-net device attached, and the harness-side echo peer on its
//! `dgram` netdev, then prove `ping` and `traceroute` end to end over the live
//! two-process network — each tool, the network stack, and the virtio-net
//! driver in its own address space.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;

    /// The tools' audited `comm`s: the command words the runner types.
    const TOOLS: &[&str] = &["ping", "traceroute"];

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(TOOLS),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
