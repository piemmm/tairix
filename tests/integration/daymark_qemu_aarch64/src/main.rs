//! QEMU integration vertical (`plans/GPU.md` GP12): launch Daymark from a terminal on a board
//! whose display is a Venus GPU, and read its window back in two size states. A program
//! exiting nonzero once the demo has loaded fails it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(not(itest_aarch64))]
fn main() {}
