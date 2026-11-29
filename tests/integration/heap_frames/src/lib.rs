//! The production frame allocator over pages of a freestanding QEMU test
//! kernel's heap, for a kernel whose spawns, page tables or device tables draw
//! frames, and the map from those frames' physical addresses back to the heap,
//! for production's table source.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod pool;
#[cfg(freestanding)]
pub use pool::{heap_pool, HeapPool};

#[cfg(freestanding)]
use tairix_itest_port_kernel::{frame_phys, Frame};

/// A heap frame holding `BYTE` throughout, kept for the kernel's life, and its
/// physical address. Built in place: a page is too much to stage on the stack
/// a vertical runs on.
#[cfg(freestanding)]
#[must_use]
pub fn heap_frame<const BYTE: u8>() -> (&'static mut Frame, u64) {
    let mut frame = alloc::boxed::Box::<Frame>::new_uninit();
    *frame = const { core::mem::MaybeUninit::new(Frame([BYTE; 4096])) };
    // SAFETY: the assignment above wrote the whole frame.
    let frame = alloc::boxed::Box::leak(unsafe { frame.assume_init() });
    let phys = frame_phys(core::ptr::from_mut(frame).addr() as u64);
    (frame, phys)
}
