//! Anonymous user-memory map/unmap over a *live* [`AddressSpace`]
//! (`plans/SPAWN.md` `SP5b`).
//!
//! [`map_anonymous`] grows the caller's own address space with fresh `RW`
//! pages that read as zeros; [`unmap_anonymous`] releases them, clearing the
//! frames it reclaims. Both are the architecture-neutral mechanism only: the
//! capability posture (`mem_map` is unprivileged), the
//! placement of a non-`FIXED` region, and the per-task bookkeeping belong
//! to the higher-level producer that calls them, preserving the
//! layering (this module knows only [`AddressSpace`], a [`PhysMap`], and the
//! injected frame source/sink).
//!
//! # Binding invariants (the SP5 design note, `docs/src/architecture/memory.md` §7c)
//!
//! * **W^X, `RW` only.** A region is mapped
//!   [`READ`](MapFlags::READ) | [`WRITE`](MapFlags::WRITE) |
//!   [`USER`](MapFlags::USER) and **never** executable; [`ANON_FLAGS`] is
//!   the single flag set, so an `RWX` mapping is unrepresentable here.
//! * **No stale bytes.** Each frame reads as zeros *before* the mapping is
//!   visible — cleared through the kernel direct map unless the allocator knows
//!   it to already ([`crate::zeroed`]) — and the frames [`unmap_anonymous`]
//!   reclaims are cleared before they are returned to the allocator: no stale
//!   kernel or other-process bytes are ever exposed, and freed user secrets do
//!   not survive.
//! * **Deterministic OOM, fail-closed reclaim.** A
//!   frame exhaustion part-way through a map unwinds every page already
//!   mapped (unmapping and freeing its frame) before returning
//!   [`AnonError::OutOfMemory`], so a failed map leaves the address space
//!   exactly as it found it. [`unmap_anonymous`] validates the *whole* range
//!   is mapped before tearing any of it down, so a bad range fails closed
//!   with [`AnonError::NotMapped`] without a partial teardown.

use crate::frame::{Frame, PAGE_SIZE};
use crate::phys::PhysMap;
use crate::retire::{Retire, Retiring, Unpublished};
use crate::vmm::{AddressSpace, MapFlags, Page, PageTable, PageTableError, VirtAddr};
use crate::zeroed::{Pooled, Zeroed};

/// The single permission set anonymous user memory is mapped with:
/// user-accessible, readable, and writable — **never** executable
/// (W^X). Writing it once here makes an `RWX` anonymous
/// mapping unrepresentable.
pub const ANON_FLAGS: MapFlags = MapFlags::READ.union(MapFlags::WRITE).union(MapFlags::USER);

/// Why an anonymous map/unmap failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnonError {
    /// `page_count` was zero — a region of no pages names nothing.
    ZeroLength,
    /// `base_va` was not page-aligned.
    Unaligned,
    /// A page address computation overflowed the address space.
    Overflow,
    /// No backing frame (or page-table frame) was available
    /// (deterministic OOM).
    OutOfMemory,
    /// A page in the range to unmap had no live mapping (fail closed — the range is not one the caller mapped).
    NotMapped,
    /// A frame is not reachable through the kernel's direct physical map,
    /// so it cannot be zeroed.
    PhysUnmapped,
    /// The page table refused a mapping for a reason other than exhaustion
    /// (e.g. the address is already mapped).
    Map(PageTableError),
    /// A caller-placed range overlaps memory the space already maps, a
    /// reservation it holds, or one of its windows.
    Overlap,
    /// A caller-placed range leaves the user address space: it starts below
    /// [`tairix_abi::MAP_FLOOR`] or ends past the port's user-VA ceiling.
    OutsideUserSpace,
    /// Code could not be made visible to every CPU's instruction fetch
    /// ([`crate::phys::PhysMap::fence_instruction_fetch`]).
    InstructionFence,
}

