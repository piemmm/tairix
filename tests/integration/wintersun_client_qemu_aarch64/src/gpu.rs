//! QEMU integration vertical (`plans/GPU.md` GP7.6): the [client
//! vertical](../main.rs) on a board whose only display is a Venus GPU, which
//! draws the game.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(not(itest_aarch64))]
fn main() {}
