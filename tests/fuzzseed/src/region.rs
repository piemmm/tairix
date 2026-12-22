//! A region two threads each bind their own view over, as two processes map
//! one `shm` object: the host stand-in for the two sides of a shared-memory
//! ring, which run concurrently in different address spaces.

/// A leaked, zeroed, aligned region shared by two threads.
pub struct SharedRegion {
    base: *mut u8,
    len: usize,
}

// SAFETY: the pointer addresses a leaked allocation that outlives every
// thread, and the only concurrent access to it goes through the atomics of
// the ring bound over each view and the bytes those atomics guard, which is
// the discipline the tests using it check.
unsafe impl Send for SharedRegion {}
// SAFETY: as for `Send`: every concurrent access is mediated by the ring's
// release/acquire counters.
unsafe impl Sync for SharedRegion {}

impl SharedRegion {
    /// Share `region`, leaked for the rest of the run, since both threads
    /// hold views of it until the process ends, and cut by its ring's own
    /// module to the alignment its counters need.
    #[must_use]
    pub fn over(region: &'static mut [u8]) -> Self {
        Self {
            base: region.as_mut_ptr(),
            len: region.len(),
        }
    }

    /// One side's view of the region.
    ///
    /// # Safety
    ///
    /// The caller uses the view only through a ring bound over it, and only
    /// as that ring's single producer or its single consumer: the two roles
    /// its atomics synchronise. Two views alias, as two processes' mappings
    /// of one region do.
    #[must_use]
    pub unsafe fn view(&self) -> &'static mut [u8] {
        // SAFETY: `base` addresses `len` initialised bytes of an allocation
        // leaked for the rest of the process, so `'static` is sound; the
        // aliasing is the cross-process situation under test, confined to one
        // ring role per view by the contract above.
        unsafe { core::slice::from_raw_parts_mut(self.base, self.len) }
    }
}