/// The whole-page count needed to back `len` bytes, rounded up.
///
/// # Errors
///
/// [`AnonError::ZeroLength`] for `len == 0`; [`AnonError::Overflow`] if the
/// rounded-up byte count does not fit a `u64`.
pub fn page_count_for(len: usize) -> Result<u64, AnonError> {
    if len == 0 {
        return Err(AnonError::ZeroLength);
    }
    let len = u64::try_from(len).map_err(|_| AnonError::Overflow)?;
    Ok(len.div_ceil(PAGE_SIZE as u64))
}

/// The page-aligned virtual address of the `page_index`-th page above
/// `base_va`, or [`AnonError::Overflow`] if it would leave the address space.
/// Crate-visible so the demand-paged file-mapping engine
/// ([`crate::filemap`]) walks regions through the same one definition.
pub(crate) fn page_at(base_va: u64, page_index: u64) -> Result<Page, AnonError> {
    let offset = page_index
        .checked_mul(PAGE_SIZE as u64)
        .ok_or(AnonError::Overflow)?;
    let vaddr = base_va.checked_add(offset).ok_or(AnonError::Overflow)?;
    Page::from_addr(VirtAddr::new(vaddr)).map_err(|_| AnonError::Unaligned)
}

/// Tear down the first `mapped` pages of the region based at `base_va`,
/// unmapping each and releasing its frame to `free_frame` once no CPU can
/// reach it.
///
/// Used to unwind a partially built region when a later page fails to map,
/// so a failed [`map_anonymous`] leaves the address space exactly as it found
/// it (fail-closed reclaim). The pages were never published beyond the page
/// table, but a sibling thread may already have touched them on another CPU.
/// Each page in `0..mapped` was just mapped by this call, so an unmap of it
/// cannot fail; a defensive `Err` is swallowed here because there is no better
/// recovery than releasing every frame we still hold.
fn reclaim<P: PageTable>(
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    base_va: u64,
    mapped: u64,
    free_frame: &mut dyn FnMut(Pooled<Frame>),
) {
    let mut unpublished = Unpublished;
    let mut release = |frame: Zeroed<Frame>| free_frame(frame.into());
    let mut retiring = Retiring::new(
        space.tlb().cloned(),
        &mut unpublished,
        physmap,
        &mut release,
    );
    for page_index in 0..mapped {
        let Ok(page) = page_at(base_va, page_index) else {
            continue;
        };
        if let Ok(frame) = space.unmap(page) {
            retiring.hold(page.start().as_u64(), frame);
        }
    }
}

/// Map `page_count` fresh `RW` user pages reading as zeros at `base_va` into
/// the caller's own live `space` (`plans/SPAWN.md` `SP5b`).
///
/// Each page gets a frame from `alloc_frame`, which is cleared through
/// `physmap` *before* it is mapped unless it is known to read as zeros, so no
/// stale bytes are ever user-visible. Pages are mapped [`ANON_FLAGS`] —
/// `RW|USER`, never executable (W^X).
///
/// The map is all-or-nothing: a range any page of which is mapped already
/// draws no frame, and if any page cannot be backed or mapped, every page
/// already mapped by this call is unmapped, its frame cleared and returned to
/// `free_frame`, and the original error is returned, leaving `space` unchanged.
///
/// # Errors
///
/// * [`AnonError::ZeroLength`] if `page_count == 0`.
/// * [`AnonError::Unaligned`] if `base_va` is not page-aligned.
/// * [`AnonError::Overflow`] if a page address overflows the address space.
/// * [`AnonError::OutOfMemory`] if `alloc_frame` is exhausted.
/// * [`AnonError::PhysUnmapped`] if a frame cannot be reached to zero it.
/// * [`AnonError::Map`] if the page table refuses a mapping (e.g. the
///   address is already mapped).
pub fn map_anonymous<P, A, F>(
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    base_va: u64,
    page_count: u64,
    mut alloc_frame: A,
    mut free_frame: F,
) -> Result<(), AnonError>
where
    P: PageTable,
    A: FnMut() -> Option<Pooled<Frame>>,
    F: FnMut(Pooled<Frame>),
{
    if page_count == 0 {
        return Err(AnonError::ZeroLength);
    }
    if !base_va.is_multiple_of(PAGE_SIZE as u64) {
        return Err(AnonError::Unaligned);
    }

    let (first, last) = (page_at(base_va, 0)?, page_at(base_va, page_count - 1)?);
    // Another CPU may have answered this fault first.
    if space.next_live(first, last).is_some() {
        return Err(AnonError::Map(PageTableError::AlreadyMapped));
    }
    for page_index in 0..page_count {
        let backed = page_at(base_va, page_index)
            .and_then(|page| back_page(space, physmap, page, &mut alloc_frame, &mut free_frame));
        if let Err(err) = backed {
            reclaim(space, physmap, base_va, page_index, &mut free_frame);
            return Err(err);
        }
    }
    Ok(())
}

