//! The mmio vertical (`plans/PI.md` 5d-0-ii): a driver admitted for a
//! discovered node reaches exactly the resources the node requested, through
//! the production grant, `mmio_map` and `dma_alloc` paths and the DMA
//! quarantine, on each board that carries a virtio-MMIO transport.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{Board, MmioMap, VirtAarch64, VirtRiscv64};
