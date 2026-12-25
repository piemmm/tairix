//! `plans/FIX-KHEAP.md` page supply on the aarch64 `virt` board: the kernel
//! heap serves a page-sized allocation out of exactly one frame and a larger
//! one out of exactly the frames that hold it, addressed through the live
//! direct map, and gives them back. Host tests prove the
//! bookkeeping over a simulated map; only a real frame allocator and MMU show
//! a mistranslated or non-invertible direct map stranding every page.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
extern crate alloc;

#[cfg(itest_aarch64)]
mod kernel {
    use core::alloc::{GlobalAlloc, Layout};
    use core::ptr::NonNull;

    use alloc::boxed::Box;

    use tairix_abi::{PAGE_SHIFT, PAGE_SIZE};
    use tairix_arch_aarch64::paging;
    use tairix_itest_port_kernel::{fail_with, frame_phys, note, pass, Boot};
    use tairix_kalloc::{Arena, HeapSource};
    use tairix_kernel::aarch64::spawn_producer::SPAWN_TABLE_PHYSMAP;
    use tairix_kernel_core::forever;
    use tairix_kernel_mem::{
        BootMemoryMap, FrameAllocator, FramePages, MemoryRegion, PhysAddr, RegionKind,
    };
    use tairix_log::{Field, FieldValue};

    /// The heap's bootstrap region, in bytes: what the slab carves pages from
    /// before a supply is installed.
    const HEAP_BYTES: usize = 2 * 1024 * 1024;

    /// Frames the physical pool holds: plenty for a few slab pages per class.
    const POOL_PAGES: usize = 256;

    /// The physical pool, in bytes.
    const POOL_BYTES: usize = PAGE_SIZE * POOL_PAGES;

    tairix_itest_finisher::failure_table! {
        /// Why the slab-tier vertical failed.
        enum Step {
            /// A check failed; the `check` field names it.
            Check = 2 => "a slab-tier check failed",
        }
    }

