//! The x86_64 ring-3 wild-fault vertical (`plans/OPEN-DEFECTS.md` D42, D86,
//! D87): a ring-3 exception the kernel cannot resolve costs the faulting task
//! and nothing else, and each kill's audit record describes the cause it
//! actually had.
//!
//! The parent role of `tests/integration/wild_fault_program` spawns and reaps
//! three roles, each killed by an exception raised on an instruction — a
//! fetch from a No-Execute page, an invalid opcode, a privileged opcode — so
//! none touched a data address. The production bring-up runs with NXE on,
//! the configuration in which an instruction fetch escapes a data-only
//! resolver gate. The vertical passes only on a parent exit of 0 and three
//! kills audited as instruction-side, and fails the moment a fault reaches
//! the kernel's own fatal report.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(itest_x86_64)]
mod vertical;
#[cfg(itest_x86_64)]
pub use vertical::WildFault;
