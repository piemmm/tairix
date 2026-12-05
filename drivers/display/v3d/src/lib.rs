//! The Raspberry Pi 4's GPU, the V3D 4.2 (`plans/GPU.md` GP9).
//!
//! [`qpu`] is the instruction set its shader processors run: every
//! instruction modelled as the hardware holds it, encoded and decoded totally,
//! and shown in the notation Mesa's V3D tools use. [`compile`] turns a lowered
//! compute shader into a [`program::Program`] of those instructions, which
//! [`admit`] checks whole before the driver runs it; [`service`] is the
//! compile sandbox the compiler runs in.

#![no_std]
// Each table of every variant is sized by the compiler's own count of them,
// so none can fall out of step with its enum.
#![feature(variant_count)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod admit;
pub mod compile;
#[cfg(feature = "test-support")]
pub mod model;
pub mod program;
pub mod qpu;
pub mod service;
