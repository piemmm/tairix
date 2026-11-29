//! The framebuffer-display vertical, on every port with a `ramfb` (Stage 4's
//! first display driver, `plans/DISPLAY.md` D4 and D6), over the production
//! boot: once it completes, a surface in the kernel image becomes the board's
//! scan-out through `ramfb`; the signed display driver is loaded through the
//! production load gate and driven through load, use, reload, use and unload,
//! each presented frame read back from the scan-out memory through a window
//! of its own; then the present right follows the live seat lease, and a
//! hot-attached display mints a seat of its own that its detach destroys.
//!
//! The surface and what is shown on it are host-tested; the run is
//! freestanding-only.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(any(freestanding, itest_wasm32), no_std)]
#![deny(missing_docs)]

extern crate alloc;

mod surface;
pub use surface::{frame, mode_info_block, register, FB_BYTES, HEIGHT, STRIDE, WIDTH};

#[cfg(freestanding)]
mod scenario;
#[cfg(freestanding)]
pub use scenario::{tree, Board, Shown, Step};
