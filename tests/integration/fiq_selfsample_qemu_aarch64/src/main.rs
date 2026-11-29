//! WATCHDOG.md B3 QEMU integration test (`plans/OPEN-DEFECTS.md` D13) on a
//! GICv2 `virt` board: the debug image's FIQ watchdog self-sample fires
//! through a `DAIF.I`-masked kernel spin, which no maskable interrupt can
//! reach, and names the spin's PC live.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

/// The default `virt` board's tree: a GICv2.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
