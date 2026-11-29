//! The floating-point isolation vertical (`plans/OPEN-DEFECTS.md`
//! D37/D359/D360/D362), on every port:
//!
//! * two probes fill the whole floating-point register file, and its control
//!   register, with different patterns and timeshare one CPU across their
//!   yields; each fails unless every register comes back as it left it;
//! * at each yield the kernel does floating point while the probe's hostile
//!   control register (round toward zero, an exception unmasked) is live, and
//!   must round to nearest and take no exception;
//! * the entry-hygiene program fails if first entry to user mode left any
//!   kernel register value behind;
//! * on riscv64, which retries a task's first illegal instruction with a
//!   zeroed file, a probe running a genuinely illegal one must still be ended;
//! * on x86_64, a CPU reporting no `CPUID` leaf 0xD must be saved with
//!   FXSAVE64, and a second binary runs on a model whose basic leaves stop at
//!   2.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::Fp;
#[cfg(itest_x86_64)]
pub use vertical::FpCappedCpuid;
