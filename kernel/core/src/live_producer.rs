//! Production `mem_map` / `mmio_map` producers over the calling process's
//! live address space (`plans/PI.md` P10 chunk 5d-0-ii (b′)).
//!
//! [`crate::memmap::MemMap`] and [`crate::devres::MmioMapFacility`] are the
//! object-safe seams the `mem_map` and `mmio_map` syscall handlers reach.
//! Before this module the only implementations were the fail-closed
//! `NULL_*` defaults, because no live, mutable address space was retained at
//! all (the spawn path froze the space into a read-only snapshot and dropped
//! the live one). Every call now routes through the kthread runtime
//! ([`crate::kthread::with_current_live_space`]) to the **caller's own**
//! space: a syscall handler runs on the CPU servicing the trap, on which the
//! calling thread is the one switched in, so its process's space is exactly
//! the per-CPU slot for [`SchedulerArch::current_cpu`], and
//! [`crate::ProcessSpace`]'s own lock serialises a sibling thread mutating
//! it from another core.
//!
//! Both producers are generic over the arch (`A: SchedulerArch`) and hold a
//! `&'static A`, mirroring [`crate::procwait::KernelProcessWait`], so
//! `kernel/core` reads the current CPU without naming a concrete port. A call
//! on a CPU with no published space (a task spawned without one) fails closed
//! with [`Errno::NotImplemented`] rather than touching another task's memory.
//!
//! Every draw of memory for a process that the machine cannot spare is met
//! from the kernel's caches while they hold any ([`crate::reclaim`]), outside
//! the space's lock, before it is refused.

use alloc::vec::Vec;

use tairix_abi::{DmaCoherence, Errno, MapFlags};
use tairix_kernel_mem::{
    page_count_for, scrub, AllocError, AnonError, Chunks, DmaCustodian, DmaError, FrameAllocator,
    FrameBlock, LiveSpaceError, LiveUserSpace, MemoryClass, MmioError, PageTableError, PhysAddr,
    PhysMap, Pooled, Retire, SharedMemory, MAX_ORDER, PAGE_SIZE,
};
use tairix_kernel_sched_api::SchedulerArch;

use crate::aspace::{pages_spanning, window_pages};
use crate::devres::{
    DmaAllocFacility, DmaBacking, DmaCarve, MmioMapFacility, MmioMemoryKind, SharedChunk,
    SharedMemFacility,
};
use crate::filemap::FileMap;
use crate::kthread::with_current_live_space;
use crate::memmap::MemMap;
use crate::memstats::MemStats;

/// Fold an [`AnonError`] onto a stable [`Errno`]:
/// allocator exhaustion is [`Errno::OutOfMemory`], a not-mapped range
/// is [`Errno::NotFound`] (fail closed), a misalignment, an overflow or a
/// range outside the user address space is [`Errno::OutOfRange`], and a
/// caller-placed range over held memory, or a page already mapped, is
/// [`Errno::AlreadyExists`].
#[must_use]
pub fn anon_errno(err: AnonError) -> Errno {
    match err {
        AnonError::ZeroLength => Errno::LengthOutOfRange,
        AnonError::Unaligned | AnonError::Overflow | AnonError::OutsideUserSpace => {
            Errno::OutOfRange
        }
        AnonError::OutOfMemory => Errno::OutOfMemory,
        AnonError::NotMapped => Errno::NotFound,
        AnonError::Overlap | AnonError::Map(PageTableError::AlreadyMapped) => Errno::AlreadyExists,
        // The platform refused to fence every CPU's instruction fetch.
        AnonError::InstructionFence => Errno::DeviceFault,
        // `PhysUnmapped`, any other `Map(_)`, and any future
        // (`#[non_exhaustive]`) variant fold to the generic bad-address error, failing closed
        // rather than being silently dropped.
        _ => Errno::BadAddress,
    }
}

/// Fold an [`MmioError`] onto a stable [`Errno`]: no free virtual slot, or
/// no memory to record the window, is [`Errno::OutOfMemory`]
/// (deterministic exhaustion), a malformed
/// region or mapper config is [`Errno::OutOfRange`], and a page-table or
/// direct-map failure is [`Errno::BadAddress`].
fn mmio_errno(err: MmioError) -> Errno {
    match err {
        MmioError::NoVirtualSpace | MmioError::OutOfMemory => Errno::OutOfMemory,
        MmioError::InvalidRegion | MmioError::InvalidMapConfig => Errno::OutOfRange,
        MmioError::UnknownRegion => Errno::NotFound,
        MmioError::Held => Errno::DeviceOffline,
        MmioError::Busy => Errno::Busy,
        // A port that cannot keep memory a non-snooping master shares out of
        // the caches.
        MmioError::PageTable(PageTableError::Unsupported) => Errno::NotSupported,
        // `PageTable`, `DirectMap`, and any future (`#[non_exhaustive]`)
        // kind fail closed to a generic bad-address error.
        _ => Errno::BadAddress,
    }
}

/// Fold a [`DmaError`] onto a stable [`Errno`]: the frame allocator's own
/// refusal folds as every allocation's does ([`AllocError::as_errno`]:
/// exhaustion is [`Errno::OutOfMemory`], an addressing limit no RAM lies
/// below [`Errno::OutOfRange`]); a request beyond the max buddy order is
/// [`Errno::OutOfRange`]; a zero-length request is
/// [`Errno::LengthOutOfRange`]; a port unable to map memory for a device that
/// does not snoop is [`Errno::NotSupported`]; and a not-reachable frame or
/// other page-table refusal is [`Errno::BadAddress`] (fail closed).
pub(crate) fn dma_errno(err: DmaError) -> Errno {
    match err {
        DmaError::Alloc(alloc) => alloc.as_errno(),
        DmaError::ZeroSize => Errno::LengthOutOfRange,
        DmaError::SizeUnsupported | DmaError::OutOfReach => Errno::OutOfRange,
        // No custody behind the carve is an inert quarantine, not a caller
        // error.
        DmaError::NoCustody => Errno::NotImplemented,
        DmaError::DeviceGone => Errno::DeviceOffline,
        DmaError::CustodianMismatch => Errno::PermissionDenied,
        DmaError::KernelOwned | DmaError::GroupBusy => Errno::Busy,
        DmaError::Translation | DmaError::Unconfirmed => Errno::DeviceFault,
        DmaError::PageTable(PageTableError::Unsupported) => Errno::NotSupported,
        // `PageTable`, `DirectMap`, `UnknownBuffer`, `InvalidPoolConfig`, and
        // any future (`#[non_exhaustive]`) variant fail closed to a generic
        // bad-address error.
        _ => Errno::BadAddress,
    }
}

/// Fold a [`LiveSpaceError`] onto a stable [`Errno`].
pub(crate) fn live_errno(err: LiveSpaceError) -> Errno {
    match err {
        LiveSpaceError::Anon(anon) => anon_errno(anon),
        LiveSpaceError::Mmio(mmio) => mmio_errno(mmio),
        LiveSpaceError::Dma(dma) => dma_errno(dma),
        // `LiveSpaceError` is `#[non_exhaustive]`; fail closed.
        _ => Errno::BadAddress,
    }
}

/// The bytes `pages` pages hold.
fn page_bytes(pages: u64) -> usize {
    usize::try_from(pages)
        .unwrap_or(usize::MAX)
        .saturating_mul(PAGE_SIZE)
}

/// Run `op` on the live space of the process `arch`'s CPU is running.
fn in_live_space<A: SchedulerArch, T>(
    arch: &A,
    op: impl FnOnce(&mut dyn LiveUserSpace) -> Result<T, LiveSpaceError>,
) -> Result<T, Errno> {
    with_current_live_space(arch.current_cpu(), op)
        .ok_or(Errno::NotImplemented)?
        .map_err(live_errno)
}

/// [`in_live_space`] for a `draw` of `pages` frames, tried again while the
/// caches in `stats` can make up what the machine is short of. Making it up
/// may park the task onto another CPU, so each try reads its own.
fn drawn_in_live_space<A: SchedulerArch, T>(
    arch: &A,
    stats: &MemStats,
    pages: u64,
    mut draw: impl FnMut(&mut dyn LiveUserSpace) -> Result<T, LiveSpaceError>,
) -> Result<T, Errno> {
    stats.relieved(page_bytes(pages), || in_live_space(arch, &mut draw))
}

/// The production anonymous-memory producer: maps/unmaps `RW` anonymous
/// pages in the **calling task's own** live address space (`plans/SPAWN.md`
/// `SP5b` production form).
pub struct LiveMemMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    arch: &'static A,
    /// Whose caches make room for a draw the machine cannot spare.
    stats: &'static MemStats,
}

impl<A> LiveMemMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    /// Build the producer over the `'static` arch handle the CPU id is read
    /// from (the boot-leaked `KernelState` arch, exactly as
    /// [`crate::procwait::KernelProcessWait`]) and the caches `stats` lists.
    #[must_use]
    pub const fn new(arch: &'static A, stats: &'static MemStats) -> Self {
        Self { arch, stats }
    }
}

