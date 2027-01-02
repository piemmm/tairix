//! QEMU integration vertical (`plans/WINTERSUN.md` WS23): launch `WinterSun`
//! on its reference scene from a terminal and read its window back in every
//! size state. A program exiting nonzero once the game has loaded fails it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(not(itest_aarch64))]
fn main() {}
