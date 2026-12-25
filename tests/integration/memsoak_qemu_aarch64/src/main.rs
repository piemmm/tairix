//! `plans/APPS.md` "Immediate work" I2/I3 QEMU integration test: boot the
//! *production* aarch64 `tairix-kernel` pipeline on the `virt` board with
//! the planted whole-disk encrypted-root image, log in as the seeded `root`
//! account, and prove — with a **numeric** `KernelMemoryStats` comparison on
//! the live system — that the per-cycle process footprint is exactly
//! reclaimed (the I2 teardown) and that the `top -d0` refresh shape retains
//! no kernel memory (the I3 live re-test). Then prove that a request for more
//! than is free is met from what the kernel caches, and that one past all
//! there is costs the caches nothing (`plans/SMARTRAM.md` SMART2).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_memsoak::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