/// Map `page` to a frame from `alloc_frame` that reads as zeros, or give the
/// frame back.
fn back_page<P: PageTable>(
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    page: Page,
    alloc_frame: &mut impl FnMut() -> Option<Pooled<Frame>>,
    free_frame: &mut impl FnMut(Pooled<Frame>),
) -> Result<(), AnonError> {
    let drawn = alloc_frame().ok_or(AnonError::OutOfMemory)?;
    let frame = match drawn.zeroed(physmap) {
        Ok(frame) => frame,
        Err(unreached) => {
            free_frame(unreached);
            return Err(AnonError::PhysUnmapped);
        }
    };
    space.map(page, *frame, ANON_FLAGS).map_err(|err| {
        // Never mapped, so never written: it reads as zeros still.
        free_frame(frame.into());
        map_errno(err)
    })
}

/// Release the `page_count`-page **demand-paged** region based at `base_va`
/// from the caller's own live `space`, handing every resident frame to
/// `release` once no CPU and no `retire` view can reach it, zeroed (zero on
/// free).
///
/// Anonymous regions are reserved by address space and backed one zeroed
/// page at a time by the fault path, so a region is **sparsely resident**:
/// this walks the range, reclaims every page that is resident, and skips
/// the ones that never faulted in. It does *not* fail on an unbacked page —
/// the caller validates that every page of `(base_va, page_count)` is one it
/// holds (the registry's `begin_anon_release`, which takes the range out of
/// the holding first, and, for a placed base, the per-task window record),
/// so an unbacked page here is an untouched reservation page, not a bad
/// range.
///
/// # Errors
///
/// * [`AnonError::ZeroLength`] if `page_count == 0`.
/// * [`AnonError::Unaligned`] if `base_va` is not page-aligned.
/// * [`AnonError::Overflow`] if a page address overflows the address space.
/// * [`AnonError::PhysUnmapped`] if a reclaimed frame cannot be reached to
///   zero it; it is kept rather than released unscrubbed.
pub fn unmap_anonymous<P: PageTable>(
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    base_va: u64,
    page_count: u64,
    retire: &mut dyn Retire,
    release: &mut dyn FnMut(Zeroed<Frame>),
) -> Result<(), AnonError> {
    if page_count == 0 {
        return Err(AnonError::ZeroLength);
    }
    if !base_va.is_multiple_of(PAGE_SIZE as u64) {
        return Err(AnonError::Unaligned);
    }
    let last = page_at(base_va, page_count - 1)?;

    let mut retiring = Retiring::new(space.tlb().cloned(), retire, physmap, release);
    let mut first_err = None;
    let mut from = page_at(base_va, 0)?;
    while let Some(page) = space.next_live(from, last) {
        match space.unmap(page) {
            Ok(frame) => retiring.hold(page.start().as_u64(), frame),
            Err(err) => {
                first_err.get_or_insert(map_errno(err));
            }
        }
        let Ok(next) = page_at(page.start().as_u64(), 1) else {
            break;
        };
        from = next;
    }
    let released = retiring.finish();
    match first_err {
        Some(err) => Err(err),
        None => released,
    }
}

