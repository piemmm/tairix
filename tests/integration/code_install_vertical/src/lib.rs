//! The code-installation vertical (`plans/PCEMU.md` PC17; `plans/BROWSER.md`
//! BR26), on every port.
//!
//! The parent role of `tests/integration/code_install_program`, holding
//! `CAP_JIT_MAP_EXEC`, starts its workers through the production `spawn`,
//! sandboxed but for one, and drives `code_install` against them: functions a
//! compiler wrote run in the target, the compiler keeps none of the pages it
//! handed over, a compiler serves one target, an unsandboxed child takes no
//! part, and the target releases its code with `mem_unmap`.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::CodeInstall;
