//! The Raspberry Pi 4's GPU, the V3D 4.2 (`plans/GPU.md` GP9).
//!
//! [`qpu`] is the instruction set its shader processors run: every
//! instruction modelled as the hardware holds it, encoded and decoded totally,
//! and shown in the notation Mesa's V3D tools use.

#![no_std]
// Each table of every variant is sized by the compiler's own count of them,
// so none can fall out of step with its enum.
#![feature(variant_count)]
#![forbid(unsafe_code)]

pub mod qpu;