/// Take the `page_count` pages from `base_va` out of `space` with what they
/// hold: each frame goes to `keep` once no CPU and no `retire` view can reach
/// it through `space`, for the space it moves to.
///
/// Every page must be resident plain anonymous memory (`RW|USER`), checked
/// before any is touched, so a range holding any other page is refused whole.
///
/// # Errors
///
/// * [`AnonError::ZeroLength`] if `page_count == 0`.
/// * [`AnonError::Unaligned`] if `base_va` is not page-aligned.
/// * [`AnonError::Overflow`] if a page address overflows the address space.
/// * [`AnonError::NotMapped`] for a page not resident, or not anonymous.
/// * The page table's refusal of an unmap; the frames taken before it still
///   go to `keep`.
pub fn detach_anonymous<P: PageTable>(
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    base_va: u64,
    page_count: u64,
    retire: &mut dyn Retire,
    keep: &mut dyn FnMut(Frame),
) -> Result<(), AnonError> {
    if page_count == 0 {
        return Err(AnonError::ZeroLength);
    }
    if !base_va.is_multiple_of(PAGE_SIZE as u64) {
        return Err(AnonError::Unaligned);
    }
    for index in 0..page_count {
        let page = page_at(base_va, index)?;
        if space.translate(page).map(|(_, flags)| flags) != Some(ANON_FLAGS) {
            return Err(AnonError::NotMapped);
        }
    }
    let mut retiring = Retiring::keeping(space.tlb().cloned(), retire, physmap, keep);
    for index in 0..page_count {
        let page = page_at(base_va, index)?;
        let frame = space.unmap(page).map_err(map_errno)?;
        retiring.hold(page.start().as_u64(), frame);
    }
    retiring.finish()
}

/// Map a [`PageTableError`] onto an [`AnonError`], folding an allocator
/// exhaustion onto [`AnonError::OutOfMemory`] so callers see one OOM type.
pub(crate) fn map_errno(err: PageTableError) -> AnonError {
    match err {
        PageTableError::AllocFailed(_) => AnonError::OutOfMemory,
        other => AnonError::Map(other),
    }
}

#[cfg(test)]
mod tests {
    use super::{map_anonymous, page_count_for, unmap_anonymous, AnonError, ANON_FLAGS, PAGE_SIZE};
    use crate::frame::{Frame, PhysAddr};
    use crate::phys::{PhysMap, SimPhysMap};
    use crate::retire::Unpublished;
    use crate::uaccess::copy_in;
    use crate::vmm::{AddressSpace, HostPageTable, MapFlags, Page, PageTableError, VirtAddr};
    use crate::zeroed::Pooled;

    use tairix_arch_api::mmu::{AddressSpace as _, PageFlags};

    extern crate std;
    use core::cell::{Cell, RefCell};
    use std::vec;
    use std::vec::Vec;

    // A simulated physical window covering frames 16..80 (256 KiB) — ample
    // for every region a test below maps.
    const SIM_BASE_FRAME: usize = 16;
    const SIM_FRAMES: usize = 64;

    fn sim() -> SimPhysMap {
        SimPhysMap::new(
            PhysAddr::new((SIM_BASE_FRAME as u64) * PAGE_SIZE as u64),
            SIM_FRAMES * PAGE_SIZE,
        )
    }

    /// A frame vendor over the simulated window: hands out consecutive frames
    /// up to `limit`, then `None`, and records every freed frame so a test
    /// can assert the fail-closed reclaim returned them all. Interior
    /// mutability lets the same vendor back both the `alloc` and `free`
    /// closures `map_anonymous` borrows simultaneously.
    struct Frames {
        next: Cell<usize>,
        limit: usize,
        freed: RefCell<Vec<Frame>>,
    }

    impl Frames {
        fn new(limit: usize) -> Self {
            Self {
                next: Cell::new(SIM_BASE_FRAME),
                limit: SIM_BASE_FRAME + limit,
                freed: RefCell::new(Vec::new()),
            }
        }

        fn alloc(&self) -> Option<Pooled<Frame>> {
            let n = self.next.get();
            if n >= self.limit {
                return None;
            }
            self.next.set(n + 1);
            Some(Frame(n).into())
        }

