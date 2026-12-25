//! Growable kernel heap wiring.
//!
//! The kernel `#[global_allocator]` is a [`tairix_kalloc::FreeListAllocator`]
//! living in the bin crate over a small `.bss` bootstrap region. That
//! bootstrap covers early boot, before a physical frame allocator exists;
//! once one does, the boot path installs a source here so the heap draws
//! fresh memory on demand and hands it back — the growable-capacity
//! discipline the charter requires of every resource ceiling, replacing the
//! former fixed slab that a busy kernel could exhaust into an
//! allocation-failure panic.
//!
//! One source feeds every tier of the allocator, in whole pages.
//!
//! The bin's allocator reaches the kernel core as a *handover value*, not
//! through a registry: every bin hands its `#[global_allocator]` to `boot`,
//! which carries it in [`crate::BootInfo`], and
//! [`install_frame_heap_source`] wires the frame-backed source into that
//! heap once the frame allocator, the arch direct physical map, and the
//! port's kernel remap window all exist and are `'static`. The compiler
//! therefore enforces the wiring: a bin cannot boot without naming its
//! heap, so no binary can silently run with an ungrowable one.
//!
//! The lock's interrupt-safety travels differently, and deliberately so: it
//! is installed straight into `tairix_kalloc` by the port's boot entry, so
//! it covers every heap in the binary rather than only the one the handover
//! names.
//!
//! # How pages are supplied
//!
//! A run is drawn as the **exact** page count asked for, and as contiguous
//! frames wherever the pool has them, addressed through the direct map
//! ([`tairix_kernel_mem::FramePages`]): no window slot, no page-table work,
//! and no invalidation on either side, so a run costs what its frames cost and
//! goes back for the price of a free.
//!
//! A run no contiguous block holds — a fragmented pool, or one longer than
//! `MAX_ORDER` — is **assembled** from as many `<= MAX_ORDER` physical chunks
//! as the pool can offer, mapped into one virtually-contiguous run of the
//! port's kernel remap window ([`tairix_kernel_mem::KernelVirtMap`]). So a
//! draw succeeds whenever the *total* free frame count suffices, in any
//! physical layout, and the largest allocation is bounded by RAM rather than
//! by the buddy allocator's contiguity order.
//!
//! Both draw through the frame allocator's **kernel** commit path, so they may
//! use the kernel reserve and keep making progress under user memory
//! pressure. Window pages are mapped read/write and never executable.
//!
//! # No re-entry into the heap being grown
//!
//! Every path here runs under the global heap's own non-reentrant lock, so
//! it must allocate nothing from that heap: no `Vec` of chunks, no boxed
//! side table of what was mapped. The page tables are the record —
//! [`tairix_kalloc::HeapSource::free_pages`] recovers each frame by walking
//! them — and the address-space bookkeeping keeps its own state in frames
//! drawn from the frame allocator ([`tairix_kernel_mem::SlotWindow`]),
//! which is heap-independent by construction.
//!
//! A port that reserves no remap window simply leaves the heap capped at
//! its bootstrap region (fail closed, never a panic).

use alloc::boxed::Box;
use core::ptr::NonNull;

use tairix_kalloc::{FreeListAllocator, HeapSource};
use tairix_kernel_mem::{
    back_run, release_run, FrameAllocator, FramePages, KernelVirtMap, PhysMap, SlotWindow,
};
use tairix_sync::SpinLock;

/// The production kernel-heap source: contiguous frames through the direct
/// map, and scattered ones assembled in the port's kernel remap window where
/// there are none contiguous.
struct FrameHeapSource {
    frames: &'static FrameAllocator,
    kvmap: &'static dyn KernelVirtMap,
    /// The contiguous runs' supply.
    pages: FramePages,
    /// Which runs of the window are handed out. Locked rather than borrowed
    /// because the heap drives the source through a shared reference; the
    /// only caller already holds the global heap lock, whose hold masks this
    /// CPU's interrupts, so no interrupt service routine can reenter and the
    /// critical section is uncontended by construction. It is always taken
    /// *before* the remap map's own lock, whether assembling or dismantling,
    /// so the two can never be acquired in opposing order.
    slots: SpinLock<SlotWindow>,
}

impl HeapSource for FrameHeapSource {
    fn alloc_pages(&self, pages: usize) -> Option<NonNull<u8>> {
        self.pages.alloc(pages).or_else(|| self.assemble(pages))
    }

