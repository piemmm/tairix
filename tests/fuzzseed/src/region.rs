//! A region two threads each bind their own view over, as two processes map
//! one `shm` object: the host stand-in for the two sides of a shared-memory
//! ring, which run concurrently in different address spaces.

use core::ptr::NonNull;
use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};

use tairix_abi::driver::shared::SharedBytes;

/// Alignment of every region: a page, as an `shm` mapping has, which every
/// ring's header counters fit.
const PAGE: usize = 4096;

/// A zeroed, page-aligned region two threads share, freed with the last
/// handle on it.
pub struct SharedRegion {
    base: NonNull<u8>,
    layout: Layout,
}

// SAFETY: the region is reached only through the views `view` hands out,
// whose contract keeps them apart and none of which outlives its borrow.
unsafe impl Send for SharedRegion {}
// SAFETY: as for `Send`.
unsafe impl Sync for SharedRegion {}

impl SharedRegion {
    /// A zeroed region of `len` bytes.
    ///
    /// # Panics
    ///
    /// When `len` is zero, or too large for a layout to describe.
    #[must_use]
    pub fn zeroed(len: usize) -> Self {
        assert!(len > 0, "a region holds at least one byte");
        let layout = Layout::from_size_align(len, PAGE).expect("a region's layout");
        // SAFETY: the layout's size is not zero.
        let Some(base) = NonNull::new(unsafe { alloc_zeroed(layout) }) else {
            handle_alloc_error(layout)
        };
        Self { base, layout }
    }

    /// One side's view of the region.
    ///
    /// # Safety
    ///
    /// The caller binds the view only as one role of each ring over it — that
    /// ring's single producer or its single consumer — and no other view takes
    /// the same role.
    #[must_use]
    pub unsafe fn view(&self) -> SharedBytes<'_> {
        // SAFETY: the bytes are initialised and stay allocated while `self` is
        // borrowed, and the caller's contract confines each view's accesses to
        // the protocol of the rings bound over it.
        unsafe { SharedBytes::from_raw(self.base, self.layout.size()) }
    }
}

impl Drop for SharedRegion {
    fn drop(&mut self) {
        // SAFETY: allocated by `zeroed` with this layout, and every view
        // borrowed `self`, so none is left to reach it.
        unsafe { dealloc(self.base.as_ptr(), self.layout) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi::driver::net_ring::{FrameRing, RingGeometry};

    #[test]
    fn a_frame_pushed_through_one_view_is_taken_through_the_other() {
        let capacity = RingGeometry::MIN_SLOT_CAPACITY;
        let ring_len = RingGeometry::new(2, 2, capacity, capacity, 1)
            .expect("geometry")
            .rx_ring_len();
        let region = SharedRegion::zeroed(ring_len);
        assert_eq!(region.base.as_ptr().addr() % PAGE, 0);
        // SAFETY: the two views take the ring's two roles, one each.
        let (producer, consumer) = unsafe { (region.view(), region.view()) };
        let mut tx = FrameRing::bind(producer, 2, capacity).expect("producer");
        let mut rx = FrameRing::bind(consumer, 2, capacity).expect("consumer");
        tx.push(7, &[0x5A; 60]).expect("room");
        let mut out = [0u8; 64];
        assert_eq!(rx.pop(7, &mut out), Ok(Some(60)));
        assert_eq!(out[..60], [0x5A; 60]);
    }
}