        fn free(&self, f: impl Into<Pooled<Frame>>) {
            self.freed.borrow_mut().push(f.into().into_inner());
        }

        fn freed_len(&self) -> usize {
            self.freed.borrow().len()
        }
    }

    fn host_space() -> AddressSpace<HostPageTable> {
        AddressSpace::new(HostPageTable::new())
    }

    // Read `len` bytes of user memory at `addr` back through the uaccess
    // boundary (the anonymous pages are READ|USER, so this succeeds).
    fn read_user(
        space: &AddressSpace<HostPageTable>,
        sim: &SimPhysMap,
        addr: u64,
        len: usize,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        copy_in(space, sim, VirtAddr::new(addr), &mut buf).expect("readable user range");
        buf
    }

    #[test]
    fn page_count_rounds_up_and_rejects_zero() {
        assert_eq!(page_count_for(1), Ok(1));
        assert_eq!(page_count_for(PAGE_SIZE), Ok(1));
        assert_eq!(page_count_for(PAGE_SIZE + 1), Ok(2));
        assert_eq!(page_count_for(0), Err(AnonError::ZeroLength));
    }

    #[test]
    fn a_range_holding_a_mapped_page_draws_no_frame() {
        let sim = sim();
        let frames = Frames::new(8);
        let mut space = host_space();
        let base = 0x40_0000;
        let third = base + 2 * PAGE_SIZE as u64;
        let mut map = |at, pages| {
            map_anonymous(
                &mut space,
                &sim,
                at,
                pages,
                || frames.alloc(),
                |frame| frames.free(frame),
            )
        };
        assert_eq!(map(third, 1), Ok(()));
        let drawn = frames.next.get();
        let taken = Err(AnonError::Map(PageTableError::AlreadyMapped));
        assert_eq!(map(base, 4), taken, "in the middle of it");
        assert_eq!(map(base, 3), taken, "its last page");
        assert_eq!(map(third, 2), taken, "its first");
        assert_eq!((frames.next.get(), frames.freed_len()), (drawn, 0));
        assert_eq!(map(base, 2), Ok(()), "the pages beside it");
        assert_eq!(space.mapped_pages(), 3);
    }

    /// A page the table refuses part-way gives its own frame back with those
    /// of the pages before it.
    #[test]
    fn a_page_the_table_refuses_leaves_no_frame_behind() {
        let sim = sim();
        let frames = Frames::new(8);
        let mut space = host_space();
        let base = 0x40_0000;
        // A leaf the table holds and the space has no record of.
        space
            .table_mut_for_test()
            .map_page(base + 2 * PAGE_SIZE as u64, 0, PageFlags::READ)
            .expect("maps");
        let refused = map_anonymous(
            &mut space,
            &sim,
            base,
            4,
            || frames.alloc(),
            |frame| frames.free(frame),
        );
        assert_eq!(refused, Err(AnonError::Map(PageTableError::AlreadyMapped)));
        assert_eq!(frames.next.get() - SIM_BASE_FRAME, 3, "drawn");
        assert_eq!(frames.freed_len(), 3, "given back");
        assert_eq!(space.mapped_pages(), 0);
    }

    #[test]
    fn anon_flags_are_rw_user_never_exec() {
        assert!(ANON_FLAGS.contains(MapFlags::READ));
        assert!(ANON_FLAGS.contains(MapFlags::WRITE));
        assert!(ANON_FLAGS.contains(MapFlags::USER));
        assert!(!ANON_FLAGS.contains(MapFlags::EXEC));
    }

    #[test]
    fn maps_zeroed_rw_user_pages() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x4000;
        map_anonymous(
            &mut space,
            &sim,
            base,
            3,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("map");

        assert_eq!(space.mapped_pages(), 3);
        for i in 0..3u64 {
            let page = Page::from_addr(VirtAddr::new(base + i * PAGE_SIZE as u64)).unwrap();
            let (_, flags) = space.translate(page).expect("mapped");
            assert_eq!(flags, ANON_FLAGS);
        }
        // The whole region reads back as zero.
        let bytes = read_user(&space, &sim, base, 3 * PAGE_SIZE);
        assert!(bytes.iter().all(|&b| b == 0));
    }