    fn free_pages(&self, base: NonNull<u8>, pages: usize) {
        match self.kvmap.window().page_index(base.addr().get() as u64) {
            Some(slot) => self.dismantle(slot, base, pages),
            None => self.pages.free(base, pages),
        }
    }
}

impl FrameHeapSource {
    /// `pages` pages from whatever frames there are, as one run of the window.
    fn assemble(&self, pages: usize) -> Option<NonNull<u8>> {
        let mut slots = self.slots.lock();
        let slot = slots.allocate(pages).ok()?;
        let Some(run) = self.kvmap.window().page_ptr(slot) else {
            let _ = slots.release(slot, pages);
            return None;
        };
        // The address the page tables take is read back off the pointer the
        // run is handed out as, so the mapped run and the run the heap writes
        // through cannot drift apart.
        let base = run.addr().get() as u64;
        if !back_run(self.kvmap, self.frames, base, pages) {
            // Fail closed leaking nothing: hand back every chunk that did
            // land and release the address space.
            release_run(self.kvmap, self.frames, base, pages);
            let _ = slots.release(slot, pages);
            return None;
        }
        Some(run)
    }

    /// Take apart the run of `pages` pages [`Self::assemble`] made at `base`,
    /// window page `slot`.
    fn dismantle(&self, slot: usize, base: NonNull<u8>, pages: usize) {
        let mut slots = self.slots.lock();
        // Release first: it accepts only an exact live run, so a mismatched
        // one is refused *before* anything is unmapped or freed. The lock is
        // held across the teardown, so the released address space cannot be
        // re-handed out while its pages are still mapped.
        if slots.release(slot, pages).is_err() {
            return;
        }
        release_run(self.kvmap, self.frames, base.addr().get() as u64, pages);
    }
}