impl<A> MemMap for LiveMemMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    fn reserve(&self, len: usize, flags: MapFlags, addr_hint: u64) -> Result<u64, Errno> {
        let page_count = page_count_for(len).map_err(anon_errno)?;
        // Reserve address space only — no frame, no page-table entry. The
        // pages fault in one at a time (`map` below, from the anonymous
        // fault path), so a large `mem_map` never zeroes and commits
        // thousands of pages in one non-preemptible syscall. `FIXED` names
        // its own base; a non-`FIXED` request draws a base from this task's
        // own heap window (never a base guessed here that might collide with
        // the image, stack, or a granted device window).
        drawn_in_live_space(self.arch, self.stats, page_count, |space| {
            if flags.is_fixed() {
                space.reserve_anonymous_at(addr_hint, page_count)
            } else {
                space.reserve_anonymous(page_count)
            }
        })
    }

    fn commit(&self, pages: u64) -> Result<(), Errno> {
        // Reserve physical headroom for `pages` demand-paged pages whose
        // address space already exists (stack growth): commitment only, no
        // placement. Fails closed as a `Result` when the no-overcommit
        // budget cannot admit the growth, so the stack-fault path refuses
        // rather than killing the task on first touch.
        drawn_in_live_space(self.arch, self.stats, pages, |space| {
            space.commit_anonymous(pages)
        })
    }

    fn uncommit(&self, pages: u64) {
        // With no live space there was none to take headroom in.
        let _ = in_live_space(self.arch, |space| {
            space.uncommit_anonymous(pages);
            Ok(())
        });
    }

    fn map(&self, len: usize, flags: MapFlags, addr_hint: u64) -> Result<u64, Errno> {
        let page_count = page_count_for(len).map_err(anon_errno)?;
        // The single-page commit the anonymous and stack fault paths use to
        // back one reserved page with a fresh zeroed `RW|USER` frame. Always
        // `FIXED` (the faulting page's own base); a non-`FIXED` request asks
        // the live space's per-task heap-window allocator to choose a base
        // out of this task's own free user-VA.
        drawn_in_live_space(self.arch, self.stats, page_count, |space| {
            if flags.is_fixed() {
                space.map_anonymous(addr_hint, page_count)
            } else {
                space.map_anonymous_placed(page_count)
            }
        })
    }

    fn map_held(&self, page_va: u64, holds: &dyn Fn() -> bool) -> Result<(), Errno> {
        self.stats.relieved(PAGE_SIZE, || {
            with_current_live_space(self.arch.current_cpu(), |space| {
                if !holds() {
                    return Err(Errno::NotFound);
                }
                space
                    .map_anonymous(page_va, 1)
                    .map(drop)
                    .map_err(live_errno)
            })
            .ok_or(Errno::NotImplemented)?
        })
    }

    fn unmap(&self, base: u64, len: usize, retire: &mut dyn Retire) -> Result<(), Errno> {
        let page_count = page_count_for(len).map_err(anon_errno)?;
        in_live_space(self.arch, |space| {
            space.unmap_anonymous(base, page_count, retire)
        })
    }
}

/// The whole-page count a `len`-byte file mapping spans, rounded up.
///
/// The file-mapping length is 64-bit end to end (a mappable file may
/// exceed both `usize` and any 32-bit figure), so this is the `u64` form
/// of [`page_count_for`]; a zero length names nothing and fails closed.
fn file_page_count(len: u64) -> Result<u64, Errno> {
    if len == 0 {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(len.div_ceil(PAGE_SIZE as u64))
}

impl<A> FileMap for LiveMemMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    fn reserve(&self, len: u64) -> Result<u64, Errno> {
        let page_count = file_page_count(len)?;
        // Pure address-space reservation out of this task's own
        // file-mapping window; no frame moves until a fault lands.
        in_live_space(self.arch, |space| space.reserve_file_region(page_count))
    }

    fn map_page(&self, va: u64, contents: &[u8]) -> Result<(), Errno> {
        // The live space refuses an address outside every reserved file
        // region (`NotFound` after folding), so the fault path can never
        // materialise memory the task did not map.
        drawn_in_live_space(self.arch, self.stats, 1, |space| {
            space.map_file_page_at(va, contents)
        })
    }

    fn release(&self, base: u64, len: u64, retire: &mut dyn Retire) -> Result<u64, Errno> {
        let page_count = file_page_count(len)?;
        in_live_space(self.arch, |space| {
            space.release_file_region(base, page_count, retire)
        })
    }
}

/// The production MMIO-map facility: maps a validated, **granted** device
/// window into the calling driver task's own live address space
/// (`plans/PI.md` P10 chunk 5d-0). The handler has already resolved and
/// owner-checked the grant; this performs only
/// the page-table mechanism, guard-bracketed and caching-disabled.
pub struct LiveMmioMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    arch: &'static A,
}

impl<A> LiveMmioMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    /// Build the producer over the `'static` arch handle.
    #[must_use]
    pub const fn new(arch: &'static A) -> Self {
        Self { arch }
    }
}

impl<A> MmioMapFacility for LiveMmioMap<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    fn map_window(&self, phys_base: u64, len: usize, kind: MmioMemoryKind) -> Result<u64, Errno> {
        in_live_space(self.arch, |space| match kind {
            MmioMemoryKind::Device => space.map_device_window(phys_base, len),
            MmioMemoryKind::WriteBack => space.map_writeback_window(phys_base, len),
            MmioMemoryKind::WriteCombine => space.map_write_combining_window(phys_base, len),
        })
    }

    fn unmap_window(&self, base: u64, retire: &mut dyn Retire) -> Result<u64, Errno> {
        in_live_space(self.arch, |space| {
            let pages = space.unmap_device_window(base)?;
            let (first, _) = window_pages(base, 0);
            retire.retire(first, pages);
            Ok(pages)
        })
    }

    fn begin_reset(&self) -> Result<(), Errno> {
        in_live_space(self.arch, |space| space.begin_device_reset())
    }

    fn end_reset(&self, answered: bool) {
        let cpu = self.arch.current_cpu();
        let _ = with_current_live_space(cpu, |space| space.end_device_reset(answered));
    }
}

/// The production DMA-alloc facility: carves a coherent, guard-bracketed DMA
/// buffer into the calling driver task's own live address space
/// (`plans/PI.md` P10 chunk 5d-0). The handler has already resolved and
/// owner-checked the grant and validated its DMA constraint; this performs only the carve mechanism, bounded by the
/// grant's `addr_limit`.
pub struct LiveDmaAlloc<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    arch: &'static A,
    /// Whose caches make room for a carve the machine cannot spare.
    stats: &'static MemStats,
}

impl<A> LiveDmaAlloc<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    /// Build the producer over the `'static` arch handle and the caches
    /// `stats` lists.
    #[must_use]
    pub const fn new(arch: &'static A, stats: &'static MemStats) -> Self {
        Self { arch, stats }
    }
}

impl<A> DmaAllocFacility for LiveDmaAlloc<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    fn alloc(
        &self,
        len: usize,
        addr_limit: u64,
        custodian: DmaCustodian,
    ) -> Result<DmaCarve, Errno> {
        let pages = (len as u64).div_ceil(PAGE_SIZE as u64);
        // Untranslated, the carve is one block, which rounds the pages up.
        let pages = match custodian.translation() {
            Some(_) => pages,
            None => pages.checked_next_power_of_two().unwrap_or(pages),
        };
        drawn_in_live_space(self.arch, self.stats, pages, |space| {
            space.alloc_dma(len, addr_limit, custodian)
        })
        .map(|mapping| DmaCarve {
            cpu_va: mapping.cpu_va,
            device_addr: mapping.device_addr,
            len: mapping.len as u64,
        })
    }

    fn free(&self, cpu_va: u64, retire: &mut dyn Retire) -> Result<usize, Errno> {
        in_live_space(self.arch, |space| space.free_dma(cpu_va, retire))
    }
}

/// The production shared-memory facility: allocates, zeroes, maps, and frees
/// cross-process shared-memory regions over the kernel frame allocator and
/// the calling task's own live address space (`plans/USB.md`).
///
/// `arch` is read for the current CPU (the slot the calling task's live
/// space the *mapping* lands in is published on, exactly like
/// [`LiveMmioMap`]); `frames` is the kernel allocator the region's
/// physically-contiguous backing is drawn from and returned to; `physmap` is
/// the kernel direct map the region's frames are cleared through on free, and
/// on allocation where they are not known to read as zeros. Clearing through
/// the direct map (not a user mapping) is what makes the last-reference free's
/// zero-on-free hold even when the task whose teardown drops it is a kernel
/// thread with no live address space (a hot-removed driver torn down by the
/// device manager).
pub struct LiveSharedMem<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    arch: &'static A,
    frames: &'static FrameAllocator,
    physmap: &'static (dyn PhysMap + Sync),
    /// Whose caches make room for a region the machine cannot spare.
    stats: &'static MemStats,
}