    #[test]
    fn unmap_zeroes_and_frees_every_frame() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x8000;
        map_anonymous(
            &mut space,
            &sim,
            base,
            2,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("map");

        // Dirty the region through the kernel direct map so we can prove the
        // zero-on-free scrub actually happened.
        let dirty = [0xABu8; PAGE_SIZE];
        for i in 0..2u64 {
            let phys = PhysAddr::new((SIM_BASE_FRAME as u64 + i) * PAGE_SIZE as u64);
            let ptr = sim.translate(phys, PAGE_SIZE).unwrap();
            // SAFETY: the sim window backs `phys` for one page; the test owns it.
            unsafe { core::ptr::copy_nonoverlapping(dirty.as_ptr(), ptr.as_ptr(), PAGE_SIZE) };
        }

        unmap_anonymous(&mut space, &sim, base, 2, &mut Unpublished, &mut |f| {
            frames.free(f);
        })
        .expect("unmap");

        assert_eq!(space.mapped_pages(), 0);
        assert_eq!(frames.freed_len(), 2);
        // Each reclaimed frame was zeroed on free.
        for i in 0..2u64 {
            let phys = PhysAddr::new((SIM_BASE_FRAME as u64 + i) * PAGE_SIZE as u64);
            let ptr = sim.translate(phys, PAGE_SIZE).unwrap();
            // SAFETY: as above; reading one page the test owns.
            let slice = unsafe { core::slice::from_raw_parts(ptr.as_ptr(), PAGE_SIZE) };
            assert!(slice.iter().all(|&b| b == 0));
        }
    }

    /// Write `byte` over frame `n` of the simulated window, as a user write
    /// through the page would leave it.
    fn fill_frame(sim: &SimPhysMap, n: u64, byte: u8) {
        let phys = PhysAddr::new((SIM_BASE_FRAME as u64 + n) * PAGE_SIZE as u64);
        let ptr = sim.translate(phys, PAGE_SIZE).unwrap();
        // SAFETY: the sim window backs `phys` for one page; the test owns it.
        unsafe { core::ptr::write_bytes(ptr.as_ptr(), byte, PAGE_SIZE) };
    }

    #[test]
    fn a_detached_range_leaves_the_space_with_every_byte_it_held() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x8000;
        map_anonymous(
            &mut space,
            &sim,
            base,
            3,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("map");
        let bytes = [0xC3, 0xC4, 0xC5];
        for (n, &byte) in (0u64..).zip(&bytes) {
            fill_frame(&sim, n, byte);
        }
        let mut kept = Vec::new();
        super::detach_anonymous(&mut space, &sim, base, 3, &mut Unpublished, &mut |f| {
            kept.push(f);
        })
        .expect("detach");
        assert_eq!(space.mapped_pages(), 0, "no page of it is left");
        assert_eq!(frames.freed_len(), 0, "nothing was freed");
        assert_eq!(
            kept,
            [
                Frame(SIM_BASE_FRAME),
                Frame(SIM_BASE_FRAME + 1),
                Frame(SIM_BASE_FRAME + 2)
            ]
        );
        for (frame, &byte) in kept.iter().zip(&bytes) {
            let ptr = sim.translate(frame.start(), PAGE_SIZE).unwrap();
            // SAFETY: as above; reading one page the test owns.
            let page = unsafe { core::slice::from_raw_parts(ptr.as_ptr(), PAGE_SIZE) };
            assert!(page.iter().all(|&b| b == byte), "{frame:?} kept its bytes");
        }
    }

