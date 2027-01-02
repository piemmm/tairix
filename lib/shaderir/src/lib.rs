//! The shader IR every GPU back end lowers from, and the one front end that
//! lowers an admitted SPIR-V entry point into it (`plans/GPU.md` GP9.2).
//!
//! [`lower`](fn@lower) inlines an entry point's calls, lays its blocks out in
//! structured order, reads each instruction once into the IR's operation
//! families over virtual registers, roots every pointer and lays out each
//! access, and gives or carries the built-ins; an edge's phi copies stay one
//! parallel move. A back end's own choices — its instructions, registers and
//! schedule — start from the [`ir::Shader`] it answers.
//!
//! Lowering trusts the validator's verdict but never its own reading of it:
//! an invariant it finds broken refuses the module ([`Fault::Malformed`]),
//! and everything it builds is bounded by a fixed budget, a security bound
//! like the validator's own ([`Fault::Budget`]). Its time grows with what it
//! walks — every inlined instance's operands and the tables it spans,
//! however little a walk builds — and the budget bounds each.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod bounded;
pub mod ir;
mod lower;
mod prune;
mod settle;

pub use lower::{lower, Lanes, MAX_PROGRAM_INSTRUCTIONS};

/// Why a module was not lowered.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    /// A guarantee of the validator's found broken.
    Malformed,
    /// Past a fixed lowering bound.
    Budget,
    /// The memory lowering needs could not be had.
    OutOfMemory,
}