impl<A> LiveSharedMem<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    /// Build the producer over the `'static` arch handle, the kernel frame
    /// allocator, the kernel direct physical map, and the caches `stats`
    /// lists.
    ///
    /// `physmap` is the kernel-privileged view of all RAM; the facility clears
    /// a region's frames through it, independent of
    /// any user mapping, so the zero-on-free guarantee holds even when the
    /// task whose teardown frees the region's last reference is a kernel
    /// thread with no live address space (a driver-store unload).
    #[must_use]
    pub const fn new(
        arch: &'static A,
        frames: &'static FrameAllocator,
        physmap: &'static (dyn PhysMap + Sync),
        stats: &'static MemStats,
    ) -> Self {
        Self {
            arch,
            frames,
            physmap,
            stats,
        }
    }

    /// `pages` frames from `phys_base` as the kernel direct map reaches them,
    /// with their length in bytes.
    fn reach(&self, phys_base: u64, pages: u64) -> Option<(core::ptr::NonNull<u8>, usize)> {
        let len = usize::try_from(pages).ok()?.checked_mul(PAGE_SIZE)?;
        Some((self.physmap.translate(PhysAddr::new(phys_base), len)?, len))
    }

    /// `drawn` reading as zeros, before any mapping can show what its frames
    /// held; [`Errno::BadAddress`], and `drawn` given back, where the direct map
    /// cannot reach it.
    ///
    /// A region is as long as its caller asked, so the CPU is given up between
    /// pieces of it to a task it is owed to. For a device that does not snoop
    /// each piece is cleaned to memory too, known clear or not: its zeros may
    /// lie in a cache, to be written back over what the device writes later.
    fn cleared(&self, drawn: Pooled<Chunks>, memory: SharedMemory) -> Result<Chunks, Errno> {
        let settle = |base, len| {
            if memory == SharedMemory::DmaCoherent {
                self.physmap.clean_invalidate(base, len);
            }
            let _ = crate::preempt::yield_if_owed();
        };
        match self.frames.zeroed(self.physmap, drawn, settle) {
            Ok(blocks) => Ok(blocks.into_inner()),
            Err(unreached) => {
                let _ = self.frames.free(unreached);
                Err(Errno::BadAddress)
            }
        }
    }

    /// A cleared backing of `pages` frames as blocks largest first, each
    /// drawn as large as the free frames allow; [`Errno::BadAddress`] where
    /// the direct map cannot reach one to clear it.
    fn chunks(
        &self,
        class: MemoryClass,
        pages: u64,
        memory: SharedMemory,
        ceiling: Option<PhysAddr>,
    ) -> Result<Vec<SharedChunk>, Errno> {
        if pages == 0 {
            return Err(Errno::LengthOutOfRange);
        }
        let drawn = self.stats.relieved(page_bytes(pages), || {
            self.frames
                .alloc_chunks_user(class, pages, ceiling)
                .map_err(AllocError::as_errno)
        })?;
        let mut chunks: Vec<SharedChunk> = Vec::new();
        if chunks.try_reserve_exact(drawn.len()).is_err() {
            let _ = self.frames.free(drawn);
            return Err(Errno::OutOfMemory);
        }
        let blocks = self.cleared(drawn, memory)?;
        let mut start = 0;
        chunks.extend(blocks.iter().map(|&FrameBlock { frame, order }| {
            let chunk = SharedChunk {
                phys_base: frame.start().as_u64(),
                order,
                pages: 1u64 << order,
                start,
            };
            start += chunk.pages;
            chunk
        }));
        Ok(chunks)
    }
}

