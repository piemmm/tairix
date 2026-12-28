//! TAIRiX Bridge's machine mode (`plans/RISCOS-EMULATOR.md` §12): models of
//! an Archimedes's chips, built in tiers, for a single-tasking program that
//! drives them, each tier exact within a boundary declared register by
//! register and refusing loudly beyond it.
//!
//! Tier 1 models VIDC1's palette, border and cursor colour registers and
//! MEMC's video and cursor address generators, on the frame clock: a change
//! takes effect from the next frame, `Vinit` at the vertical sync where MEMC
//! loads it, and a colour or buffer register changed twice in one frame is
//! refused as a raster effect. IOC's IRQ A status and control register are
//! read, its timer 1, which RISC OS leaves to programs, keeps the session's
//! time, and what software looking for hardware reaches is found not fitted.
//! Every other register of the I/O space is refused by name, with the tier
//! that models it; so are the processor vectors' writes and physically
//! mapped RAM no part of RISC OS holds.
//!
//! The chips answer through the guest MMU's device range and share the one
//! palette with the VDU drivers: what a program writes to VIDC1 is what
//! `VDU 19` sets, and the drivers' own setting of a register stands over a
//! program's earlier one. A session not in machine mode gets the chips'
//! absence instead: timer 1, which every machine has alike and nothing else
//! uses, and nothing more, a privileged access to the chips' other addresses
//! stopping where the tables map nothing, a stack's guard page aside, so the
//! front end can run the program again in machine mode where that answers it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod boundary;
mod chips;
pub mod display;
mod ioc;
mod memc;
mod timer;
mod vidc;

pub use chips::{chips, refusal};