/// Wire the frame-backed source into `heap` — the binary's
/// `#[global_allocator]`, carried here from the bin through
/// [`crate::BootInfo`] — so it can grow past its bootstrap region.
///
/// Called once from the boot path after the frame allocator, the arch direct
/// physical map, and the port's kernel remap window all exist and are
/// `'static`. `physmap` backs the address-space bookkeeping's own
/// heap-independent record storage; `kvmap` is where scattered runs are
/// assembled. `window_pages` is the heap's share of the window — its low
/// pages, the kthread stack tier holding the rest
/// (`crate::kstack::install_kernel_stacks`) — so the two can never hand out
/// the same address.
///
/// Returns whether the source was installed: a window whose bookkeeping
/// cannot be sized leaves the heap on its bootstrap region, fail closed.
#[must_use]
pub fn install_frame_heap_source(
    heap: &'static FreeListAllocator,
    frames: &'static FrameAllocator,
    physmap: &'static (dyn PhysMap + Sync),
    kvmap: &'static dyn KernelVirtMap,
    window_pages: usize,
) -> bool {
    let Ok(slots) = SlotWindow::new(window_pages, frames, physmap) else {
        return false;
    };
    let source: &'static FrameHeapSource = crate::forever(Box::new(FrameHeapSource {
        frames,
        kvmap,
        pages: FramePages::new(frames, physmap),
        slots: SpinLock::new(slots),
    }));
    heap.install_source(source);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_alloc::{opt_in_current_thread, opt_out_current_thread, LiveBytes};
    use alloc::vec::Vec;
    use tairix_arch_api::mmu::{
        AccessTracking, AddressSpace as HalAddressSpace, KernelWindow, MapError, PageFlags,
    };
    use tairix_arch_api::tlb::TlbShootdown;
    use tairix_arch_api::CrossCpuTlbShootdown;
    use tairix_kernel_mem::MAX_ORDER;
    use tairix_kernel_mem::{
        BootMemoryMap, KernelRemap, MemoryClass, MemoryRegion, PhysAddr, RegionKind, SimPhysMap,
        PAGE_SIZE,
    };
    use tairix_sync::Once;

    /// Pages in the largest physically contiguous block the frame
    /// allocator can draw, which the assembly tests deliberately exceed.
    ///
    /// Interpreted, the same assembly path is driven at a fraction of the
    /// extent: a 32 MiB pool and a 64 MiB window per test is far beyond the
    /// interpreter's budget, and neither the chunk loop nor the pointer a
    /// region is handed out as varies with the chunk count. The native run
    /// keeps the full `MAX_ORDER` extent, so the "larger than one
    /// contiguous block" property is asserted where it is affordable.
    const LARGE_RUN_PAGES: usize = if cfg!(miri) { 64 } else { 1 << MAX_ORDER };

    /// Window pages a test asks for when it only needs room above its
    /// request. The window is real memory here, so its slack costs the
    /// interpreter a page each; what these tests assert is the behaviour at
    /// the low end of the window, never its extent.
    const ROOMY_WINDOW_PAGES: usize = if cfg!(miri) { 128 } else { 4096 };

    /// The host has no TLB, so a shootdown is vacuous; the discipline the
    /// remap layer applies around it is asserted in `kernel/mem`.
    struct NoTlb;

    impl CrossCpuTlbShootdown for NoTlb {
        fn shootdown_page(&self, _vaddr: u64) {}
    }

    /// A page-table double over one window, backed by a slot per page.
    ///
    /// The `kernel/mem` `HostPageTable` keeps its leaves in a `BTreeMap`,
    /// which allocates — fine for that crate's tests, fatal for the
    /// no-re-entry proof here. This double reserves its storage once at
    /// construction and never allocates again, exactly as a real port's
    /// table draws frames rather than heap.
    struct WindowPageTable {
        base: u64,
        leaves: Vec<Option<u64>>,
    }

    impl WindowPageTable {
        fn new(base: u64, pages: usize) -> Self {
            Self {
                base,
                leaves: alloc::vec![None; pages],
            }
        }

        fn slot(&self, vaddr: u64) -> Option<usize> {
            if vaddr < self.base {
                return None;
            }
            let index = usize::try_from((vaddr - self.base) / PAGE_SIZE as u64).ok()?;
            (index < self.leaves.len()).then_some(index)
        }
    }

    impl HalAddressSpace for WindowPageTable {
        fn map_page(&mut self, vaddr: u64, paddr: u64, flags: PageFlags) -> Result<(), MapError> {
            if !vaddr.is_multiple_of(PAGE_SIZE as u64) || !paddr.is_multiple_of(PAGE_SIZE as u64) {
                return Err(MapError::Misaligned);
            }
            if flags.is_write_exec() {
                return Err(MapError::InvalidFlags);
            }
            let slot = self.slot(vaddr).ok_or(MapError::PoolExhausted)?;
            if self.leaves[slot].is_some() {
                return Err(MapError::AlreadyMapped);
            }
            self.leaves[slot] = Some(paddr);
            Ok(())
        }

        fn translate(&self, vaddr: u64) -> Option<(u64, PageFlags)> {
            let slot = self.slot(vaddr)?;
            self.leaves[slot].map(|paddr| (paddr, PageFlags::READ.union(PageFlags::WRITE)))
        }

        fn unmap(&mut self, vaddr: u64) -> Result<u64, MapError> {
            if !vaddr.is_multiple_of(PAGE_SIZE as u64) {
                return Err(MapError::Misaligned);
            }
            let slot = self.slot(vaddr).ok_or(MapError::NotMapped)?;
            self.leaves[slot].take().ok_or(MapError::NotMapped)
        }

        fn root_phys(&self) -> u64 {
            PAGE_SIZE as u64
        }

        fn access_tracking(&self) -> AccessTracking {
            AccessTracking::Unsupported("the double models no referenced bit")
        }

        unsafe fn activate(&self) {}
    }

    impl TlbShootdown for WindowPageTable {
        fn flush_page(&mut self, _vaddr: u64) {}
    }

    /// A frame-backed growth source and the pieces it draws from.
    struct Harness {
        frames: &'static FrameAllocator,
        source: &'static FrameHeapSource,
        window: KernelWindow,
    }

    /// The `'static` pieces one harness borrows.
    ///
    /// `FrameAllocator`, `PhysMap` and `SlotWindow` are all reached through
    /// `&'static` in production, so a harness cannot own them on its stack.
    /// A leaked `Box` is indistinguishable from a real leak to the
    /// interpreter, so each piece lives in a cell instead, reachable for
    /// the whole run and accountable. One cell per [`harness!`] expansion,
    /// so no two concurrently-running tests share a frame pool.
    struct HarnessCell {
        /// Backs the remap window with memory the test owns, so the
        /// window's root is a real pointer rather than an address no
        /// interpreter could follow. One page of slack absorbs the
        /// alignment offset.
        arena: Once<Vec<u8>>,
        sim: Once<SimPhysMap>,
        frames: Once<FrameAllocator>,
        xtlb: Once<NoTlb>,
        kvmap: Once<KernelRemap<WindowPageTable>>,
        source: Once<FrameHeapSource>,
    }

    impl HarnessCell {
        const fn new() -> Self {
            Self {
                arena: Once::new(),
                sim: Once::new(),
                frames: Once::new(),
                xtlb: Once::new(),
                kvmap: Once::new(),
                source: Once::new(),
            }
        }

        /// Build the harness: `ram_pages` frames of usable RAM based at
        /// `ram_base`, a `window_pages` remap window, and an empty
        /// bootstrap heap so every allocation must grow.
        ///
        /// The window is real memory here, so a grown region is genuinely
        /// writable and the source's whole contract — extents, frame
        /// accounting, fail-closed behaviour, and the pointer it hands
        /// back — is checkable on the host. On the metal the same run is
        /// page-table-backed, which the QEMU verticals prove by booting.
        fn build(&'static self, ram_base: u64, ram_pages: usize, window_pages: usize) -> Harness {
            let arena = self
                .arena
                .call_once_infallible(|| alloc::vec![0u8; (window_pages + 1) * PAGE_SIZE])
                .expect("a fresh cell");
            let offset = arena.as_ptr().align_offset(PAGE_SIZE);
            let root = NonNull::new(arena.as_ptr().wrapping_add(offset).cast_mut())
                .expect("a live allocation is non-null");
            // SAFETY: `root` is the page-aligned base of `window_pages`
            // whole pages of `arena`, which this cell holds for the rest of
            // the run.
            let window = unsafe { KernelWindow::from_root(root, window_pages) }
                .expect("the arena backs a representable window");

            let sim = self
                .sim
                .call_once_infallible(|| {
                    SimPhysMap::new(PhysAddr::new(ram_base), ram_pages * PAGE_SIZE)
                })
                .expect("a fresh cell");
            let mut map = BootMemoryMap::new();
            map.push(MemoryRegion {
                start: PhysAddr::new(ram_base),
                length: (ram_pages * PAGE_SIZE) as u64,
                kind: RegionKind::Usable,
            });
            let frames = self
                .frames
                .call_once_infallible(|| FrameAllocator::new(&map).expect("allocator"))
                .expect("a fresh cell");
            let xtlb = self
                .xtlb
                .call_once_infallible(|| NoTlb)
                .expect("a fresh cell");
            let kvmap = self
                .kvmap
                .call_once_infallible(|| {
                    let table = WindowPageTable::new(window.base(), window_pages);
                    KernelRemap::new(window, table, xtlb)
                })
                .expect("a fresh cell");

            let slots = SlotWindow::new(window_pages, frames, sim).expect("non-empty window");
            let source = self
                .source
                .call_once_infallible(|| FrameHeapSource {
                    frames,
                    kvmap,
                    pages: FramePages::new(frames, sim),
                    slots: SpinLock::new(slots),
                })
                .expect("a fresh cell");

            let harness = Harness {
                frames,
                source,
                window: kvmap.window(),
            };
            harness.warm();
            harness
        }
    }

    /// Build a harness over a cell of this expansion's own, so each test
    /// gets an independent frame pool and window.
    macro_rules! harness {
        ($ram_base:expr, $ram_pages:expr, $window_pages:expr) => {{
            static CELL: HarnessCell = HarnessCell::new();
            CELL.build($ram_base, $ram_pages, $window_pages)
        }};
    }

    impl Harness {
        /// Assemble and dismantle one page so the address-space bookkeeping's
        /// record arena has drawn the frame it keeps for reuse. Every
        /// frame-accounting assertion is taken against the steady state that
        /// follows, so the arena's retained frame is not mistaken for a leak.
        fn warm(&self) {
            if let Some(run) = self.source.assemble(1) {
                self.source.free_pages(run, 1);
            }
        }

        /// The window page `run` starts at, where it lies in the window.
        fn window_page(&self, run: NonNull<u8>) -> Option<usize> {
            self.window.page_index(run.addr().get() as u64)
        }
    }

    /// Fragment the pool so no aligned block of more than two frames
    /// survives: draw every frame, then return only those whose index is not
    /// a multiple of four. The pinned frames stay allocated for the rest of
    /// the test.
    fn fragment_pool(frames: &'static FrameAllocator) {
        let mut drawn = Vec::new();
        while let Ok(frame) = frames.alloc(MemoryClass::Kernel) {
            drawn.push(frame);
        }
        for frame in drawn {
            if frame.0 % 4 != 0 {
                frames.free(frame).expect("a just-drawn frame frees");
            }
        }
    }

    /// A run contiguous frames hold is those frames through the direct map:
    /// exactly as many as it was asked for, no window space, and every one of
    /// them back when it is freed.
    #[test]
    fn a_run_is_contiguous_frames_and_no_window_space_where_it_can_be() {
        let h = harness!(0x10_0000, 512, ROOMY_WINDOW_PAGES);
        let free_before = h.frames.free_frames();
        for pages in [1, 2, 17, 33] {
            let run = h.source.alloc_pages(pages).expect("a run");
            assert_eq!(h.frames.free_frames(), free_before - pages);
            assert_eq!(run.addr().get() % PAGE_SIZE, 0);
            assert_eq!(h.window_page(run), None, "never carved out of the window");
            fill_and_check(run, pages);
            h.source.free_pages(run, pages);
            assert_eq!(h.frames.free_frames(), free_before, "{pages} pages");
        }
        let run = h.source.assemble(1).expect("a page");
        assert_eq!(h.window_page(run), Some(0), "no slot was taken by those");
        h.source.free_pages(run, 1);
    }

    /// Write `pages` pages at `run` through the pointer it was handed out as,
    /// and read them back: the heap writes its headers straight into them, so
    /// a pointer naming anything else, or carrying no provenance for these
    /// bytes, would corrupt the free-list algebra silently.
    fn fill_and_check(run: NonNull<u8>, pages: usize) {
        // SAFETY: the run is `pages` pages and this test's until it is freed.
        let bytes = unsafe { core::slice::from_raw_parts_mut(run.as_ptr(), pages * PAGE_SIZE) };
        bytes.fill(0xA5);
        bytes[0] = 0x5A;
        let last = bytes.len() - 1;
        bytes[last] = 0x5A;
        assert_eq!((bytes[0], bytes[last]), (0x5A, 0x5A));
        assert!(bytes[1..last].iter().all(|&byte| byte == 0xA5));
    }

    #[test]
    fn a_fragmented_pool_with_no_contiguous_run_is_assembled_from() {
        // Enough RAM that the request also exceeds one `MAX_ORDER` block,
        // so this covers the headline regression: a fragmented pool *and* a
        // run longer than the largest contiguous draw.
        let block_pages = LARGE_RUN_PAGES;
        let h = harness!(0x100_0000, block_pages + block_pages / 2, 2 * block_pages);
        fragment_pool(h.frames);
        let free_before = h.frames.free_frames();
        assert!(
            h.frames.alloc_order(MemoryClass::Kernel, 2).is_err(),
            "no four-frame contiguous block survives the fragmentation"
        );

        let pages = block_pages + 1;
        assert!(pages <= free_before, "the pool has the frames in total");
        let run = h.source.alloc_pages(pages).expect("assembled");
        let base = run.addr().get() as u64;
        assert!(h.window_page(run).is_some(), "in the window");
        assert_eq!(h.frames.free_frames(), free_before - pages, "exactly");

        // Every page of the run is backed by a distinct frame.
        let mut seen: Vec<_> = (0..pages)
            .map(|index| {
                h.source
                    .kvmap
                    .translate(base + (index * PAGE_SIZE) as u64)
                    .expect("every page of the run is mapped")
            })
            .collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), pages, "no frame backs two pages");

        h.source.free_pages(run, pages);
        assert_eq!(h.frames.free_frames(), free_before, "every frame came back");
    }

    #[test]
    fn an_assembled_run_is_writable_through_the_pointer_it_was_handed() {
        let h = harness!(0x10_0000, 512, ROOMY_WINDOW_PAGES);
        let run = h.source.assemble(4).expect("assembled");
        fill_and_check(run, 4);
        h.source.free_pages(run, 4);
    }

    #[test]
    fn a_run_may_span_several_max_order_blocks() {
        let block_pages = LARGE_RUN_PAGES;
        let pages = 2 * block_pages + 3;
        let h = harness!(0x100_0000, pages + 512, 4 * block_pages);
        let free_before = h.frames.free_frames();
        let run = h
            .source
            .alloc_pages(pages)
            .expect("not capped at one contiguous block");
        assert_eq!(h.frames.free_frames(), free_before - pages);
        h.source.free_pages(run, pages);
        assert_eq!(h.frames.free_frames(), free_before);
    }

    #[test]
    fn true_exhaustion_fails_closed_without_leaking() {
        let h = harness!(0x10_0000, 64, ROOMY_WINDOW_PAGES);
        let free_before = h.frames.free_frames();
        // Far more pages than the pool holds: the partial fill must be
        // handed back whole.
        assert!(h.source.alloc_pages(ROOMY_WINDOW_PAGES).is_none());
        assert_eq!(
            h.frames.free_frames(),
            free_before,
            "a refused run returns every frame it drew"
        );
        // And the address space is available again from the start.
        let run = h.source.assemble(1).expect("a page still fits");
        assert_eq!(h.window_page(run), Some(0), "the reservation was released");
        h.source.free_pages(run, 1);
    }

    #[test]
    fn a_window_too_small_for_a_run_fails_closed() {
        let h = harness!(0x10_0000, 512, 4);
        fragment_pool(h.frames);
        let free_before = h.frames.free_frames();
        assert!(h.source.alloc_pages(5).is_none());
        assert_eq!(h.frames.free_frames(), free_before);
        let run = h.source.alloc_pages(4).expect("the whole window");
        h.source.free_pages(run, 4);
    }

    #[test]
    fn a_run_the_source_never_handed_out_frees_nothing() {
        let h = harness!(0x10_0000, 512, ROOMY_WINDOW_PAGES);
        let run = h.source.assemble(3).expect("assembled");
        let free_after = h.frames.free_frames();

        // Outside the window and the direct map both.
        let mut stranger = 0u8;
        h.source.free_pages(NonNull::from(&mut stranger), 3);
        // Inside the window but not a run this source reserved.
        let past = h.window.page_ptr(3).expect("a window page");
        h.source.free_pages(past, 3);
        // The right base with the wrong extent.
        h.source.free_pages(run, 4);
        assert_eq!(h.frames.free_frames(), free_after, "none freed a frame");

        // The matching one still works.
        h.source.free_pages(run, 3);
        assert_eq!(h.frames.free_frames(), free_after + 3);
    }

    #[test]
    fn a_drained_window_is_reused_rather_than_marched_through() {
        let h = harness!(0x10_0000, 512, ROOMY_WINDOW_PAGES);
        let first = h.source.assemble(3).expect("assembled");
        h.source.free_pages(first, 3);
        let second = h.source.assemble(3).expect("assembled again");
        assert_eq!(first, second, "the released run was handed out again");
        h.source.free_pages(second, 3);
    }

    #[test]
    fn page_exhaustion_fails_closed_without_leaking() {
        let h = harness!(0x10_0000, 8, ROOMY_WINDOW_PAGES);
        let mut pages = Vec::new();
        while let Some(page) = h.source.alloc_pages(1) {
            pages.push(page);
        }
        assert!(!pages.is_empty(), "the pool serves at least one page");
        assert_eq!(h.frames.free_frames(), 0, "the pool is drained");
        // Exhausted: `None`, never a panic.
        assert!(h.source.alloc_pages(1).is_none());
        let drawn = pages.len();
        for page in pages {
            h.source.free_pages(page, 1);
        }
        assert_eq!(
            h.frames.free_frames(),
            drawn,
            "every page came back to the allocator"
        );
    }

    /// The invariant the whole design turns on: in production the heap being
    /// grown is the global heap, and its lock is not reentrant, so a single
    /// allocation from either path deadlocks, whether the run is contiguous
    /// frames or assembled ones.
    #[test]
    fn no_draw_or_release_allocates_from_the_global_heap() {
        // Counts this thread's allocations only, so the rest of the test
        // binary cannot perturb the measurement.
        static COUNTER: LiveBytes = LiveBytes::new();

        let block_pages = LARGE_RUN_PAGES;
        // Large enough to force several chunks, a hole record, and more than
        // one teardown batch.
        let h = harness!(0x100_0000, block_pages + 1024, 2 * block_pages);

        // The harness has already warmed the record arena, so the measured
        // window covers steady-state growth.
        opt_in_current_thread(&COUNTER);
        let served = [1, 9, block_pages + 1].map(|pages| {
            let run = h.source.alloc_pages(pages);
            let drawn = COUNTER.allocations();
            if let Some(run) = run {
                h.source.free_pages(run, pages);
            }
            (run.is_some(), drawn, COUNTER.allocations())
        });
        opt_out_current_thread();

        assert_eq!(
            served,
            [(true, 0, 0); 3],
            "(served, after draw, after free)"
        );
    }
}