impl<A> SharedMemFacility for LiveSharedMem<A>
where
    A: SchedulerArch + Send + Sync + 'static,
{
    fn window_room(&self, pages: u64) -> Result<(), Errno> {
        let cpu = self.arch.current_cpu();
        match with_current_live_space(cpu, |space| space.shared_room(pages)) {
            Some(true) => Ok(()),
            Some(false) => Err(live_errno(LiveSpaceError::Mmio(MmioError::NoVirtualSpace))),
            None => Err(Errno::NotImplemented),
        }
    }

    fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
        self.chunks(MemoryClass::UserAnon, pages, SharedMemory::Cacheable, None)
    }

    fn alloc_dma_region(
        &self,
        pages: u64,
        backing: DmaBacking,
        coherence: DmaCoherence,
    ) -> Result<Vec<SharedChunk>, Errno> {
        let memory = SharedMemory::dma(coherence);
        // The device would read what the frames held before, their zeros still
        // in a cache.
        if memory == SharedMemory::DmaCoherent && !self.physmap.cleans_caches() {
            return Err(Errno::NotSupported);
        }
        let limit = match backing {
            DmaBacking::Scattered { output_limit } => {
                let ceiling = (output_limit != u64::MAX).then_some(PhysAddr::new(output_limit));
                return self.chunks(MemoryClass::Dma, pages, memory, ceiling);
            }
            DmaBacking::Contiguous { limit } => limit,
        };
        let order = pages
            .checked_next_power_of_two()
            .filter(|_| pages != 0)
            .map(u64::trailing_zeros)
            .filter(|&order| order <= MAX_ORDER)
            .ok_or(Errno::LengthOutOfRange)?;
        let mut chunks = Vec::new();
        chunks
            .try_reserve_exact(1)
            .map_err(|_| Errno::OutOfMemory)?;
        let ceiling = (limit != 0).then_some(PhysAddr::new(limit));
        let block = self.stats.relieved(page_bytes(1 << order), || {
            self.frames
                .alloc_order_under_user(MemoryClass::Dma, order, ceiling)
                .map_err(AllocError::as_errno)
        })?;
        let chunk = SharedChunk {
            phys_base: block.frame.start().as_u64(),
            order,
            pages,
            start: 0,
        };
        self.cleared(block.into_chunks(), memory)?;
        chunks.push(chunk);
        Ok(chunks)
    }

    fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
        // Project the chunk list onto the `(phys_base, pages)` list the live
        // space maps into one contiguous virtual window.
        let mut list: Vec<(u64, u64)> = Vec::new();
        if list.try_reserve_exact(chunks.len()).is_err() {
            return Err(Errno::OutOfMemory);
        }
        for c in chunks {
            list.push((c.phys_base, c.pages));
        }
        in_live_space(self.arch, |space| space.map_shared_chunks(&list, memory))
    }

    fn unmap_region(&self, base: u64, len: usize, retire: &mut dyn Retire) -> Result<(), Errno> {
        in_live_space(self.arch, |space| {
            space.unmap_shared(base, len)?;
            retire.retire(base, pages_spanning(len as u64));
            Ok(())
        })
    }

    fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>) {
        // Cleared through the direct map, so even a kernel-thread teardown with
        // no live address space frees nothing that still holds the region's
        // bytes: a block the map cannot reach stays allocated.
        let by_its_word = device.filter(|device| device.translation().is_none());
        for block in chunks.iter().map(SharedChunk::block) {
            let _ = match by_its_word {
                Some(device) => scrub(self.physmap, device.coherence(), block)
                    .is_ok_and(|block| self.frames.free(block).is_ok()),
                None => self.frames.free_cleared(self.physmap, block),
            };
        }
    }

    fn surrender_region(&self, chunks: &[SharedChunk], custodian: &DmaCustodian) {
        for block in chunks.iter().map(SharedChunk::block) {
            // Custody keeps the block allocated and scrubs it again before any
            // free, so what this zeroing buys is a device fetching zeros.
            let _ = scrub(self.physmap, custodian.coherence(), block);
            custodian
                .custody()
                .hold(custodian.node, custodian.generation, block);
        }
    }

    fn clean_region(&self, phys: u64, len: usize) -> Result<(), Errno> {
        if !self.physmap.cleans_caches() {
            return Err(Errno::NotSupported);
        }
        let base = PhysAddr::new(phys);
        // The direct map drops a range it does not cover in silence.
        self.physmap.translate(base, len).ok_or(Errno::BadAddress)?;
        self.physmap.clean_invalidate(base, len);
        Ok(())
    }

    fn kernel_window(&self, chunk: &SharedChunk) -> Option<core::ptr::NonNull<u8>> {
        self.reach(chunk.phys_base, chunk.pages)
            .map(|(base, _)| base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use alloc::sync::Arc;
    use std::boxed::Box;

    use tairix_kernel_mem::Unpublished;

    use crate::kthread::publish_live_space_for_test;
    use crate::procspace::ProcessSpace;
    use crate::test_arch::TestArch;
    use crate::test_cache::promise_all_but;
    use crate::test_live::{FakeLive, DMA_PHYS, FILE_BASE, FILE_RESIDENT, PLACED_BASE};

    /// A window the mapper had no memory to record is reported as want of
    /// memory, not as a bad address.
    #[test]
    fn a_window_with_no_room_to_record_is_out_of_memory() {
        assert_eq!(mmio_errno(MmioError::OutOfMemory), Errno::OutOfMemory);
        assert_eq!(mmio_errno(MmioError::NoVirtualSpace), Errno::OutOfMemory);
        assert_eq!(mmio_errno(MmioError::DirectMap), Errno::BadAddress);
    }

    /// A window refused while its device is held reads as the device being
    /// offline, one refused while it resets as busy.
    #[test]
    fn a_window_refused_for_its_device_s_reset_says_which() {
        assert_eq!(mmio_errno(MmioError::Held), Errno::DeviceOffline);
        assert_eq!(mmio_errno(MmioError::Busy), Errno::Busy);
    }

    /// Each refusal of an anonymous mapping reaches the program as its
    /// stable errno: a placement outside the user address space reads as out
    /// of range, as a misaligned one does.
    #[test]
    fn every_anonymous_refusal_folds_onto_its_stable_errno() {
        for (refusal, errno) in [
            (AnonError::ZeroLength, Errno::LengthOutOfRange),
            (AnonError::Unaligned, Errno::OutOfRange),
            (AnonError::Overflow, Errno::OutOfRange),
            (AnonError::OutsideUserSpace, Errno::OutOfRange),
            (AnonError::OutOfMemory, Errno::OutOfMemory),
            (AnonError::NotMapped, Errno::NotFound),
            (AnonError::Overlap, Errno::AlreadyExists),
            (
                AnonError::Map(PageTableError::AlreadyMapped),
                Errno::AlreadyExists,
            ),
            (AnonError::InstructionFence, Errno::DeviceFault),
            (AnonError::PhysUnmapped, Errno::BadAddress),
        ] {
            assert_eq!(anon_errno(refusal), errno, "{refusal:?}");
        }
    }

    /// A port that cannot map memory for a device that does not snoop says
    /// so, rather than reporting the carve's address bad.
    #[test]
    fn an_unmappable_memory_type_is_not_supported() {
        assert_eq!(
            dma_errno(DmaError::PageTable(PageTableError::Unsupported)),
            Errno::NotSupported
        );
        assert_eq!(
            mmio_errno(MmioError::PageTable(PageTableError::Unsupported)),
            Errno::NotSupported
        );
        assert_eq!(
            dma_errno(DmaError::PageTable(PageTableError::AlreadyMapped)),
            Errno::BadAddress
        );
    }

    /// Frames a device's unit cannot name are out of range, where a unit that
    /// refuses to map what it can is a fault.
    #[test]
    fn frames_out_of_a_device_s_reach_are_not_its_fault() {
        assert_eq!(dma_errno(DmaError::OutOfReach), Errno::OutOfRange);
        assert_eq!(dma_errno(DmaError::Translation), Errno::DeviceFault);
    }

    /// A `TestArch` reporting `cpu`, leaked to the `'static` shape the
    /// producers hold (mirroring the boot-global arch handle).
    fn arch_at(cpu: u32) -> &'static TestArch {
        crate::forever(Box::new(TestArch::on_cpu(cpu)))
    }

    /// A machine with no caches and no gauge of its memory, so what is refused
    /// stays refused.
    fn no_caches() -> &'static MemStats {
        crate::forever(Box::new(MemStats::new()))
    }

    /// Wrap `fake` in the refcounted [`ProcessSpace`]
    /// [`publish_live_space_for_test`] publishes — the same shape a process's
    /// threads hold for their whole lives — returning the handle to publish and
    /// a raw pointer to inspect the recording after the producer call (the
    /// space's lock is released by then; single-threaded).
    ///
    /// The `FakeLive` stays boxed inside the space, so its address is stable
    /// for as long as the publication's guard holds the handle alive.
    fn shared_fake() -> (Arc<ProcessSpace>, *const FakeLive) {
        shared_fake_with(FakeLive::default())
    }

    fn shared_fake_with(fake: FakeLive) -> (Arc<ProcessSpace>, *const FakeLive) {
        let boxed = Box::new(fake);
        let ptr: *const FakeLive = &raw const *boxed;
        (Arc::new(ProcessSpace::for_test(boxed)), ptr)
    }

    const PAGE: usize = 4096;

    /// Where simulated RAM begins.
    const SIM_BASE: u64 = 16 * PAGE as u64;

    /// A frame allocator over `pages` pages of simulated RAM from
    /// [`SIM_BASE`], and a direct map reaching them.
    fn simulated_ram(
        pages: usize,
    ) -> (
        &'static FrameAllocator,
        &'static tairix_kernel_mem::SimPhysMap,
    ) {
        use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, RegionKind, SimPhysMap};
        let base = PhysAddr::new(SIM_BASE);
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: base,
            length: (pages * PAGE) as u64,
        });
        (
            crate::forever(Box::new(FrameAllocator::new(&map).expect("allocator"))),
            crate::forever(Box::new(SimPhysMap::new(base, pages * PAGE))),
        )
    }

    #[test]
    fn mem_map_routes_a_fixed_request_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        let base = 0x4000;
        let got = producer.map(2 * PAGE, MapFlags::FIXED, base);
        assert_eq!(got, Ok(base));
        // The producer rounded the byte length to a page count and forwarded
        // the FIXED base unchanged.
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.anon_maps, std::vec![(base, 2)]);
    }

    #[test]
    fn mem_map_unmap_routes_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(producer.unmap(0x4000, PAGE, &mut Unpublished), Ok(()));
        // SAFETY: see above.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.anon_unmaps, std::vec![(0x4000, 1)]);
    }

    #[test]
    fn mem_map_non_fixed_routes_to_the_placement_allocator() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        // A non-`FIXED` request asks the live space to choose the base; the
        // `addr_hint` is ignored, and the placed base flows back unchanged.
        let got = producer.map(2 * PAGE, MapFlags::empty(), 0xDEAD_0000);
        assert_eq!(got, Ok(PLACED_BASE));
        // The producer routed to `map_anonymous_placed` (page count only),
        // never the `FIXED` `map_anonymous`.
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.anon_placed, std::vec![2]);
        assert!(recorded.anon_maps.is_empty());
    }

    #[test]
    fn mem_map_reserve_non_fixed_routes_to_the_placement_reservation() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        // A non-`FIXED` `mem_map` reserves address space only (no eager
        // commit); the placed base flows back unchanged.
        let got = MemMap::reserve(&producer, 2 * PAGE, MapFlags::empty(), 0xDEAD_0000);
        assert_eq!(got, Ok(PLACED_BASE));
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.anon_reserves, std::vec![2]);
        // A reservation never eagerly maps.
        assert!(recorded.anon_maps.is_empty());
        assert!(recorded.anon_placed.is_empty());
    }

    #[test]
    fn mem_map_reserve_fixed_routes_to_the_placed_reservation() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        let base = 0x4000;
        let got = MemMap::reserve(&producer, 2 * PAGE, MapFlags::FIXED, base);
        assert_eq!(got, Ok(base));
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.anon_reserves_at, std::vec![(base, 2)]);
        assert!(recorded.anon_maps.is_empty());
    }

    #[test]
    fn mem_map_with_no_published_space_fails_closed_for_a_non_fixed_request() {
        let cpu = crate::test_boot::claim_cpu();
        // No live space published on this CPU: a non-`FIXED` placement must
        // also fail closed rather than fabricating a base.
        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(
            producer.map(PAGE, MapFlags::empty(), 0),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn mem_map_with_no_published_space_fails_closed() {
        let cpu = crate::test_boot::claim_cpu();
        // No live space published on this CPU: the producer must not map
        // anything (a task spawned without a retained space).
        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(
            producer.map(PAGE, MapFlags::FIXED, 0x4000),
            Err(Errno::NotImplemented)
        );
    }

    /// A stack grown over a page something else had backed gives that page's
    /// headroom back, in the space a process really runs in.
    #[test]
    fn growth_over_a_page_already_there_leaves_no_headroom_promised() {
        static RAM: crate::procspace::TestRam = crate::procspace::TestRam::new();
        let space = Arc::new(ProcessSpace::for_test(
            crate::procspace::host_test_space_over(&RAM, None),
        ));
        let frames = RAM.frames();
        let cpu = crate::test_boot::claim_cpu();
        let published = publish_live_space_for_test(cpu, Arc::clone(&space));
        let base = space
            .with(|live| live.reserve_anonymous_growable(4))
            .expect("the window has room");
        let page = |index: u64| base + index * PAGE as u64;
        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        let mut told = Vec::new();
        let mut backed = |page| told.push(page);
        assert_eq!(producer.grow_down(page(2), 1, &mut backed), Ok(()));
        assert_eq!(producer.grow_down(base, 4, &mut backed), Ok(()));
        assert_eq!(told, [page(2), page(3), page(2), page(1), page(0)]);
        assert_eq!(frames.committed_frames(), 0);
        // Where no space is published there is none to give it back to.
        drop(published);
        producer.uncommit(1);
        assert_eq!(frames.committed_frames(), 0);
    }

    #[test]
    fn mem_map_folds_an_out_of_memory_error() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, _ptr) = shared_fake_with(FakeLive {
            next: Some(LiveSpaceError::Anon(AnonError::OutOfMemory)),
            ..FakeLive::default()
        });
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(
            producer.map(PAGE, MapFlags::FIXED, 0x4000),
            Err(Errno::OutOfMemory)
        );
    }

    #[test]
    fn file_map_reserve_routes_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        // The byte length rounds up to whole pages; the reserved base flows
        // back unchanged.
        assert_eq!(FileMap::reserve(&producer, PAGE as u64 + 1), Ok(FILE_BASE));
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.file_reserves, std::vec![2]);
    }

    #[test]
    fn file_map_page_and_release_route_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(producer.map_page(FILE_BASE, &[7; 12]), Ok(()));
        assert_eq!(
            producer.release(FILE_BASE, 4 * PAGE as u64, &mut Unpublished),
            Ok(FILE_RESIDENT)
        );
        // SAFETY: see above.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.file_page_maps, std::vec![(FILE_BASE, 12)]);
        assert_eq!(recorded.file_releases, std::vec![(FILE_BASE, 4)]);
    }

    #[test]
    fn file_map_with_no_published_space_fails_closed() {
        let cpu = crate::test_boot::claim_cpu();
        // No live space published on this CPU: every file-mapping operation
        // announces the inert interface rather than pretending anything was
        // reserved, backed, or freed. A zero length is refused before the
        // space is even consulted.
        let producer = LiveMemMap::new(arch_at(cpu), no_caches());
        assert_eq!(
            FileMap::reserve(&producer, PAGE as u64),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            producer.map_page(0xF000_0000, &[1]),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            producer.release(0xF000_0000, PAGE as u64, &mut Unpublished),
            Err(Errno::NotImplemented)
        );
        assert_eq!(FileMap::reserve(&producer, 0), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn mmio_map_routes_a_granted_window_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMmioMap::new(arch_at(cpu));
        let va = producer.map_window(0xFE98_0000, 0x4000, MmioMemoryKind::Device);
        assert_eq!(va, Ok(0x9000_1000));
        // SAFETY: see above.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.device_maps, std::vec![(0xFE98_0000, 0x4000)]);
        // A device window never takes either memory path.
        assert!(recorded.write_combining_maps.is_empty());
        assert!(recorded.writeback_maps.is_empty());
    }

    #[test]
    fn mmio_map_routes_a_write_combining_framebuffer_to_the_scanout_path() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMmioMap::new(arch_at(cpu));
        let va = producer.map_window(0x8000_0000, 0x30_0000, MmioMemoryKind::WriteCombine);
        assert_eq!(va, Ok(0x9000_2000));
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        // A framebuffer grant takes the scan-out (Normal-NC) path, never the
        // strongly-ordered device path.
        assert_eq!(
            recorded.write_combining_maps,
            std::vec![(0x8000_0000, 0x30_0000)]
        );
        assert!(recorded.device_maps.is_empty());
    }

    #[test]
    fn mmio_map_routes_a_memory_region_to_the_write_back_path_and_unmaps_it() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMmioMap::new(arch_at(cpu));
        let va = producer.map_window(0x1_0000_0000, 0x2000, MmioMemoryKind::WriteBack);
        assert_eq!(va, Ok(0x9000_3000));
        assert_eq!(producer.unmap_window(0x9000_3000, &mut Unpublished), Ok(1));
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(recorded.writeback_maps, std::vec![(0x1_0000_0000, 0x2000)]);
        assert_eq!(recorded.window_unmaps, std::vec![0x9000_3000]);
        assert!(recorded.device_maps.is_empty());
    }

    /// What is unmapped leaves the copy path's view while the space is still
    /// held, before a sibling can have mapped anything there; what is refused
    /// leaves nothing.
    #[test]
    fn what_is_unmapped_leaves_the_snapshot_before_the_space_is_let_go() {
        /// The runs retired, each while `space` was held.
        struct Retired<'a> {
            space: &'a ProcessSpace,
            runs: Vec<(u64, u64)>,
        }
        impl Retire for Retired<'_> {
            fn retire(&mut self, base: u64, pages: u64) {
                assert!(self.space.is_held());
                self.runs.push((base, pages));
            }
            fn restore(
                &mut self,
                _: tairix_kernel_mem::Page,
                _: tairix_kernel_mem::Frame,
                _: tairix_kernel_mem::MapFlags,
            ) {
                unreachable!("an unmap undoes nothing");
            }
        }

        type Unmap<'a> = &'a dyn Fn(&mut dyn Retire) -> Result<(), Errno>;

        const BASE: u64 = 0x9000_1000;
        let cpu = crate::test_boot::claim_cpu();
        let (frames, physmap) = simulated_ram(16);
        let shared = LiveSharedMem::new(arch_at(cpu), frames, physmap, no_caches());
        let windows = LiveMmioMap::new(arch_at(cpu));
        // A window's base keeps its registers' offset into their first page.
        let region = |retire: &mut dyn Retire| shared.unmap_region(BASE, 3 * PAGE + 1, retire);
        let window = |retire: &mut dyn Retire| windows.unmap_window(BASE + 0x200, retire).map(drop);
        let unmaps: [(Unmap<'_>, u64); 2] = [(&region, 4), (&window, 1)];
        for (unmap, pages) in unmaps {
            for refused in [false, true] {
                let next = refused.then_some(LiveSpaceError::Mmio(MmioError::UnknownRegion));
                let (space, _) = shared_fake_with(FakeLive {
                    next,
                    ..FakeLive::default()
                });
                let _guard = publish_live_space_for_test(cpu, Arc::clone(&space));
                let mut retired = Retired {
                    space: &space,
                    runs: Vec::new(),
                };
                assert_eq!(unmap(&mut retired).is_err(), refused);
                let left: &[(u64, u64)] = if refused { &[] } else { &[(BASE, pages)] };
                assert_eq!(retired.runs, left);
            }
        }
    }

    #[test]
    fn mmio_unmap_folds_a_window_that_was_never_mapped_to_not_found() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, _ptr) = shared_fake_with(FakeLive {
            next: Some(LiveSpaceError::Mmio(MmioError::UnknownRegion)),
            ..FakeLive::default()
        });
        let _guard = publish_live_space_for_test(cpu, fake);
        let producer = LiveMmioMap::new(arch_at(cpu));
        assert_eq!(
            producer.unmap_window(0x9000_3000, &mut Unpublished),
            Err(Errno::NotFound)
        );
    }

    #[test]
    fn mmio_map_with_no_published_space_fails_closed() {
        let cpu = crate::test_boot::claim_cpu();
        let producer = LiveMmioMap::new(arch_at(cpu));
        assert_eq!(
            producer.map_window(0xFE98_0000, 0x4000, MmioMemoryKind::Device),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn mmio_map_folds_a_no_virtual_space_error() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, _ptr) = shared_fake_with(FakeLive {
            next: Some(LiveSpaceError::Mmio(MmioError::NoVirtualSpace)),
            ..FakeLive::default()
        });
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveMmioMap::new(arch_at(cpu));
        assert_eq!(
            producer.map_window(0xFE98_0000, 0x4000, MmioMemoryKind::Device),
            Err(Errno::OutOfMemory)
        );
    }

    #[test]
    fn dma_alloc_routes_a_carve_to_the_current_live_space() {
        let cpu = crate::test_boot::claim_cpu();
        let (fake, ptr) = shared_fake();
        let _guard = publish_live_space_for_test(cpu, fake);

        let producer = LiveDmaAlloc::new(arch_at(cpu), no_caches());
        let carve = producer.alloc(2 * PAGE, 0x4000_0000, test_custodian());
        // The CPU VA, the physical-base-as-device-address and the backing
        // length flow back from the live space unchanged.
        assert_eq!(
            carve,
            Ok(DmaCarve {
                cpu_va: 0xD000_2000,
                device_addr: DMA_PHYS,
                len: 2 * PAGE as u64,
            })
        );
        // SAFETY: the producer's `&mut` has ended; single-threaded read.
        let recorded = unsafe { &*ptr };
        assert_eq!(
            recorded.dma_allocs,
            std::vec![(2 * PAGE, 0x4000_0000, TEST_NODE, TEST_GENERATION)],
            "the custodian reaches the space unchanged"
        );
    }

    #[test]
    fn a_carve_for_a_device_that_is_gone_is_refused_as_offline() {
        /// A tree that still holds only [`LIVE_NODE`].
        struct OneNodeTree;
        impl crate::hwtree::HwNodeLiveness for OneNodeTree {
            fn is_live(&self, node_id: u32) -> bool {
                node_id == LIVE_NODE
            }
        }
        const LIVE_NODE: u32 = TEST_NODE + 1;
        let cpu = crate::test_boot::claim_cpu();
        let (frames, physmap) = simulated_ram(16);
        let quarantine: &'static crate::dmaquarantine::DmaQuarantine = crate::forever(Box::new(
            crate::dmaquarantine::DmaQuarantine::new(frames, physmap, &OneNodeTree),
        ));
        let _guard = publish_live_space_for_test(
            cpu,
            Arc::new(ProcessSpace::for_test(crate::procspace::host_test_space!())),
        );
        let producer = LiveDmaAlloc::new(arch_at(cpu), no_caches());
        let custodian = |node| {
            DmaCustodian::untranslated(
                node,
                TEST_GENERATION,
                quarantine,
                tairix_abi::DmaCoherence::Snooped,
            )
        };

        assert_eq!(
            producer.alloc(PAGE, 0, custodian(TEST_NODE)),
            Err(Errno::DeviceOffline)
        );
        assert_eq!(quarantine.tracked_nodes(), 0, "no custody was opened");
        assert!(
            producer.alloc(PAGE, 0, custodian(LIVE_NODE)).is_ok(),
            "the same space carves for a node the tree still holds"
        );
    }

    /// A region whose frames the direct map cannot reach is never handed out,
    /// and a block of one is never freed still holding what it held.
    #[test]
    fn a_region_the_direct_map_cannot_scrub_is_refused_and_never_freed() {
        let (frames, reachable) = simulated_ram(16);
        // A direct map over other memory: none of these frames is in it.
        let elsewhere: &'static tairix_kernel_mem::SimPhysMap = crate::forever(Box::new(
            tairix_kernel_mem::SimPhysMap::new(PhysAddr::new(64 * PAGE as u64), PAGE),
        ));
        let cpu = crate::test_boot::claim_cpu();
        let blind = LiveSharedMem::new(arch_at(cpu), frames, elsewhere, no_caches());
        let free = frames.free_frames();
        assert_eq!(blind.alloc_region(3), Err(Errno::BadAddress));
        assert_eq!(
            blind.alloc_dma_region(
                3,
                DmaBacking::Scattered {
                    output_limit: u64::MAX
                },
                DmaCoherence::Snooped
            ),
            Err(Errno::BadAddress)
        );
        assert_eq!(
            blind.alloc_dma_region(
                2,
                DmaBacking::Contiguous { limit: 0 },
                DmaCoherence::Snooped
            ),
            Err(Errno::BadAddress)
        );
        assert_eq!(frames.free_frames(), free, "nothing drawn stays out");

        let seeing = LiveSharedMem::new(arch_at(cpu), frames, reachable, no_caches());
        let chunks = seeing.alloc_region(2).expect("reachable frames");
        blind.free_region(&chunks, None);
        assert_eq!(
            frames.free_frames(),
            free - 2,
            "a block it could not scrub stays allocated"
        );
        seeing.free_region(&chunks, None);
        assert_eq!(frames.free_frames(), free);
    }

    /// `frames` with a cache registered holding `cached` pages of it, and the
    /// rest of what it can spare promised away.
    fn spent_machine(
        frames: &'static FrameAllocator,
        cached: usize,
    ) -> (
        &'static MemStats,
        Arc<crate::SleepLock<crate::test_cache::Hoard>>,
    ) {
        let stats: &'static MemStats = crate::forever(Box::new(MemStats::new()));
        stats.system_pressure(frames);
        let class = tairix_reclaim::ReclaimClass::CleanFileData;
        let hoard = crate::test_cache::Hoard::registered(stats, class, frames, cached);
        promise_all_but(frames, 0);
        (stats, hoard)
    }

    /// Every draw for a process that the machine cannot spare is met from the
    /// kernel's caches, and refused only once they hold too little.
    ///
    /// Regression: each was refused at once, however much the caches held, so
    /// a program short of a few pages stayed short for as long as nothing
    /// happened to use the caches.
    #[test]
    fn every_draw_for_a_process_is_met_from_the_caches_before_it_is_refused() {
        type Draw<'a> = (&'a str, &'a dyn Fn() -> Result<(), Errno>);
        const PAGES: usize = 100;
        let frames = crate::test_cache::counted_ram(4096);
        let (stats, hoard) = spent_machine(frames, 1200);
        let cpu = crate::test_boot::claim_cpu();
        let space = FakeLive {
            machine: Some(frames),
            ..FakeLive::default()
        };
        let _guard = publish_live_space_for_test(cpu, shared_fake_with(space).0);
        let mem = LiveMemMap::new(arch_at(cpu), stats);
        let dma = LiveDmaAlloc::new(arch_at(cpu), stats);
        let (placed, fixed) = (MapFlags::empty(), MapFlags::FIXED);
        let draws: [Draw<'_>; 8] = [
            ("reserve", &|| {
                MemMap::reserve(&mem, PAGES * PAGE, placed, 0).map(drop)
            }),
            ("reserve at an address", &|| {
                MemMap::reserve(&mem, PAGES * PAGE, fixed, 0x4000).map(drop)
            }),
            ("stack growth", &|| mem.commit(PAGES as u64)),
            ("a touched page", &|| mem.map(PAGE, fixed, 0x4000).map(drop)),
            ("an eager mapping", &|| {
                mem.map(PAGES * PAGE, placed, 0).map(drop)
            }),
            ("a held page", &|| mem.map_held(0x4000, &|| true)),
            ("a file page", &|| mem.map_page(0x4000, &[7])),
            ("a device's carve", &|| {
                dma.alloc(PAGES * PAGE, 0, test_custodian()).map(drop)
            }),
        ];
        for (what, draw) in draws {
            let held = hoard.lock().pages();
            assert_eq!(draw(), Ok(()), "{what}");
            assert!(hoard.lock().pages() < held, "{what} was short of memory");
            promise_all_but(frames, 0);
        }
        let left = hoard.lock().pages();
        assert!(left > 0);
        assert_eq!(draws[0].1(), Ok(()));
        while hoard.lock().pages() > 0 {
            promise_all_but(frames, 0);
            assert_eq!(mem.commit(1), Ok(()));
        }
        promise_all_but(frames, 0);
        for (what, draw) in draws {
            assert_eq!(draw(), Err(Errno::OutOfMemory), "{what}");
        }
    }

    /// Shared and device regions the machine cannot spare are met from the
    /// kernel's caches too, one unbroken block included.
    #[test]
    fn a_region_the_machine_cannot_spare_is_met_from_the_caches() {
        let (frames, physmap) = simulated_ram(1024);
        let (stats, hoard) = spent_machine(frames, 600);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            stats,
        );
        let scattered = DmaBacking::Scattered {
            output_limit: u64::MAX,
        };
        let contiguous = DmaBacking::Contiguous { limit: 0 };
        for (what, region) in [
            ("shared", shared.alloc_region(100)),
            ("scattered", {
                promise_all_but(frames, 0);
                shared.alloc_dma_region(100, scattered, DmaCoherence::Snooped)
            }),
            ("contiguous", {
                promise_all_but(frames, 0);
                shared.alloc_dma_region(64, contiguous, DmaCoherence::Snooped)
            }),
        ] {
            let pages: u64 = region.expect(what).iter().map(|chunk| chunk.pages).sum();
            assert!(pages >= 64, "{what}");
        }
        assert!(hoard.lock().pages() <= 600 - 264);
        promise_all_but(frames, 0);
        assert_eq!(
            shared.alloc_region(600),
            Err(Errno::OutOfMemory),
            "more than the caches hold"
        );
    }

    /// A region a process asks for is admitted against the kernel's reserve
    /// before a frame is drawn, so no request can take what the kernel keeps.
    #[test]
    fn a_region_is_refused_before_it_could_take_the_kernel_s_reserve() {
        const RAM_PAGES: usize = 256;
        let (frames, physmap) = simulated_ram(RAM_PAGES);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            no_caches(),
        );
        let reserve = frames.reserve_frames();
        assert!(reserve > 0);
        let free = frames.free_frames();
        let spare = u64::try_from(free - reserve).unwrap();
        for draw in [
            shared.alloc_region(spare + 1),
            shared.alloc_dma_region(
                spare + 1,
                DmaBacking::Scattered {
                    output_limit: u64::MAX,
                },
                DmaCoherence::Snooped,
            ),
            shared.alloc_dma_region(
                RAM_PAGES as u64,
                DmaBacking::Contiguous { limit: 0 },
                DmaCoherence::Snooped,
            ),
        ] {
            assert_eq!(draw, Err(Errno::OutOfMemory));
        }
        assert_eq!(frames.free_frames(), free);
        assert_eq!(frames.committed_frames(), 0, "every admission was returned");
        let chunks = shared
            .alloc_region(spare)
            .expect("what the machine can spare");
        assert_eq!(frames.free_frames(), reserve);
        assert_eq!(frames.committed_frames(), 0, "the draw spent its admission");
        shared.free_region(&chunks, None);
        assert_eq!(frames.free_frames(), free);
    }

    /// A device region is scrubbed and charged to the DMA class, scattered
    /// below its unit's reach as the frames give or one block under a limit,
    /// and freed back whole.
    #[test]
    fn a_device_region_is_charged_to_dma_and_freed_back() {
        use tairix_kernel_mem::MemoryClass;
        let base = PhysAddr::new(SIM_BASE);
        let (frames, physmap) = simulated_ram(64);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            no_caches(),
        );
        let dma = || frames.snapshot().class[MemoryClass::Dma as usize];
        let free = frames.free_frames();
        // Below what the device's unit can name, though frames above are free.
        let reach = base.as_u64() + (8 * PAGE) as u64;
        let scattered = shared
            .alloc_dma_region(
                3,
                DmaBacking::Scattered {
                    output_limit: reach,
                },
                DmaCoherence::Snooped,
            )
            .expect("scattered");
        assert_eq!(scattered.iter().map(|chunk| chunk.pages).sum::<u64>(), 3);
        assert!(scattered
            .iter()
            .all(|chunk| chunk.phys_base + chunk.pages * PAGE as u64 <= reach));
        assert_eq!(dma(), 3);
        let limit = base.as_u64() + (64 * PAGE) as u64;
        let contiguous = shared
            .alloc_dma_region(3, DmaBacking::Contiguous { limit }, DmaCoherence::Snooped)
            .expect("contiguous");
        assert_eq!(contiguous.len(), 1, "one block");
        assert_eq!(
            (contiguous[0].pages, contiguous[0].block_pages()),
            (3, 4),
            "the region is what was asked, in the buddy block holding it"
        );
        assert!(contiguous[0].phys_base + 4 * PAGE as u64 <= limit);
        assert_eq!(dma(), 7, "the whole block is charged");
        shared.free_region(&scattered, None);
        shared.free_region(&contiguous, Some(&test_custodian()));
        assert_eq!(dma(), 0);
        assert_eq!(frames.free_frames(), free);
    }

    /// A contiguous carve's block may outsize its region, and all of it is
    /// zeroed when drawn and again when freed or surrendered, so neither what
    /// the block held nor what a device left past the region reaches anyone.
    #[test]
    fn a_contiguous_carve_s_whole_block_is_zeroed_however_little_it_holds() {
        const RAM_PAGES: usize = 64;
        let base = PhysAddr::new(SIM_BASE);
        let (frames, physmap) = simulated_ram(RAM_PAGES);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            no_caches(),
        );
        let ram = physmap
            .translate(base, RAM_PAGES * PAGE)
            .expect("the window");
        // SAFETY: the simulator owns the window for the test's life, and no
        // block of it is drawn yet.
        unsafe { core::ptr::write_bytes(ram.as_ptr(), 0xA5, RAM_PAGES * PAGE) };
        let past_region = |chunks: &[SharedChunk]| {
            let [chunk] = chunks else {
                panic!("a contiguous carve is one block");
            };
            assert_eq!((chunk.pages, chunk.block_pages()), (3, 4));
            physmap
                .translate(PhysAddr::new(chunk.phys_base + 3 * PAGE as u64), PAGE)
                .expect("the block's last page")
                .as_ptr()
        };
        let carve = || {
            shared
                .alloc_dma_region(
                    3,
                    DmaBacking::Contiguous { limit: 0 },
                    DmaCoherence::Snooped,
                )
                .expect("carves")
        };
        let (freed, surrendered) = (carve(), carve());
        for chunks in [freed.as_slice(), surrendered.as_slice()] {
            // SAFETY: the page is the simulator's for the test's life, and its
            // block is this test's alone.
            let drawn = unsafe { past_region(chunks).replace(0x5A) };
            assert_eq!(drawn, 0, "zeroed when drawn, though no region holds it");
        }
        shared.free_region(&freed, Some(&test_custodian()));
        shared.surrender_region(&surrendered, &test_custodian());
        for chunks in [freed.as_slice(), surrendered.as_slice()] {
            // SAFETY: as above; neither call left a reference to the page.
            let left = unsafe { past_region(chunks).read() };
            assert_eq!(left, 0, "zeroed before the block went");
        }
    }

    /// A region goes back known clear, for no one to clear again, but where an
    /// untranslated device may yet write it: only its driver says it will not,
    /// so what it writes late is cleared for the next holder.
    #[test]
    fn a_freed_region_is_cleared_again_only_after_an_untranslated_device() {
        let (frames, physmap) = simulated_ram(16);
        let cpu = crate::test_boot::claim_cpu();
        let shared = LiveSharedMem::new(arch_at(cpu), frames, physmap, no_caches());
        let confined = crate::sharedreg::tests::device::Machine::new()
            .device(0, tairix_abi::DmaCoherence::Unsnooped);
        for (device, known) in [
            (None, true),
            (Some(&confined), true),
            (Some(&test_custodian()), false),
        ] {
            let chunks = shared.alloc_region(2).expect("drawn");
            let [chunk] = chunks.as_slice() else {
                panic!("two pages are one block");
            };
            shared.free_region(&chunks, device);
            let next = frames
                .alloc_order_under_user(MemoryClass::UserAnon, 1, None)
                .expect("the block just freed");
            assert_eq!((*next, next.is_zeroed()), (chunk.block(), known));
            frames.free(next).expect("just drawn");
        }
    }

    /// Memory for a device that does not snoop is cleaned to it as it is drawn,
    /// known clear or not, and as it goes back only where an untranslated device
    /// may yet fetch it; memory for the CPUs, or for a device that snoops them,
    /// is never cleaned.
    #[test]
    fn only_memory_a_device_may_fetch_uncached_is_cleaned() {
        const PAGES: u64 = 4;
        let (frames, ram) = simulated_ram(64);
        let cpu = crate::test_boot::claim_cpu();
        let map: &'static Cleaned = crate::forever(Box::new(Cleaned {
            ram,
            ranges: std::sync::Mutex::default(),
            cleans: true,
        }));
        let shared = LiveSharedMem::new(arch_at(cpu), frames, map, no_caches());
        let cleaned = || core::mem::take(&mut *map.ranges.lock().unwrap());
        let chunks = shared.alloc_region(PAGES).expect("drawn");
        shared.free_region(&chunks, None);
        assert_eq!(cleaned(), []);

        let scattered = DmaBacking::Scattered {
            output_limit: u64::MAX,
        };
        let contiguous = DmaBacking::Contiguous { limit: 0 };
        let machine = crate::sharedreg::tests::device::Machine::new();
        for (coherence, cleans) in [(DmaCoherence::Snooped, 0), (DmaCoherence::Unsnooped, 1)] {
            let confined = machine.device(0, coherence);
            let untranslated = untranslated(coherence);
            for (backing, device, late) in [
                (scattered, &confined, 0),
                // Known clear by now, and cleaned all the same.
                (scattered, &confined, 0),
                (contiguous, &untranslated, cleans),
            ] {
                let chunks = shared.alloc_dma_region(PAGES, backing, coherence);
                let chunks = chunks.expect("drawn");
                let all = |times: usize| -> Vec<(u64, usize)> {
                    let blocks = chunks.iter().map(SharedChunk::block);
                    let whole = blocks.map(|block| (block.frame.start().as_u64(), block.len()));
                    whole.cycle().take(times * chunks.len()).collect()
                };
                assert_eq!(cleaned(), all(cleans), "{coherence:?} drawn");
                shared.free_region(&chunks, Some(device));
                assert_eq!(cleaned(), all(late), "{coherence:?} given back");
            }
            let chunks = shared.alloc_dma_region(PAGES, contiguous, coherence);
            let chunks = chunks.expect("drawn");
            let _ = cleaned();
            shared.surrender_region(&chunks, &untranslated);
            assert_eq!(cleaned().len(), cleans, "{coherence:?} surrendered");
        }
    }

    /// A machine that cannot clean its caches draws no memory for a device that
    /// snoops none, which would read what the frames held before they were
    /// cleared. Regression: such a device was given them, and had them until the
    /// port refused to map them uncached.
    #[test]
    fn memory_a_device_could_read_uncleared_is_not_drawn_for_it() {
        let (frames, ram) = simulated_ram(16);
        let cpu = crate::test_boot::claim_cpu();
        let map: &'static Cleaned = crate::forever(Box::new(Cleaned {
            ram,
            ranges: std::sync::Mutex::default(),
            cleans: false,
        }));
        let shared = LiveSharedMem::new(arch_at(cpu), frames, map, no_caches());
        let free = frames.free_frames();
        for backing in [
            DmaBacking::Contiguous { limit: 0 },
            DmaBacking::Scattered {
                output_limit: u64::MAX,
            },
        ] {
            let draw = |coherence| shared.alloc_dma_region(2, backing, coherence);
            assert_eq!(draw(DmaCoherence::Unsnooped), Err(Errno::NotSupported));
            assert_eq!(frames.free_frames(), free, "nothing was drawn");
            let chunks = draw(DmaCoherence::Snooped).expect("it sees the caches");
            shared.free_region(&chunks, None);
        }
    }

    /// Each block of a region says which of the region's bytes it holds, by
    /// which a range of them is found.
    #[test]
    fn a_region_s_blocks_lie_end_to_end() {
        const PAGES: u64 = 7;
        let (frames, physmap) = simulated_ram(64);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            no_caches(),
        );
        let backing = DmaBacking::Scattered {
            output_limit: u64::MAX,
        };
        for drawn in [
            shared.alloc_region(PAGES),
            shared.alloc_dma_region(PAGES, backing, DmaCoherence::Snooped),
        ] {
            let chunks = drawn.expect("drawn");
            assert!(chunks.len() > 1, "in several");
            let mut end = 0;
            for chunk in &chunks {
                assert_eq!(chunk.span().start, end, "{chunks:?}");
                end = chunk.span().end;
            }
            assert_eq!(end, PAGES * PAGE as u64);
            shared.free_region(&chunks, None);
        }
    }

    /// A region the allocator drew in several blocks is reached a block at a
    /// time, each wholly where the direct map has it, and a block the map
    /// holds only in part is not reached at all.
    #[test]
    fn a_region_is_reached_a_block_at_a_time() {
        // A page past a whole block, so a block may begin inside the map and
        // end past it.
        const RAM_PAGES: usize = 17;
        let (frames, physmap) = simulated_ram(RAM_PAGES);
        let shared = LiveSharedMem::new(
            arch_at(crate::test_boot::claim_cpu()),
            frames,
            physmap,
            no_caches(),
        );
        let chunks = shared.alloc_region(3).expect("drawn");
        assert_eq!(chunks.len(), 2, "three pages are never one block");
        for chunk in &chunks {
            let len = usize::try_from(chunk.pages).unwrap() * PAGE;
            assert_eq!(
                shared.kernel_window(chunk),
                physmap.translate(PhysAddr::new(chunk.phys_base), len)
            );
        }
        let straddling = SharedChunk {
            phys_base: SIM_BASE + ((RAM_PAGES - 1) * PAGE) as u64,
            order: 1,
            pages: 2,
            start: 0,
        };
        assert_eq!(straddling.phys_base % (2 * PAGE as u64), 0, "a whole block");
        assert_eq!(shared.kernel_window(&straddling), None);
        shared.free_region(&chunks, None);
    }

    /// A direct map through which reaching a block owes the CPU to another
    /// task.
    struct Owing {
        ram: &'static tairix_kernel_mem::SimPhysMap,
        cpu: tairix_kernel_sched_api::CpuId,
    }

    impl PhysMap for Owing {
        fn translate(&self, phys: PhysAddr, len: usize) -> Option<core::ptr::NonNull<u8>> {
            crate::traps::on_reschedule_ipi(self.cpu);
            self.ram.translate(phys, len)
        }
        fn clean_invalidate(&self, phys: PhysAddr, len: usize) {
            self.ram.clean_invalidate(phys, len);
        }
        fn cleans_caches(&self) -> bool {
            self.ram.cleans_caches()
        }
        fn sync_instruction_cache(&self, phys: PhysAddr, len: usize) {
            self.ram.sync_instruction_cache(phys, len);
        }
        fn fence_instruction_fetch(&self) -> bool {
            self.ram.fence_instruction_fetch()
        }
    }

    /// A region is as long as its caller asked, so clearing one gives the CPU
    /// up between its blocks, and within a long one, to whoever is owed it.
    /// Regressions: a call zeroed a whole region on a CPU no other task could
    /// have, and then each whole block of up to 32 MiB.
    #[test]
    fn a_long_region_is_scrubbed_in_turns() {
        // The longer region is one block, cleared 2 MiB at a time.
        const LONG: usize = 1024;
        let (frames, ram) = simulated_ram(2 * LONG);
        crate::test_boot::claim_scheduler();
        let cpu = crate::test_boot::claim_cpu();
        crate::test_boot::run_claim_on(cpu);
        let map: &'static Owing = crate::forever(Box::new(Owing { ram, cpu }));
        let shared = LiveSharedMem::new(arch_at(cpu), frames, map, no_caches());
        for (pages, blocks, turns) in [(7, 3, 3), (LONG as u64, 1, 2)] {
            crate::test_boot::with_park_probe(
                cpu,
                |_| {},
                |probe| {
                    let chunks = shared.alloc_region(pages).expect("drawn");
                    assert_eq!((chunks.len(), probe.parks()), (blocks, turns));
                    shared.free_region(&chunks, None);
                },
            );
        }
    }

    /// A direct map noting what is cleaned through it, of a machine that can
    /// clean its caches or one that cannot.
    struct Cleaned {
        ram: &'static tairix_kernel_mem::SimPhysMap,
        ranges: std::sync::Mutex<Vec<(u64, usize)>>,
        cleans: bool,
    }

    impl PhysMap for Cleaned {
        fn translate(&self, phys: PhysAddr, len: usize) -> Option<core::ptr::NonNull<u8>> {
            self.ram.translate(phys, len)
        }
        fn clean_invalidate(&self, phys: PhysAddr, len: usize) {
            self.ranges.lock().unwrap().push((phys.as_u64(), len));
        }
        fn cleans_caches(&self) -> bool {
            self.cleans
        }
        fn sync_instruction_cache(&self, phys: PhysAddr, len: usize) {
            self.ram.sync_instruction_cache(phys, len);
        }
        fn fence_instruction_fetch(&self) -> bool {
            self.ram.fence_instruction_fetch()
        }
    }

    /// Bytes the direct map has not, or a machine that cannot clean its caches,
    /// are refused rather than taken as clean where nothing was: a device would
    /// be let read what they held before. Regression: a port whose clean does
    /// nothing answered that it had.
    #[test]
    fn a_region_s_bytes_are_cleaned_only_where_the_kernel_can() {
        const RAM_PAGES: usize = 16;
        let (frames, ram) = simulated_ram(RAM_PAGES);
        let cpu = crate::test_boot::claim_cpu();
        for (cleans, answer, cleaned) in [
            (true, Ok(()), std::vec![(SIM_BASE + 100, PAGE)]),
            (false, Err(Errno::NotSupported), std::vec![]),
        ] {
            let map: &'static Cleaned = crate::forever(Box::new(Cleaned {
                ram,
                ranges: std::sync::Mutex::default(),
                cleans,
            }));
            let shared = LiveSharedMem::new(arch_at(cpu), frames, map, no_caches());
            assert_eq!(shared.clean_region(SIM_BASE + 100, PAGE), answer);
            let past = SIM_BASE + ((RAM_PAGES - 1) * PAGE) as u64;
            assert!(shared.clean_region(past, 2 * PAGE).is_err());
            assert_eq!(*map.ranges.lock().unwrap(), cleaned);
        }
    }

    #[test]
    fn dma_alloc_with_no_published_space_fails_closed() {
        let cpu = crate::test_boot::claim_cpu();
        let producer = LiveDmaAlloc::new(arch_at(cpu), no_caches());
        assert_eq!(
            producer.alloc(PAGE, 0, test_custodian()),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn dma_alloc_folds_an_unreachable_or_exhausted_limit_as_the_allocator_does() {
        let cpu = crate::test_boot::claim_cpu();
        for (refusal, errno) in [
            (AllocError::OutOfRange, Errno::OutOfRange),
            (AllocError::OutOfMemory, Errno::OutOfMemory),
        ] {
            let (fake, _ptr) = shared_fake_with(FakeLive {
                next: Some(LiveSpaceError::Dma(DmaError::Alloc(refusal))),
                ..FakeLive::default()
            });
            let _guard = publish_live_space_for_test(cpu, fake);

            let producer = LiveDmaAlloc::new(arch_at(cpu), no_caches());
            assert_eq!(
                producer.alloc(PAGE, 0x1000, test_custodian()),
                Err(errno),
                "{refusal:?}"
            );
        }
    }

    const TEST_NODE: u32 = 5;
    const TEST_GENERATION: u64 = 2;

    fn test_custodian() -> DmaCustodian {
        untranslated(DmaCoherence::Snooped)
    }

    /// The custodian of an untranslated device of `coherence`.
    fn untranslated(coherence: DmaCoherence) -> DmaCustodian {
        DmaCustodian::untranslated(
            TEST_NODE,
            TEST_GENERATION,
            &crate::devres::NULL_DMA_QUARANTINE,
            coherence,
        )
    }
}
