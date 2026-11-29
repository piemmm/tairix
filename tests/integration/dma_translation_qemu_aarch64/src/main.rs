//! The IOM15 vertical behind an `SMMUv3` offering both stages, of which the
//! kernel takes stage 2.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(itest_aarch64)]
use tairix_itest_translation_witness::{Faults, Interrupts, Registers, Run, Stage, Tables};

/// The unit walks the stage the kernel takes of one offering both; the
/// board's interrupts arrive on the GICv2's wired lines.
#[cfg(itest_aarch64)]
const RUN: Run = Run {
    interrupts: Interrupts::Wired,
    tables: Tables::Walked(Stage::Second),
    faults: Faults::Served,
    registers: Registers::Unjudged,
};

/// The tree of the board this binary boots.
#[cfg(itest_aarch64)]
mod tree {
    include!(concat!(env!("OUT_DIR"), "/stage2_tree.rs"));
}

#[cfg(not(itest_aarch64))]
fn main() {}
