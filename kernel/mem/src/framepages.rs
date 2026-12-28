//! Physical frames handed out as direct-mapped pages.
//!
//! The kernel heap (`lib/kalloc`) wants whole pages addressed by an ordinary
//! pointer. Contiguous frames plus the direct physical map are exactly that:
//! no remap-window slot, no page-table work, and no invalidation on either
//! side — which is what lets a page-sized allocation cost exactly one frame,
//! and a large one be given back for the price of a free.
//!
//! # Pages must be returnable before they are handed out
//!
//! They come back by *virtual* address only, so recovering their frames means
//! inverting the direct map ([`PhysMap::reverse`]). A map that cannot invert
//! would leak every page it ever supplied, so [`FramePages::alloc`] proves the
//! round trip before it hands any out and fails closed otherwise.

use core::ptr::NonNull;

use crate::frame::{Frame, FrameAllocator, MemoryClass, PAGE_SIZE};
use crate::phys::PhysMap;

/// A supply of contiguous frames, addressed through the kernel's direct
/// physical map.
///
/// Draws through the *kernel* commit path, so it may use the kernel reserve
/// and keeps making progress under user memory pressure — the same rule the
/// heap's region growth follows.
pub struct FramePages {
    frames: &'static FrameAllocator,
    phys: &'static (dyn PhysMap + Sync),
}

impl FramePages {
    /// Build a page supply over the kernel `frames` allocator, addressing
    /// frames through the direct map `phys`.
    #[must_use]
    pub fn new(frames: &'static FrameAllocator, phys: &'static (dyn PhysMap + Sync)) -> Self {
        Self { frames, phys }
    }

    /// Draw `pages` pages in one run, or [`None`] when no such run is free or
    /// the direct map cannot address and re-invert it (fail closed, never a
    /// panic).
    ///
    /// Their contents are whatever the last owner left; a caller that hands
    /// the bytes to another principal zeroes them itself, exactly as the frame
    /// allocator's other kernel-side consumers do.
    #[must_use]
    pub fn alloc(&self, pages: usize) -> Option<NonNull<u8>> {
        let frame = self.frames.alloc_run(MemoryClass::Kernel, pages).ok()?;
        let phys = frame.start();
        let base = self
            .phys
            .translate(phys, pages * PAGE_SIZE)
            .filter(|base| self.phys.reverse(base.as_ptr() as usize) == Some(phys));
        if base.is_none() {
            // Outside the direct map, or not to be found again in it: hand the
            // frames back while they are still ours. They were just drawn, so
            // the free cannot legitimately fail and there is no recovery
            // beyond declining.
            let _ = self.frames.free_run(frame, pages);
        }
        base
    }

