//! The memory-pinning vertical (`plans/STRESSTEST.md` ST2), and its four-CPU
//! sibling.
//!
//! The parent role of `tests/integration/mem_pin_program` reaps `deny` (no
//! `CAP_MEM_PIN`: its pin is refused at the dispatcher gate, its unpin
//! answered) and `pin` (pinned under a lowered bound, an over-budget map is
//! refused and a within-budget one succeeds, and once unpinned the refused
//! map succeeds), then pins itself and spawns `child`, which inherits the
//! lowered limit but never the pin mark. The `ipc` role then blocks round
//! after round on a private production call endpoint a kernel thread serves,
//! checking its integer, FP, stack, control-flow and address-space state
//! across every return. On one CPU that is the control; on four, real
//! secondary dispatchers run the caller and the run repeatedly pauses the CPU
//! it was seen on, so another must steal and resume it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(itest_aarch64)]
mod migration;
#[cfg(any(test, itest_aarch64))]
mod progress;
#[cfg(freestanding)]
mod vertical;

#[cfg(itest_aarch64)]
pub use migration::MemPinMigration;
#[cfg(freestanding)]
pub use vertical::MemPin;