    // Defines `HEAP` and `ALLOCATOR`, the allocator under test, registered as
    // every image registers it.
    tairix_itest_port_kernel::heap!(HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// The pool the frame allocator is built over.
    static FRAME_POOL: Arena<POOL_BYTES> = Arena::ZERO;

    /// A source of contiguous frames only, the shape of a port with a direct
    /// map and no remap window.
    struct DirectSource {
        /// The production page supply.
        pages: FramePages,
    }

    impl HeapSource for DirectSource {
        fn alloc_pages(&self, pages: usize) -> Option<NonNull<u8>> {
            self.pages.alloc(pages)
        }

        fn free_pages(&self, base: NonNull<u8>, pages: usize) {
            self.pages.free(base, pages);
        }
    }

    /// Run every slab-tier check, in the order a boot meets them.
    fn main(_boot: Boot) -> ! {
        note("proving one frame per page-sized allocation");
        early();
        let frames = supply();
        pages(frames);
        classes();
        runs(frames);
        pass("one frame per page, reused and returned")
    }

    /// With no supply installed the slab carves its pages from the bootstrap
    /// region, so the kernel has a heap from its first allocation.
    fn early() {
        let small = layout(64);
        let early = allocate(small, "an allocation before any page supply");
        check(
            in_heap(early),
            "an early page must come from the bootstrap region",
        );
        // SAFETY: `early` came from this allocator with this layout.
        unsafe { ALLOCATOR.dealloc(early, small) };
    }

    /// Build the frame allocator over the pool and install the production page
    /// supply over the direct map, both kept for the kernel's life as a boot's
    /// are.
    fn supply() -> &'static FrameAllocator {
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new(pool_phys()),
            length: POOL_BYTES as u64,
        });
        let Ok(frames) = FrameAllocator::new(&map) else {
            refuse("a frame allocator over the pool")
        };
        let frames: &'static FrameAllocator = forever(Box::new(frames));
        check(frames.free_frames() > 0, "the pool holds usable frames");
        let source: &'static DirectSource = forever(Box::new(DirectSource {
            pages: FramePages::new(frames, &SPAWN_TABLE_PHYSMAP),
        }));
        ALLOCATOR.install_source(source);
        frames
    }

    /// A page-sized allocation costs exactly one frame, has no header, comes
    /// from the pool and is writable end to end through the live direct map;
    /// a drained page is kept back once, and an idle class holds one page.
    fn pages(frames: &FrameAllocator) {
        let page_layout = layout(PAGE_SIZE);
        let pool_base = paging::physmap_virt(pool_phys());
        let before = frames.free_frames();
        let held = |taken: usize| before.checked_sub(taken) == Some(frames.free_frames());

        let page = allocate(page_layout, "a page-sized allocation");
        check(
            held(1),
            "a page-sized allocation must cost exactly one frame",
        );
        check(
            page.addr().is_multiple_of(PAGE_SIZE),
            "a page-sized object starts at a page boundary, so it has no header",
        );
        check(
            (page.addr() as u64).wrapping_sub(pool_base) < POOL_BYTES as u64,
            "the page must come from the frame pool, not the bootstrap region",
        );
        scribble(page, PAGE_SIZE, 0x5A, "the page is not writable end to end");

        // SAFETY: `page` came from this allocator with this layout.
        unsafe { ALLOCATOR.dealloc(page, page_layout) };
        check(
            held(1),
            "the drained page is kept back, so its frame is still held",
        );
        let again = allocate(page_layout, "a reallocation of the retained page");
        check(
            again == page,
            "the retained page must serve the next request",
        );
        check(
            held(1),
            "reusing the retained page must not draw another frame",
        );

        let second = allocate(page_layout, "a second page-sized allocation");
        check(held(2), "a second live page costs a second frame");
        check(second != again, "two live pages must be distinct");
        // SAFETY: both came from this allocator with this layout.
        unsafe {
            ALLOCATOR.dealloc(second, page_layout);
            ALLOCATOR.dealloc(again, page_layout);
        }
        check(held(1), "an idle class keeps one page and returns the rest");
    }

    /// Every width up to the granule round-trips, aligned as it asked, a freed
    /// object is handed straight back out, and a page-aligned request lands
    /// on a page boundary.
    fn classes() {
        for shift in 0..=PAGE_SHIFT {
            let class = layout(1 << shift);
            let first = allocate(class, "a size-class allocation");
            check(
                first.addr().is_multiple_of(class.align()),
                "an allocation honours its requested alignment",
            );
            scribble(
                first,
                class.size(),
                0xC3,
                "a size-class object is not writable",
            );
            // SAFETY: `first` came from this allocator with `class`.
            unsafe { ALLOCATOR.dealloc(first, class) };
            let again = allocate(class, "a size-class reallocation");
            check(again == first, "a freed object must be handed back out");
            // SAFETY: `again` came from this allocator with `class`.
            unsafe { ALLOCATOR.dealloc(again, class) };
        }
        let aligned = Layout::from_size_align(PAGE_SIZE, PAGE_SIZE)
            .unwrap_or_else(|_| refuse("a page-aligned layout"));
        let page = allocate(aligned, "a page-aligned allocation");
        check(
            page.addr().is_multiple_of(PAGE_SIZE),
            "a page-aligned request lands on a page boundary",
        );
        // SAFETY: `page` came from this allocator with `aligned`.
        unsafe { ALLOCATOR.dealloc(page, aligned) };
    }

    /// Past a page a request takes exactly the frames that hold it out of the
    /// pool, one piece and writable end to end, and gives them all back the
    /// moment it is freed.
    fn runs(frames: &FrameAllocator) {
        for pages in [2, 4, 7] {
            let before = frames.free_frames();
            let run = layout((pages - 1) * PAGE_SIZE + 1);
            let block = allocate(run, "an allocation past a page");
            check(
                before.checked_sub(pages) == Some(frames.free_frames()),
                "an allocation past a page must cost exactly the frames that hold it",
            );
            check(
                !in_heap(block),
                "it must come from the frame pool, not the bootstrap region",
            );
            scribble(
                block,
                pages * PAGE_SIZE,
                0x3C,
                "the run is not writable end to end",
            );
            // SAFETY: `block` came from this allocator with `run`.
            unsafe { ALLOCATOR.dealloc(block, run) };
            check(
                frames.free_frames() == before,
                "a freed run must give every frame back at once",
            );
        }
    }

    /// Where the pool lies in physical memory.
    fn pool_phys() -> u64 {
        frame_phys(FRAME_POOL.as_mut_ptr().addr() as u64)
    }

    /// Whether `ptr` lies in the heap's bootstrap region.
    fn in_heap(ptr: *mut u8) -> bool {
        ptr.addr().wrapping_sub(HEAP.as_mut_ptr().addr()) < HEAP_BYTES
    }

    /// Fail the run at `check`.
    fn refuse(check: &str) -> ! {
        fail_with(
            Step::Check,
            Field {
                key: "check",
                value: FieldValue::Str(check),
            },
        )
    }

    /// Fail the run at `what` unless `holds`.
    fn check(holds: bool, what: &str) {
        if !holds {
            refuse(what);
        }
    }

    /// `size` bytes, word-aligned.
    fn layout(size: usize) -> Layout {
        Layout::from_size_align(size, 8).unwrap_or_else(|_| refuse("a layout"))
    }

    /// Allocate `layout` from the heap under test, failing the run on null.
    fn allocate(layout: Layout, what: &str) -> *mut u8 {
        // SAFETY: every layout here has a non-zero size.
        let ptr = unsafe { ALLOCATOR.alloc(layout) };
        if ptr.is_null() {
            refuse(what);
        }
        ptr
    }

    /// Write `byte` over the `len` bytes at `ptr` and read every one back.
    fn scribble(ptr: *mut u8, len: usize, byte: u8, what: &str) {
        for i in 0..len {
            // SAFETY: `ptr` owns `len` writable bytes per the allocation
            // contract.
            unsafe { ptr.add(i).write_volatile(byte) };
        }
        for i in 0..len {
            // SAFETY: as above; the bytes were just written.
            if unsafe { ptr.add(i).read_volatile() } != byte {
                refuse(what);
            }
        }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