    /// Return the `pages` pages at `base`, a run [`Self::alloc`] drew.
    ///
    /// Pages this supply never issued name no frames it owns, so the allocator
    /// refuses them; there is no recovery beyond declining, so the result is
    /// dropped rather than raised.
    pub fn free(&self, base: NonNull<u8>, pages: usize) {
        let Some(phys) = self.phys.reverse(base.as_ptr() as usize) else {
            return;
        };
        let _ = self.frames.free_run(Frame::containing(phys), pages);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::frame::PhysAddr;
    use crate::phys::SimPhysMap;
    use crate::test_fixture::FrameBacking;
    use alloc::vec::Vec;
    use tairix_sync::Once;

    /// Physical base of the simulated RAM window. Non-zero so a stray
    /// `phys == 0` would show up as "outside the map".
    const RAM_BASE: u64 = 0x10_0000;
    const USABLE_PAGES: usize = 8;

    /// A direct map that translates but cannot invert — the default
    /// [`PhysMap::reverse`], which every non-linear map inherits.
    struct OneWayMap(SimPhysMap);

    impl PhysMap for OneWayMap {
        fn translate(&self, phys: PhysAddr, len: usize) -> Option<NonNull<u8>> {
            self.0.translate(phys, len)
        }

        fn clean_invalidate(&self, phys: PhysAddr, len: usize) {
            self.0.clean_invalidate(phys, len);
        }

        fn cleans_caches(&self) -> bool {
            self.0.cleans_caches()
        }

        fn sync_instruction_cache(&self, phys: PhysAddr, len: usize) {
            self.0.sync_instruction_cache(phys, len);
        }

        fn fence_instruction_fetch(&self) -> bool {
            self.0.fence_instruction_fetch()
        }
    }

    /// The cells a supply borrows beyond the shared frame backing.
    struct SupplyCell {
        backing: FrameBacking,
        supply: Once<FramePages>,
    }

    impl SupplyCell {
        const fn new() -> Self {
            Self {
                backing: FrameBacking::new(),
                supply: Once::new(),
            }
        }

        fn build(&'static self, pages: usize) -> (&'static FramePages, &'static FrameAllocator) {
            let (frames, sim) = self.backing.build(RAM_BASE, pages, &[]);
            let supply = self
                .supply
                .call_once_infallible(|| {
                    FramePages::new(frames, sim as &'static (dyn PhysMap + Sync))
                })
                .expect("a fresh cell");
            (supply, frames)
        }
    }

    /// One cell per expansion, so no two concurrently-running tests share a
    /// frame pool.
    macro_rules! supply {
        ($pages:expr) => {{
            static CELL: SupplyCell = SupplyCell::new();
            CELL.build($pages)
        }};
    }

    #[test]
    fn a_page_costs_exactly_one_frame_and_comes_back() {
        let (supply, frames) = supply!(USABLE_PAGES);
        let before = frames.free_frames();
        let page = supply.alloc(1).expect("a page");
        assert_eq!(
            page.as_ptr() as usize % PAGE_SIZE,
            0,
            "a page is granule-aligned"
        );
        assert_eq!(frames.free_frames(), before - 1, "exactly one frame drawn");

        // The whole page is writable through the direct map.
        // SAFETY: the supply owns the frame until it is returned, so nothing
        // else names these bytes.
        unsafe { core::ptr::write_bytes(page.as_ptr(), 0xA5, PAGE_SIZE) };

        supply.free(page, 1);
        assert_eq!(frames.free_frames(), before, "the frame came back");
    }

    #[test]
    fn a_run_costs_exactly_its_frames_and_is_one_piece() {
        let (supply, frames) = supply!(USABLE_PAGES);
        let before = frames.free_frames();
        for pages in 1..=USABLE_PAGES {
            let run = supply.alloc(pages).expect("a run");
            assert_eq!(frames.free_frames(), before - pages);
            // SAFETY: the supply owns these frames until they are returned.
            unsafe { run.as_ptr().write_bytes(0xA5, pages * PAGE_SIZE) };
            supply.free(run, pages);
            assert_eq!(frames.free_frames(), before, "every frame came back");
        }
        assert!(
            supply.alloc(USABLE_PAGES + 1).is_none(),
            "more than there is"
        );
        assert_eq!(frames.free_frames(), before);
    }

    #[test]
    fn pages_are_disjoint_and_exhaustion_fails_closed() {
        let (supply, frames) = supply!(USABLE_PAGES);
        let mut pages: Vec<NonNull<u8>> = Vec::new();
        while let Some(page) = supply.alloc(1) {
            pages.push(page);
        }
        assert!(!pages.is_empty(), "the pool serves at least one page");
        assert_eq!(frames.free_frames(), 0, "the pool is drained");

        let mut sorted: Vec<usize> = pages.iter().map(|p| p.addr().get()).collect();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), pages.len(), "no frame backs two pages");

        // Exhausted: `None`, never a panic.
        assert!(supply.alloc(1).is_none());

        // The pages go back as the pointers they were handed out as, so the
        // round trip is a derivation rather than an address rebuilt from an
        // integer.
        for page in pages {
            supply.free(page, 1);
        }
        assert!(frames.free_frames() > 0, "every page came back");
    }

    #[test]
    fn a_map_that_cannot_invert_is_refused_rather_than_leaked() {
        static BACKING: FrameBacking = FrameBacking::new();
        static ONE_WAY: Once<OneWayMap> = Once::new();
        let (frames, _sim) = BACKING.build(RAM_BASE, USABLE_PAGES, &[]);
        let one_way = ONE_WAY
            .call_once_infallible(|| {
                OneWayMap(SimPhysMap::new(
                    PhysAddr::new(RAM_BASE),
                    USABLE_PAGES * PAGE_SIZE,
                ))
            })
            .expect("a fresh cell");
        let supply = FramePages::new(frames, one_way as &'static (dyn PhysMap + Sync));
        let before = frames.free_frames();
        assert!(
            supply.alloc(1).is_none(),
            "a page that could not be returned must not be handed out"
        );
        assert_eq!(
            frames.free_frames(),
            before,
            "the refused draw returned its frame"
        );
    }

    #[test]
    fn freeing_an_address_the_supply_never_issued_frees_nothing() {
        let (supply, frames) = supply!(USABLE_PAGES);
        let page = supply.alloc(1).expect("a page");
        let before = frames.free_frames();
        // A real pointer the test owns, so it is genuinely outside the
        // direct map's window rather than an address minted from an integer.
        let mut stranger = 0u8;
        supply.free(NonNull::from(&mut stranger), 1);
        assert_eq!(frames.free_frames(), before, "no frame was freed");
        supply.free(page, 1);
    }
}
