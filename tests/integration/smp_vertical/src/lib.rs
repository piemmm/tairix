//! The SMP verticals (`plans/WIRING.md` W6, W14), on the port alone. Every
//! secondary CPU a board declares is started through the Arch HAL's
//! `SecondaryBringup`, and then:
//!
//! * each takes its own timer interrupt, and the IPI the boot CPU raises at it
//!   through the HAL lands on it and on no other CPU;
//! * a cross-CPU TLB shootdown completes from a target taking interrupts, from
//!   a target spinning masked for a lock its initiator holds, and between two
//!   masked initiators shooting at each other, as the HAL requires whatever
//!   the callers' interrupt state.
//!
//! Each port's board bring-up lives here once, for every vertical that starts
//! secondaries, the x86_64 scheduler stress among them.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod board;
#[cfg(freestanding)]
pub use board::{idle, Board, MOST_CPUS};

#[cfg(freestanding)]
mod step;
#[cfg(freestanding)]
pub use step::{Refusal, Step};

#[cfg(any(itest_aarch64, itest_riscv64))]
mod interrupts;
#[cfg(freestanding)]
mod tlb;

#[cfg(itest_aarch64)]
mod port_aarch64;
#[cfg(itest_aarch64)]
pub use port_aarch64::{ipi, shootdown};

#[cfg(itest_riscv64)]
mod port_riscv64;
#[cfg(itest_riscv64)]
pub use port_riscv64::{ipi, shootdown};

#[cfg(itest_x86_64)]
mod port_x86_64;
#[cfg(itest_x86_64)]
pub use port_x86_64::{board, join, shootdown, Ap};
