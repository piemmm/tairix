//! `plans/PI.md` P6c-2 QEMU integration test: the production aarch64 boot on
//! a four-CPU GICv2 `virt` board, on the baseline model, which lacks PAN. The
//! boot completes with the framebuffer console active and every secondary
//! online, its heap grows, its fatal-fault slot is filled, and it records at
//! Warn that no core holds PAN.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

/// Whether every core is held to PAN: the baseline model lacks it.
#[cfg(itest_aarch64)]
const PAN_HELD: bool = false;

/// The GICv2 `virt` board's tree, on the baseline model.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