    #[test]
    fn a_range_holding_a_page_not_resident_or_not_anonymous_is_refused_whole() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x8000;
        map_anonymous(
            &mut space,
            &sim,
            base,
            2,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("map");
        let mut kept = Vec::new();
        let mut keep = |f| kept.push(f);
        let refused =
            super::detach_anonymous(&mut space, &sim, base, 3, &mut Unpublished, &mut keep);
        assert_eq!(
            refused,
            Err(AnonError::NotMapped),
            "the third page never faulted in"
        );
        let code = Page::from_addr(VirtAddr::new(0x20_0000)).unwrap();
        space
            .map(
                code,
                *frames.alloc().unwrap(),
                MapFlags::READ | MapFlags::EXEC | MapFlags::USER,
            )
            .expect("map code");
        let refused =
            super::detach_anonymous(&mut space, &sim, 0x20_0000, 1, &mut Unpublished, &mut keep);
        assert_eq!(
            refused,
            Err(AnonError::NotMapped),
            "code is not anonymous memory"
        );
        assert_eq!(
            super::detach_anonymous(&mut space, &sim, base + 1, 1, &mut Unpublished, &mut keep),
            Err(AnonError::Unaligned)
        );
        assert_eq!(
            super::detach_anonymous(&mut space, &sim, base, 0, &mut Unpublished, &mut keep),
            Err(AnonError::ZeroLength)
        );
        assert!(kept.is_empty(), "nothing was taken");
        assert_eq!(space.mapped_pages(), 3, "the space is as it was");
    }

    #[test]
    fn out_of_memory_unwinds_to_leave_space_unchanged() {
        let mut space = host_space();
        let sim = sim();
        // Only two frames available, but ask for three pages.
        let frames = Frames::new(2);
        let base = 0x1_0000;
        let err = map_anonymous(
            &mut space,
            &sim,
            base,
            3,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .unwrap_err();

        assert_eq!(err, AnonError::OutOfMemory);
        // Nothing left mapped, and both handed-out frames were reclaimed.
        assert_eq!(space.mapped_pages(), 0);
        assert_eq!(frames.freed_len(), 2);
    }

    #[test]
    fn already_mapped_region_unwinds() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x2_0000;
        map_anonymous(
            &mut space,
            &sim,
            base,
            2,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("first map");
        let freed_before = frames.freed_len();

        // A second map that overlaps the first page must fail and unwind any
        // page it managed to add, leaving the first region intact.
        let err = map_anonymous(
            &mut space,
            &sim,
            base,
            2,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .unwrap_err();

        assert!(matches!(err, AnonError::Map(_)));
        // The original two pages are still mapped; the failed call left none,
        // and drew no frame for a page already there.
        assert_eq!(space.mapped_pages(), 2);
        assert_eq!(frames.freed_len(), freed_before);
    }

    #[test]
    fn unmap_tolerates_sparsely_resident_pages() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        let base = 0x3_0000;
        // A demand-paged region: only the first page ever faulted in, so
        // only it is resident. Releasing the whole two-page reservation must
        // reclaim the resident page and skip the never-touched one, not fail.
        map_anonymous(
            &mut space,
            &sim,
            base,
            1,
            || frames.alloc(),
            |f| frames.free(f),
        )
        .expect("map");

        unmap_anonymous(&mut space, &sim, base, 2, &mut Unpublished, &mut |f| {
            frames.free(f);
        })
        .expect("sparse unmap");
        // The one resident page was torn down and its frame reclaimed; the
        // unbacked page was skipped without error.
        assert_eq!(space.mapped_pages(), 0);
        assert_eq!(frames.freed_len(), 1);
    }

    #[test]
    fn rejects_zero_length_and_misaligned_base() {
        let mut space = host_space();
        let sim = sim();
        let frames = Frames::new(8);
        assert_eq!(
            map_anonymous(&mut space, &sim, 0x4000, 0, || frames.alloc(), |_| {}),
            Err(AnonError::ZeroLength)
        );
        assert_eq!(
            map_anonymous(&mut space, &sim, 0x4001, 1, || frames.alloc(), |_| {}),
            Err(AnonError::Unaligned)
        );
        assert_eq!(
            unmap_anonymous(&mut space, &sim, 0x4001, 1, &mut Unpublished, &mut |_| {}),
            Err(AnonError::Unaligned)
        );
    }
}
