//! The netstack-autoload vertical on a four-CPU machine
//! (`plans/FIX-SLEEPLOCK.md` S6): the same boot over a tree describing all
//! four CPUs, so the boot starts every one of them.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

/// The four-CPU `virt` tree the build embedded as `smp_tree.rs`.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/smp_tree.rs"));
}

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel! {
    witness: tairix_itest_boot_chassis::Unjudged = tairix_itest_boot_chassis::Unjudged::new(),
    level: tairix_itest_boot_chassis::Level::Info,
    tree: tree::DTB_BLOB,
}

#[cfg(not(itest_aarch64))]
fn main() {}
