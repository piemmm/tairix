//! `plans/NETWORK.md` N16b QEMU integration test: boot the *production*
//! aarch64 `tairix-kernel` pipeline on the `virt` board with the planted
//! whole-disk encrypted-root image, a virtio-net device attached, and the
//! harness-side **SYN-flood** client peer on its `dgram` netdev, then prove
//! the listener's RFC 4987 stateless-SYN-cookie defence end to end over the
//! live two-process network — server process, network stack, and virtio-net
//! driver each in its own address space.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_tcpserve::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
