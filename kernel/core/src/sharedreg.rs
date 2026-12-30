//! The kernel cross-process shared-memory region registry (`plans/USB.md`).
//!
//! A shared-memory region is a block of kernel-owned RAM two cooperating
//! processes map to exchange bulk data without a kernel copy (the USB
//! request-block data buffer). This registry owns the *policy* over those
//! regions: the kernel-allocated unforgeable region id, the backing block
//! set (each block's physical base and buddy order — one block for a small
//! region, several mapped into one contiguous window for a large one), the
//! reference count across the owner, every grantee mapping and every device
//! it is mapped into, and the per-task lists of both used to release the
//! right region on `shm_unmap` or `dma_region_unmap` and to reclaim a task's
//! on exit or driver-unload teardown.
//!
//! The *mechanism* (allocate + zero + map + free frames) lives behind the
//! [`SharedMemFacility`] the caller passes in — the syscall handler hands its
//! own boot-installed producer, and the driver-unload teardown hands the same
//! one threaded through the spawn context — so the registry holds no global
//! producer of its own. Scrubbing through the kernel direct map (the facility's
//! job) lets the reclaim path free a region's frames even from a task whose
//! teardown is driven by the device manager rather than the region's owner.
//!
//! Like [`crate::callreg`] the region/mapping bookkeeping is global pure data
//! behind a [`SpinLock`] (never a `static mut`), because the syscall handlers
//! and the exit / driver-unload reclaim paths reach it from different call
//! sites and neither owns the other. Every operation fails closed.

use core::ops::{Bound, Range};
use core::ptr::NonNull;

use tairix_abi::driver::{DmaAccess, DmaCaching};
use tairix_abi::{DmaCoherence, Errno};
use tairix_collections::{OrderedMap, OrderedSet, SharedSlice, SmallVec};
use tairix_kernel_mem::{
    AllocError, DmaCustodian, DmaError, DmaTranslator, Frame, FrameBlock, PhysAddr, Retire,
    SharedMemory, PAGE_SIZE,
};
use tairix_kernel_sec::ProcessId;
use tairix_sync::SpinLock;

use crate::devres::{DmaBacking, SharedChunk, SharedMemFacility};
use crate::preempt::yield_if_owed;

/// One live shared-memory region.
struct Region {
    /// The region's backing blocks, each physically contiguous: one for an
    /// untranslated DMA region, as many as the allocator drew for any other.
    /// Handed to the facility to map (into one contiguous window) and to
    /// free. Shared, so one of many blocks is read outside the lock.
    chunks: SharedSlice<SharedChunk>,
    /// Region size in whole pages (the sum of the chunks' pages).
    pages: u64,
    /// Live mappings of the region (owner map + every grantee map), the
    /// devices it is mapped into and its kernel hold. The region's frames are
    /// freed when this reaches zero.
    refs: usize,
    /// How the CPUs map it.
    memory: SharedMemory,
    /// Set for a region carved for a DMA master, while something maps it.
    dma: Option<DmaRegion>,
    /// The process that carved it for its device, while that process runs: its
    /// driver, the one process that can have left the device running on it.
    carver: Option<ProcessId>,
    /// Its node left the tree: it takes no new mapping or hold, so nothing
    /// outside the removed device's session ever reaches it.
    retired: bool,
    /// A kernel consumer holds it. One may at a time, so no two of the
    /// kernel's copies race over its bytes.
    kernel_held: bool,
    /// A device that snoops no cache was given it, or it was carved for one. What
    /// such a device wrote stays to be settled once it is gone, so this outlasts
    /// its mapping.
    bypassed: bool,
}

impl Region {
    /// Whether a CPU's caches may hold other than what a device that snoops
    /// none wrote or reads.
    fn wants_sync(&self) -> bool {
        self.bypassed && self.memory != SharedMemory::DmaCoherent
    }

    /// Count one more reference to this region, `id`.
    fn reference<'f>(&mut self, facility: &'f dyn SharedMemFacility, id: u64) -> Reference<'f> {
        self.refs += 1;
        Reference { facility, id }
    }
}

/// One counted reference to a region, given back as it is dropped.
struct Reference<'f> {
    facility: &'f dyn SharedMemFacility,
    id: u64,
}

impl Reference<'_> {
    /// Leave the reference counted: something the registry files holds it, or
    /// the region's frames are never to be reused.
    fn keep(self) {
        core::mem::forget(self);
    }
}

impl Drop for Reference<'_> {
    fn drop(&mut self) {
        release_ref(self.facility, self.id);
    }
}

/// Custody of a region a DMA master may reach (`plans/OPEN-DEFECTS.md` D167).
///
/// The region holds a custody reservation for its whole life, so its frames
/// can reach the quarantine however long a grantee outlives its creator.
#[derive(Clone, Copy)]
struct DmaRegion {
    custodian: DmaCustodian,
    /// Its carver ended still mapping it: an untranslated device may still
    /// master it, so its frames go to the quarantine rather than the
    /// allocator.
    orphaned: bool,
    /// Where the device reaches the region: its IOVA when translated.
    device_addr: u64,
}

impl DmaRegion {
    /// Whether the device is known to have lost the region, so its frames may
    /// return to the allocator: its translation confirms the unmap, or, with
    /// none, its carver unmapped it and so vouched for the device.
    fn released(&self) -> bool {
        match self.custodian.translator() {
            Some(translator) => translator.unmap(self.device_addr).is_ok(),
            None => !self.orphaned,
        }
    }

    /// Hand the region's frames back: to the allocator once the device has
    /// lost them, else to its node's quarantine.
    fn release(&self, facility: &dyn SharedMemFacility, chunks: &[SharedChunk]) {
        if self.released() {
            facility.free_region(chunks, Some(&self.custodian));
            self.custodian.custody().unreserve(self.custodian.node);
        } else {
            facility.surrender_region(chunks, &self.custodian);
        }
    }
}

/// Where a process mapped a region into its device.
///
/// A unit gives an address out again as soon as its device has lost it, so a
/// mapping has a number of its own: whoever found one never takes the next
/// mapping there for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DevicePlace {
    context: u32,
    device_addr: u64,
    serial: u64,
}

impl DevicePlace {
    /// Where the device reaches the region's first byte.
    #[must_use]
    pub const fn device_addr(self) -> u64 {
        self.device_addr
    }
}

/// A device's reach to a region, beside every mapping the region has. It holds
/// a reference, as a mapping does, given back once the translation confirms the
/// device lost it.
struct Reach {
    custodian: DmaCustodian,
    /// A call is taking it away and waits on the unit.
    leaving: bool,
}

impl Reach {
    /// Give back what a mapping of region `id` held once it is filed no more:
    /// the reference where the device `lost` the region, and its frames stay
    /// out of reuse for good where it may not have.
    fn give_back(self, facility: &dyn SharedMemFacility, id: u64, lost: bool) {
        self.custodian.custody().unreserve(self.custodian.node);
        if lost {
            release_ref(facility, id);
        }
    }
}

/// Take what `custodian`'s device reaches at `device_addr` back from it,
/// answering whether its unit confirms the device lost it.
fn take_back(custodian: &DmaCustodian, device_addr: u64) -> bool {
    // Only a translated device is ever mapped a region.
    custodian
        .translator()
        .is_some_and(|translator| translator.unmap(device_addr).is_ok())
}

/// `chunks` as the blocks a translation maps, end to end: each chunk's pages
/// as the naturally aligned blocks, largest first, that tile them, so a device
/// reaches the region and none of the block past it.
pub(crate) fn dma_blocks(chunks: &[SharedChunk]) -> Result<SmallVec<FrameBlock, 1>, DmaError> {
    let mut blocks = SmallVec::new();
    blocks
        .try_reserve(
            chunks
                .iter()
                .map(|chunk| chunk.pages.count_ones() as usize)
                .sum(),
        )
        .map_err(|_| DmaError::Alloc(AllocError::OutOfMemory))?;
    for chunk in chunks {
        let mut base = chunk.phys_base;
        let mut rest = chunk.pages;
        while rest != 0 {
            let order = rest.ilog2();
            blocks
                .try_push(FrameBlock {
                    frame: Frame::containing(PhysAddr::new(base)),
                    order,
                })
                .map_err(|_| DmaError::Alloc(AllocError::OutOfMemory))?;
            base += (PAGE_SIZE as u64) << order;
            rest -= 1 << order;
        }
    }
    Ok(blocks)
}

/// Where a process has a region: in its own memory, or its device's.
trait Place: Copy + Ord {
    /// The place none comes before.
    const FIRST: Self;
}

impl Place for u64 {
    const FIRST: Self = 0;
}

impl Place for DevicePlace {
    const FIRST: Self = Self {
        context: 0,
        device_addr: 0,
        serial: 0,
    };
}

/// What each process has regions at, by where and by region: a driver holds as
/// many as its clients ask of it, so neither is found by a walk past the rest.
struct Held<P, V> {
    at: OrderedMap<(ProcessId, P), (u64, V)>,
    of: OrderedSet<(ProcessId, u64, P)>,
}

impl<P: Place, V> Held<P, V> {
    const fn new() -> Self {
        Self {
            at: OrderedMap::new(),
            of: OrderedSet::new(),
        }
    }

    /// File that `process` has `region` at `place`, which is free, or refuse it
    /// for want of memory with nothing filed.
    fn file(&mut self, process: ProcessId, region: u64, place: P, how: V) -> Result<(), Errno> {
        self.of
            .try_insert((process, region, place))
            .map_err(|_| Errno::OutOfMemory)?;
        if self.at.try_insert((process, place), (region, how)).is_err() {
            self.of.remove(&(process, region, place));
            return Err(Errno::OutOfMemory);
        }
        Ok(())
    }

    /// The region `process` has at `place`.
    fn region_at(&self, process: ProcessId, place: P) -> Option<u64> {
        self.at.get(&(process, place)).map(|&(region, _)| region)
    }

    fn take(&mut self, process: ProcessId, place: P) -> Option<(u64, V)> {
        let (region, how) = self.at.remove(&(process, place))?;
        self.of.remove(&(process, region, place));
        Some((region, how))
    }

    /// The first place `process` has a region at.
    fn first(&self, process: ProcessId) -> Option<P> {
        let (&(of, place), _) = self.at.range((process, P::FIRST)..).next()?;
        (of == process).then_some(place)
    }

    /// The first place past `after` that `process` has `region` at.
    fn next_of(&self, process: ProcessId, region: u64, after: Option<P>) -> Option<P> {
        let from = after.map_or(Bound::Included((process, region, P::FIRST)), |after| {
            Bound::Excluded((process, region, after))
        });
        let &(of, at, place) = self.of.range((from, Bound::Unbounded)).next()?;
        ((of, at) == (process, region)).then_some(place)
    }
}

impl Held<DevicePlace, Reach> {
    fn reach_mut(&mut self, process: ProcessId, place: DevicePlace) -> Option<&mut Reach> {
        self.at.get_mut(&(process, place)).map(|(_, reach)| reach)
    }

    /// The latest mapping `process` made at `device_addr` in context `context`
    /// of its device, if any is there still.
    fn latest(&self, process: ProcessId, context: u32, device_addr: u64) -> Option<DevicePlace> {
        let place = |serial| DevicePlace {
            context,
            device_addr,
            serial,
        };
        let there = (process, place(0))..=(process, place(u64::MAX));
        self.at.range(there).next_back().map(|(&(_, at), _)| at)
    }
}

/// The registry state: the next id to mint, the live regions, the region each
/// task maps at each base, and what each driver mapped into its device.
///
/// Which regions and mappings stay live is up to unprivileged users, and one
/// lock guards them all: so each is ordered, which costs the same however they
/// fall, and growing one rebuilds nothing. Each grows fallibly, so a full
/// kernel heap refuses a syscall rather than aborting it.
struct State {
    next_id: u64,
    next_serial: u64,
    regions: OrderedMap<u64, Region>,
    /// Which of `regions` each process that still runs carved for its device.
    carves: OrderedSet<(ProcessId, u64)>,
    mappings: Held<u64, ()>,
    devices: Held<DevicePlace, Reach>,
    /// Those of `devices` a call took back and the unit has yet to confirm
    /// gone, for [`retry_unconfirmed`].
    unconfirmed: OrderedSet<(ProcessId, DevicePlace)>,
}

impl State {
    const fn new() -> Self {
        Self {
            next_id: 1,
            next_serial: 0,
            regions: OrderedMap::new(),
            carves: OrderedSet::new(),
            mappings: Held::new(),
            devices: Held::new(),
            unconfirmed: OrderedSet::new(),
        }
    }

    /// File `region` as `id`, or refuse it for want of memory with nothing filed.
    fn file_region(&mut self, id: u64, region: Region) -> Result<(), Errno> {
        let carve = region.carver.map(|carver| (carver, id));
        if let Some(carve) = carve {
            self.carves
                .try_insert(carve)
                .map_err(|_| Errno::OutOfMemory)?;
        }
        if self.regions.try_insert(id, region).is_err() {
            if let Some(carve) = carve {
                self.carves.remove(&carve);
            }
            return Err(Errno::OutOfMemory);
        }
        Ok(())
    }

    /// Take region `id` off the books.
    fn take_region(&mut self, id: u64) -> Option<Region> {
        let region = self.regions.remove(&id)?;
        if let Some(carver) = region.carver {
            self.carves.remove(&(carver, id));
        }
        Some(region)
    }

    /// Part `process`, which has ended, from one region it carved, so nothing takes
    /// a later process of its number for the region's driver; `None` once it is
    /// parted from all of them.
    ///
    /// One it still maps is orphaned, as an untranslated device may still master
    /// it: the bytes of its blocks are answered, and nothing for any other.
    fn disown_next(&mut self, process: ProcessId) -> Option<u64> {
        let &(carver, id) = self.carves.range((process, 0)..).next()?;
        if carver != process {
            return None;
        }
        self.carves.remove(&(process, id));
        let mapped = self.mappings.next_of(process, id, None).is_some();
        let Some(region) = self.regions.get_mut(&id) else {
            return Some(0);
        };
        region.carver = None;
        let Some(dma) = region.dma.as_mut().filter(|_| mapped) else {
            return Some(0);
        };
        dma.orphaned = true;
        let held: u64 = region.chunks.iter().map(SharedChunk::block_pages).sum();
        Some(held.saturating_mul(PAGE_SIZE as u64))
    }

    /// File that `process`'s device reaches region `id` at `device_addr`.
    fn file_reach(
        &mut self,
        process: ProcessId,
        id: u64,
        custodian: DmaCustodian,
        device_addr: u64,
    ) -> Result<DevicePlace, Errno> {
        let place = DevicePlace {
            context: custodian.context,
            device_addr,
            serial: self.next_serial,
        };
        let reach = Reach {
            custodian,
            leaving: false,
        };
        self.devices.file(process, id, place, reach)?;
        self.next_serial = self.next_serial.wrapping_add(1);
        Ok(place)
    }

    /// Leave region `id`, which nothing maps any more, to the translated device
    /// it was carved for as a region mapped into it, answering its driver and
    /// where: `None` for any other region, one whose driver has ended, and where
    /// there is no room to file it.
    fn leave_to_device(&mut self, id: u64) -> Option<(ProcessId, DevicePlace)> {
        let region = self.regions.get(&id)?;
        let (driver, dma) = region.carver.zip(region.dma)?;
        dma.custodian.translation()?;
        let place = self
            .file_reach(driver, id, dma.custodian, dma.device_addr)
            .ok()?;
        let region = self.regions.get_mut(&id)?;
        region.refs = 1;
        region.retired = true;
        region.dma = None;
        Some((driver, place))
    }

    /// Note that the unit could not confirm `process`'s device lost what it
    /// maps at `place`. One there is no room to note waits for `process`'s end.
    fn note_unconfirmed(&mut self, process: ProcessId, place: DevicePlace) {
        let _ = self.unconfirmed.try_insert((process, place));
    }

    /// Take `process`'s mapping at `place` of its device off the books.
    fn take_reach(&mut self, process: ProcessId, place: DevicePlace) -> Option<(u64, Reach)> {
        self.unconfirmed.remove(&(process, place));
        self.devices.take(process, place)
    }
}

/// The global shared-region registry. Pure data behind a [`SpinLock`]; the
/// `mechanism` (the [`SharedMemFacility`]) is passed in by the caller, never
/// held here.
static REGIONS: SpinLock<State> = SpinLock::new(State::new());

/// Byte length of a `pages`-page region, saturating rather than truncating on
/// a 32-bit target (the value is advisory for the facility's `unmap_region`,
/// which releases by the recorded page count, so saturation cannot misrelease).
fn region_len_bytes(pages: u64) -> usize {
    usize::try_from(pages)
        .unwrap_or(usize::MAX)
        .saturating_mul(PAGE_SIZE)
}

/// Create a shared region of `pages` pages owned by `owner`, mapping it into
/// the owner's own live address space through `facility`. Returns the base
/// user virtual address and the kernel-minted region id.
///
/// A mapping undone leaves `retire`'s view as [`unmap`]'s does: a sibling
/// thread's re-freeze may have put it there since it was made.
///
/// # Errors
///
/// The facility error (frame exhaustion, oversize, no virtual slot). A
/// window with no room refuses before any frame is drawn; on a later map
/// failure the freshly allocated frames are returned to the allocator, so a
/// failed create leaks nothing.
pub fn create(
    facility: &dyn SharedMemFacility,
    owner: ProcessId,
    pages: u64,
    retire: &mut dyn Retire,
) -> Result<(u64, u64), Errno> {
    facility.window_room(pages)?;
    let chunks = facility.alloc_region(pages)?;
    let base_va = match facility.map_region(&chunks, SharedMemory::Cacheable) {
        Ok(va) => va,
        Err(err) => {
            facility.free_region(&chunks, None);
            return Err(err);
        }
    };
    let id = record(owner, base_va, &chunks, pages, None).inspect_err(|_| {
        // A page that may still map the frames keeps them out of reuse.
        if facility
            .unmap_region(base_va, region_len_bytes(pages), retire)
            .is_ok()
        {
            facility.free_region(&chunks, None);
        }
    })?;
    Ok((base_va, id))
}

/// A DMA region [`create_dma`] carved and mapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaRegionCreated {
    /// Base user virtual address of the creator's mapping.
    pub base_va: u64,
    /// The kernel-minted region id.
    pub id: u64,
    /// Where the device reaches the region's first byte, the rest following
    /// contiguously: its IOVA when translated, else its CPU-physical base.
    pub device_addr: u64,
    /// Pages the region spans, as its chunks hold them: the request's,
    /// whatever block holds them.
    pub pages: u64,
}

/// Create a region a DMA master may reach with `access` at contiguous
/// addresses below `addr_limit`, of `pages` pages, carved for `custodian`'s
/// device, owned by `owner` and mapped into its live space as `caching` says
/// every process that maps it does. Untranslated, it lies in one physically
/// contiguous block; a custodian naming a translation has its frames drawn
/// wherever they are free and maps them end to end in its node's domain.
///
/// The region reserves its node's custody for its life. Untranslated,
/// `owner`'s own unmap is its word that the device is done with the region;
/// should `owner` end still mapping it, the frames pass to the quarantine when
/// the last mapping goes, because the device may still be mastering them.
/// Translated, the last mapping takes the device's reach away first. A mapping
/// undone leaves `retire`'s view, as [`create`]'s does.
///
/// # Errors
///
/// [`Errno::NotSupported`] for a read-only region of an untranslated device,
/// which nothing would hold to it, and [`Errno::OutOfMemory`] when `owner`'s
/// window has no room for the region, both before anything is drawn; the
/// custody's refusal to reserve room for it
/// ([`Errno::NotImplemented`] where none is wired, [`Errno::OutOfMemory`]
/// where it cannot, [`Errno::DeviceOffline`] where the device is gone), the
/// facility's carve or map error ([`Errno::BadAddress`] for an untranslated
/// backing of more than one block), or the translation's refusal. A failed
/// create leaves nothing allocated or reserved, bar frames its unit could
/// not confirm the device lost or a mapping it could not take down.
pub fn create_dma(
    facility: &dyn SharedMemFacility,
    owner: ProcessId,
    custodian: DmaCustodian,
    pages: u64,
    (addr_limit, access, caching): (u64, DmaAccess, DmaCaching),
    retire: &mut dyn Retire,
) -> Result<DmaRegionCreated, Errno> {
    if custodian.translation().is_none() && !access.writes() {
        return Err(Errno::NotSupported);
    }
    facility.window_room(pages)?;
    let memory = SharedMemory::dma(custodian.coherence(), caching);
    custodian
        .custody()
        .reserve(custodian.node)
        .map_err(crate::live_producer::dma_errno)?;
    let unreserve = || custodian.custody().unreserve(custodian.node);
    // A translated device reaches any frame its unit can name through its
    // domain, so the limit bounds its IOVA instead.
    let backing = match custodian.translation() {
        Some(_) => DmaBacking::Scattered {
            output_limit: custodian.output_limit(),
        },
        None => DmaBacking::Contiguous { limit: addr_limit },
    };
    let chunks = facility
        .alloc_dma_region(pages, backing, custodian.coherence())
        .inspect_err(|_| unreserve())?;
    let pages = chunks.iter().map(|chunk| chunk.pages).sum();
    let device_addr = match custodian.translator() {
        None => {
            // The device would be told one run spans frames that do not: a
            // facility breaking its contiguous backing fails closed.
            let [chunk] = *chunks.as_slice() else {
                facility.free_region(&chunks, Some(&custodian));
                unreserve();
                return Err(Errno::BadAddress);
            };
            chunk.phys_base
        }
        Some(translator) => {
            let mapped =
                dma_blocks(&chunks).and_then(|blocks| translator.map(&blocks, addr_limit, access));
            match mapped {
                Ok(iova) => iova,
                Err(err) => {
                    if err == DmaError::Unconfirmed {
                        facility.surrender_region(&chunks, &custodian);
                    } else {
                        facility.free_region(&chunks, Some(&custodian));
                        unreserve();
                    }
                    return Err(crate::live_producer::dma_errno(err));
                }
            }
        }
    };
    let dma = DmaRegion {
        custodian,
        orphaned: false,
        device_addr,
    };
    let base_va = match facility.map_region(&chunks, memory) {
        Ok(va) => va,
        Err(err) => {
            dma.release(facility, &chunks);
            return Err(err);
        }
    };
    let made = Some((dma, memory));
    let id = record(owner, base_va, &chunks, pages, made).inspect_err(|_| {
        // A page that may still map the frames keeps them out of reuse; the
        // device reaching them then reaches nothing anyone else holds.
        if facility
            .unmap_region(base_va, region_len_bytes(pages), retire)
            .is_ok()
        {
            dma.release(facility, &chunks);
        } else {
            dma.custodian.custody().unreserve(dma.custodian.node);
        }
    })?;
    Ok(DmaRegionCreated {
        base_va,
        id,
        device_addr,
        pages,
    })
}

/// Record a freshly mapped region owned by `owner`, carved for a device and mapped as
/// `made` says where it was, returning its new id, or refuse it with nothing recorded
/// where the heap has no room for it.
fn record(
    owner: ProcessId,
    base_va: u64,
    chunks: &[SharedChunk],
    pages: u64,
    made: Option<(DmaRegion, SharedMemory)>,
) -> Result<u64, Errno> {
    let chunks = SharedSlice::try_from_slice(chunks).map_err(|_| Errno::OutOfMemory)?;
    let mut state = REGIONS.lock();
    let id = state.next_id;
    state.mappings.file(owner, id, base_va, ())?;
    let region = Region {
        chunks,
        pages,
        refs: 1,
        memory: made.map_or(SharedMemory::Cacheable, |(_, memory)| memory),
        dma: made.map(|(dma, _)| dma),
        carver: made.map(|_| owner),
        retired: false,
        kernel_held: false,
        bypassed: made.is_some_and(|(_, memory)| memory == SharedMemory::DmaSettled),
    };
    if let Err(refused) = state.file_region(id, region) {
        state.mappings.take(owner, base_va);
        return Err(refused);
    }
    state.next_id = state.next_id.wrapping_add(1);
    Ok(id)
}

/// Map an existing region `id` into `process`'s own live address space,
/// returning its base user virtual address and the region's byte length
/// (the registry's own record — the size the caller may trust without
/// consulting the granting task).
///
/// `most` bounds what the caller will map: a region spanning more pages than
/// `most` bytes do is refused before anything is mapped, so whoever made it
/// cannot have the caller map more than it asked for. A mapping undone leaves
/// `retire`'s view, as [`create`]'s does.
///
/// # Errors
///
/// [`Errno::NotFound`] if the region was torn down,
/// [`Errno::PermissionDenied`] if it is [`retire`]d,
/// [`Errno::LengthOutOfRange`] if it is longer than `most`, or the facility
/// error.
pub fn map(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    id: u64,
    most: usize,
    retire: &mut dyn Retire,
) -> Result<(u64, usize), Errno> {
    // The mapping's reference is taken before its entries exist, so a
    // concurrent last unmap cannot free the frames under it.
    let (reference, chunks, pages, memory) = {
        let mut state = REGIONS.lock();
        let region = state.regions.get_mut(&id).ok_or(Errno::NotFound)?;
        if region.retired {
            return Err(Errno::PermissionDenied);
        }
        if region.pages > crate::aspace::pages_spanning(most as u64) {
            return Err(Errno::LengthOutOfRange);
        }
        (
            region.reference(facility, id),
            region.chunks.clone(),
            region.pages,
            region.memory,
        )
    };
    let len = region_len_bytes(pages);
    let base_va = facility.map_region(&chunks, memory)?;
    let filed = REGIONS.lock().mappings.file(process, id, base_va, ());
    // A page that may still map the frames keeps the region alive.
    if filed.is_ok() || facility.unmap_region(base_va, len, retire).is_err() {
        reference.keep();
    }
    filed.map(|()| (base_va, len))
}

/// Map region `id`, of `pages` pages, into `custodian`'s domain beside every
/// mapping it has, for the device `process` drives to use as `access` says at
/// one address ending at most at `limit` (`0` for the domain's reach):
/// answering where, the region's bytes following contiguously, until
/// [`unmap_device`] or `process`'s end takes it away.
///
/// The CPUs' mappings stay as they are. A device that snoops no cache is
/// mapped cacheable memory only once the caches hold none of it, so it never
/// reads what the frames held before they were the region's; what either side
/// writes from then on the other sees once [`sync`] has settled it.
///
/// # Errors
///
/// [`Errno::NotSupported`] for a device no unit translates, which nothing
/// would take the region back from, or one that snoops no cache where the
/// machine cannot clean them; the custody's refusal, as [`create_dma`]'s;
/// [`Errno::NotFound`] if the region was torn down, [`Errno::PermissionDenied`]
/// if it is [`retire`]d, [`Errno::LengthOutOfRange`] if it is not `pages`
/// pages, and [`Errno::Busy`] while the kernel holds it, through the caches a
/// device snooping none bypasses; the facility's refusal to clean it, or the
/// translation's to map it. A refusal maps nothing, but where the unit could
/// not confirm the device lost what it began: the region's frames then never
/// return to the allocator.
pub fn map_device(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    region: (u64, u64),
    custodian: DmaCustodian,
    terms: (u64, DmaAccess),
) -> Result<DevicePlace, Errno> {
    let translator = custodian.translator().ok_or(Errno::NotSupported)?;
    custodian
        .custody()
        .reserve(custodian.node)
        .map_err(crate::live_producer::dma_errno)?;
    give_to_device(facility, process, region, (&custodian, &translator), terms)
        .inspect_err(|_| custodian.custody().unreserve(custodian.node))
}

/// The part of [`map_device`] its node's custody is reserved for.
fn give_to_device(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    (id, pages): (u64, u64),
    (custodian, translator): (&DmaCustodian, &DmaTranslator),
    (limit, access): (u64, DmaAccess),
) -> Result<DevicePlace, Errno> {
    let (reference, chunks, cached) = reference_whole(facility, id, pages)?;
    if custodian.coherence() == DmaCoherence::Unsnooped {
        // Before the device can read a byte the caches hold and memory does
        // not.
        if cached {
            clean(facility, &chunks)?;
        }
        note_bypassed(id)?;
    }
    let mapped = dma_blocks(&chunks).and_then(|blocks| translator.map(&blocks, limit, access));
    let device_addr = match mapped {
        Ok(device_addr) => device_addr,
        Err(err) => {
            // Frames it may reach never return to the allocator.
            if err == DmaError::Unconfirmed {
                reference.keep();
            }
            return Err(crate::live_producer::dma_errno(err));
        }
    };
    let filed = REGIONS
        .lock()
        .file_reach(process, id, *custodian, device_addr);
    if filed.is_ok() || !take_back(custodian, device_addr) {
        reference.keep();
    }
    filed
}

/// Take a reference on region `id`, of `pages` pages, answering it with the
/// region's chunks and whether the CPUs cache them, as [`map_device`] refuses
/// it.
fn reference_whole(
    facility: &dyn SharedMemFacility,
    id: u64,
    pages: u64,
) -> Result<(Reference<'_>, SharedSlice<SharedChunk>, bool), Errno> {
    let mut state = REGIONS.lock();
    let region = state.regions.get_mut(&id).ok_or(Errno::NotFound)?;
    if region.retired {
        return Err(Errno::PermissionDenied);
    }
    if region.pages != pages {
        return Err(Errno::LengthOutOfRange);
    }
    Ok((
        region.reference(facility, id),
        region.chunks.clone(),
        region.memory != SharedMemory::DmaCoherent,
    ))
}

/// Note that a device that snoops no cache is about to be given region `id`,
/// which no kernel consumer may then hold.
fn note_bypassed(id: u64) -> Result<(), Errno> {
    let mut state = REGIONS.lock();
    let region = state.regions.get_mut(&id).ok_or(Errno::NotFound)?;
    if region.kernel_held {
        return Err(Errno::Busy);
    }
    region.bypassed = true;
    Ok(())
}

/// Take the region [`map_device`] mapped at `place` of `process`'s device away
/// from it. The mapping stays filed until the unit confirms that, so whoever
/// looks for it in between finds the device may reach the region still.
///
/// # Errors
///
/// [`Errno::NotFound`] where it maps none there, [`Errno::Busy`] while another
/// call takes it away, and the errno of [`DmaError::Unconfirmed`] where the
/// device may reach it still: it stays mapped, its frames out of reuse, until a
/// later call, [`retry_unconfirmed`] or `process`'s end confirms it gone.
pub fn unmap_device(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    place: DevicePlace,
) -> Result<(), Errno> {
    let custodian = {
        let mut state = REGIONS.lock();
        let reach = state
            .devices
            .reach_mut(process, place)
            .ok_or(Errno::NotFound)?;
        if core::mem::replace(&mut reach.leaving, true) {
            return Err(Errno::Busy);
        }
        reach.custodian
    };
    if !take_back(&custodian, place.device_addr) {
        let mut state = REGIONS.lock();
        if let Some(reach) = state.devices.reach_mut(process, place) {
            reach.leaving = false;
            state.note_unconfirmed(process, place);
        }
        return Err(crate::live_producer::dma_errno(DmaError::Unconfirmed));
    }
    // `process`'s end may have taken the mapping out meanwhile, and given back
    // what it held.
    let taken = REGIONS.lock().take_reach(process, place);
    if let Some((id, reach)) = taken {
        reach.give_back(facility, id, true);
    }
    Ok(())
}

/// Take back again each region a call took from `process`'s device and its unit
/// could not confirm it lost: asked once the device was reset, or a context of
/// it is to end, when it may have. One it still cannot confirm waits for the
/// next.
pub fn retry_unconfirmed(facility: &dyn SharedMemFacility, process: ProcessId) {
    let mut from = Bound::Included((process, DevicePlace::FIRST));
    loop {
        let next = {
            let state = REGIONS.lock();
            let next = state.unconfirmed.range((from, Bound::Unbounded)).next();
            next.copied()
        };
        let Some((of, place)) = next.filter(|&(of, _)| of == process) else {
            return;
        };
        let _ = unmap_device(facility, of, place);
        from = Bound::Excluded((of, place));
    }
}

/// Where `process` last mapped a region at `device_addr` in context `context`
/// of its device, if one is there still.
#[must_use]
pub fn device_place(process: ProcessId, context: u32, device_addr: u64) -> Option<DevicePlace> {
    REGIONS.lock().devices.latest(process, context, device_addr)
}

/// The first place past `after` at which `process`'s device is mapped region
/// `id`.
#[must_use]
pub fn next_device_place(
    process: ProcessId,
    id: u64,
    after: Option<DevicePlace>,
) -> Option<DevicePlace> {
    REGIONS.lock().devices.next_of(process, id, after)
}

/// The most bytes a turn at the caches settles, and the most chunks a [`sync`]
/// reaches them in: what bounds how long either holds the CPU.
const SYNC_BYTES: usize = 1 << 20;
const SYNC_PIECES: usize = 16;

/// Settle the start of the `len` bytes from `offset` of the region `process`
/// maps at `base` between the CPUs' caches and every device that snoops none,
/// answering how many: what the CPUs wrote of them is then what such a device
/// reads, and what one wrote, whether or not it has the region still, is what
/// they read. All of them are at once where no such device was ever mapped the
/// region, or no CPU caches it.
///
/// A device writing the bytes as they are settled leaves either side any of
/// both, so a caller settles what a device wrote once it is done. Whole cache
/// lines are: bytes a CPU wrote in one a device wrote part of go over the
/// device's.
///
/// # Errors
///
/// [`Errno::NotFound`] where `process` maps no region at `base`,
/// [`Errno::LengthOutOfRange`] past the region's end, and the facility's
/// refusal.
pub fn sync(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    base: u64,
    (offset, len): (u64, u64),
) -> Result<u64, Errno> {
    let (_reference, chunks) = {
        let mut state = REGIONS.lock();
        let id = state
            .mappings
            .region_at(process, base)
            .ok_or(Errno::NotFound)?;
        let region = state.regions.get_mut(&id).ok_or(Errno::NotFound)?;
        let spanned = region.pages.saturating_mul(PAGE_SIZE as u64);
        if offset.checked_add(len).is_none_or(|end| end > spanned) {
            return Err(Errno::LengthOutOfRange);
        }
        if !region.wants_sync() {
            return Ok(len);
        }
        // Held while they are cleaned, as another thread may unmap it.
        (region.reference(facility, id), region.chunks.clone())
    };
    let bytes = offset..offset + len.min(SYNC_BYTES as u64);
    let mut settled = 0;
    for (phys, len) in pieces(&chunks, bytes).take(SYNC_PIECES) {
        facility.clean_region(phys, len)?;
        settled += len as u64;
    }
    Ok(settled)
}

/// Write a region's `chunks` back to memory and drop them from every CPU's
/// caches, giving the CPU up between turns to a task it is owed to: a region is
/// as long as whoever made it liked.
fn clean(facility: &dyn SharedMemFacility, chunks: &[SharedChunk]) -> Result<(), Errno> {
    for (phys, len) in pieces(chunks, 0..u64::MAX) {
        for done in (0..len).step_by(SYNC_BYTES) {
            facility.clean_region(phys + done as u64, SYNC_BYTES.min(len - done))?;
            let _ = yield_if_owed();
        }
    }
    Ok(())
}

/// Where the `bytes` of a region of `chunks` lie, in order: each piece a
/// physical address and a length.
fn pieces(chunks: &[SharedChunk], bytes: Range<u64>) -> impl Iterator<Item = (u64, usize)> + '_ {
    let first = chunks.partition_point(|chunk| chunk.span().end <= bytes.start);
    chunks
        .get(first..)
        .unwrap_or_default()
        .iter()
        .map_while(move |chunk| {
            let span = chunk.span();
            let from = bytes.start.max(span.start);
            let len = bytes.end.min(span.end).checked_sub(from)?;
            let len = usize::try_from(len).ok().filter(|&len| len != 0)?;
            Some((chunk.phys_base + (from - span.start), len))
        })
}

/// A shared mapping whose page-table entries are gone but whose reference is
/// still held, so the region's frames outlive every view the caller has yet
/// to withdraw them from. Dropping it releases the reference, freeing the
/// frames if it was the last.
#[must_use = "the reference is released when this is dropped"]
pub struct Unmapped<'f> {
    reference: Reference<'f>,
    len: usize,
}

impl Unmapped<'_> {
    /// The byte length released — the registry's own record of the region.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` if the region is zero-length (never the case for a live
    /// region — creation requires at least one page).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Release `process`'s shared mapping based at `base`, tearing down its
/// page-table entries in the calling task's own space; the reference goes
/// when the returned [`Unmapped`] is dropped, and the region's frames are
/// zeroed and freed at the last one.
///
/// The region's pages leave `retire`'s view, the process's address-space
/// snapshot, before this returns, so no copy can reach frames a release has
/// freed.
///
/// # Errors
///
/// As [`unmap_with`].
pub fn unmap<'f>(
    facility: &'f dyn SharedMemFacility,
    process: ProcessId,
    base: u64,
    retire: &mut dyn Retire,
) -> Result<Unmapped<'f>, Errno> {
    unmap_with(facility, process, base, None, |base, len| {
        facility.unmap_region(base, len, retire)
    })
}

/// [`unmap`], tearing the page-table entries down through `unmap_entries`,
/// which may reach a space other than the caller's own. With `region`, only
/// a mapping of that region is released, so a caller that looked the base up
/// earlier cannot release whatever was mapped there since.
///
/// # Errors
///
/// [`Errno::NotFound`] if `base` names no live shared mapping of `process`
/// (of `region`, when given), or `unmap_entries`' error. The reference is
/// released only once the entries are gone, or `unmap_entries` found none
/// ([`Errno::NotFound`]): after any other failure some may still map the
/// frames, so the region is kept allocated rather than freed under them.
pub fn unmap_with(
    facility: &dyn SharedMemFacility,
    process: ProcessId,
    base: u64,
    region: Option<u64>,
    unmap_entries: impl FnOnce(u64, usize) -> Result<(), Errno>,
) -> Result<Unmapped<'_>, Errno> {
    // Find and remove the mapping record and recover its region's length
    // under the lock; the reference is held by the returned guard.
    let (id, len) = {
        let mut state = REGIONS.lock();
        let id = state
            .mappings
            .region_at(process, base)
            .filter(|&mapped| region.is_none_or(|region| region == mapped))
            .ok_or(Errno::NotFound)?;
        state.mappings.take(process, base);
        let region = state.regions.get(&id).ok_or(Errno::NotFound)?;
        (id, region_len_bytes(region.pages))
    };
    let unmapped = Unmapped {
        reference: Reference { facility, id },
        len,
    };
    match unmap_entries(base, len) {
        Ok(()) => Ok(unmapped),
        Err(Errno::NotFound) => Err(Errno::NotFound),
        Err(err) => {
            unmapped.reference.keep();
            Err(err)
        }
    }
}

/// The base at which `process` maps region `id`, if it maps it.
#[must_use]
pub fn mapping_of(process: ProcessId, id: u64) -> Option<u64> {
    REGIONS.lock().mappings.next_of(process, id, None)
}

/// Retire region `id` once the node it was conferred through has left the
/// tree: it takes no new mapping, hold, delegation or conferral, while the
/// mappings already made keep it alive until they go.
pub fn retire(id: u64) {
    if let Some(region) = REGIONS.lock().regions.get_mut(&id) {
        region.retired = true;
    }
}

/// Whether region `id` is [`retire`]d. A region that no longer exists is not.
#[must_use]
pub fn is_retired(id: u64) -> bool {
    REGIONS
        .lock()
        .regions
        .get(&id)
        .is_some_and(|region| region.retired)
}

/// Whether region `id` still exists: some mapping or hold keeps it. A released
/// region's id is not issued again, so once this answers `false` it always will.
#[must_use]
pub fn exists(id: u64) -> bool {
    REGIONS.lock().regions.contains_key(&id)
}

/// Whether region `id`, which `process` carved for its device
/// ([`create_dma`]), still [`exists`], whether or not `process` maps it.
#[must_use]
pub fn lives(process: ProcessId, id: u64) -> bool {
    REGIONS.lock().carves.contains(&(process, id))
}

/// Drop one reference to region `id`, releasing its frames if this was the
/// last one: to the allocator, or to its node's custody for a DMA region an
/// untranslated device may still reach. The shared release step behind a
/// [`Reference`], a [`Reach`] given back, [`reclaim_process`] and a
/// [`KernelHold`] drop.
fn release_ref(facility: &dyn SharedMemFacility, id: u64) {
    let mut state = REGIONS.lock();
    let Some(region) = state.regions.get_mut(&id) else {
        return;
    };
    region.refs -= 1;
    if region.refs > 0 {
        return;
    }
    // Filed before its unit is asked, so its driver's end finds it whatever the
    // unit answers.
    if let Some((driver, place)) = state.leave_to_device(id) {
        drop(state);
        let _ = unmap_device(facility, driver, place);
        return;
    }
    let released = state.take_region(id);
    drop(state);
    if let Some(region) = released {
        match region.dma {
            None => facility.free_region(&region.chunks, None),
            Some(dma) => dma.release(facility, &region.chunks),
        }
    }
}

/// A **kernel** consumer's counted hold on a shared region: the region's
/// frames stay alive (and are reached through the kernel direct map, never
/// a user mapping) until the hold is dropped.
///
/// The consumers are the block client and the served filesystems' proxies,
/// which drive a user-space service through its shared data window. Holding
/// a reference here is what makes the owner's exit safe: the owner's
/// mappings are reclaimed, but the frames are freed only when the kernel's
/// hold also drops, so the kernel never reads through a dangling window.
///
/// The region is reached a chunk at a time, so a window the allocator could
/// only find in pieces is held like one it found whole. A region has one
/// kernel hold at a time.
pub struct KernelHold {
    facility: &'static dyn SharedMemFacility,
    id: u64,
    /// The region's chunks in order, end to end from its first byte.
    segments: SmallVec<Segment, 1>,
    len: usize,
}

/// One chunk of a held region: `len` of the region's bytes from `start`, as
/// the kernel reaches them at `base`.
#[derive(Clone, Copy)]
struct Segment {
    base: NonNull<u8>,
    start: usize,
    len: usize,
}

// SAFETY: the hold owns a counted reference on kernel-owned frames reached
// through the kernel direct map, so every segment stays valid for the
// hold's whole life on any CPU. It forms no reference over them, and copies
// through them only in `copy_in` and `copy_out`, whose callers keep
// concurrent copies off each other's bytes; the registry admits no second
// hold whose copies could meet them.
unsafe impl Send for KernelHold {}
// SAFETY: as for `Send`.
unsafe impl Sync for KernelHold {}

impl KernelHold {
    /// Copy `data` into the region from byte `offset`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`], copying nothing, where `data` runs past
    /// the region's end.
    ///
    /// # Safety
    ///
    /// No other copy into or out of these bytes of the region runs at the
    /// same time.
    pub unsafe fn copy_in(&self, offset: usize, data: &[u8]) -> Result<(), Errno> {
        self.pieces(offset, data.len(), |at, done, count| {
            // SAFETY: the piece is `count` bytes of one segment, which the
            // caller copies alone, and `done + count` is within `data`. The
            // copy is raw, so no reference is formed over memory the region's
            // driver shares.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(done), at.as_ptr(), count) };
        })
    }

    /// Copy the region's bytes from `offset` into `out`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`], copying nothing, where `out` runs past
    /// the region's end.
    ///
    /// # Safety
    ///
    /// As [`Self::copy_in`].
    pub unsafe fn copy_out(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let to = out.as_mut_ptr();
        self.pieces(offset, out.len(), |at, done, count| {
            // SAFETY: as in `copy_in`, into `count` bytes of `out` from
            // `done`. A torn write by the driver yields wrong bytes, never
            // unsafety.
            unsafe { core::ptr::copy_nonoverlapping(at.as_ptr(), to.add(done), count) };
        })
    }

    /// Run `each` over the pieces `[offset, offset + len)` falls in, in
    /// order: where a piece lies, how far into the range it starts, and its
    /// length. [`Errno::LengthOutOfRange`], running nothing, past the
    /// region's end.
    fn pieces(
        &self,
        offset: usize,
        len: usize,
        mut each: impl FnMut(NonNull<u8>, usize, usize),
    ) -> Result<(), Errno> {
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= self.len)
            .ok_or(Errno::LengthOutOfRange)?;
        let first = self
            .segments
            .partition_point(|segment| segment.start + segment.len <= offset);
        for segment in self.segments.get(first..).unwrap_or_default() {
            let from = offset.max(segment.start);
            let to = end.min(segment.start + segment.len);
            if from >= to {
                break;
            }
            // SAFETY: `from` lies inside the segment, which spans `len` bytes
            // from `start`.
            let at = unsafe { segment.base.add(from - segment.start) };
            each(at, from - offset, to - from);
        }
        Ok(())
    }

    /// Region length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` if the region is zero-length (never the case for a live
    /// region — creation requires at least one page).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for KernelHold {
    fn drop(&mut self) {
        release_hold(self.facility, self.id);
    }
}

/// Let go of the kernel's hold on region `id`, freeing the region if the
/// hold was its last reference.
fn release_hold(facility: &dyn SharedMemFacility, id: u64) {
    if let Some(region) = REGIONS.lock().regions.get_mut(&id) {
        region.kernel_held = false;
    }
    release_ref(facility, id);
}

#[cfg(test)]
impl KernelHold {
    /// A hold over caller-owned test memory, bypassing the registry: the
    /// inert facility's release is a no-op for the unknown id, so dropping
    /// the hold never frees anything. The caller keeps the pointed-to
    /// buffer alive for the hold's life.
    pub(crate) fn for_test(base: NonNull<u8>, len: usize) -> Self {
        let mut segments = SmallVec::new();
        assert!(
            segments
                .try_push(Segment {
                    base,
                    start: 0,
                    len,
                })
                .is_ok(),
            "the inline slot holds it"
        );
        Self {
            facility: &crate::devres::NULL_SHARED_MEM_FACILITY,
            id: 0,
            segments,
            len,
        }
    }
}

/// Take a kernel-side counted hold on region `id`, translating each of its
/// chunks through the kernel direct map.
///
/// # Errors
///
/// [`Errno::NotFound`] if the region was torn down,
/// [`Errno::PermissionDenied`] if it is [`retire`]d,
/// [`Errno::NotImplemented`] for a DMA region or one ever mapped into a device
/// that snoops no cache, which the kernel cannot read coherently, or when the
/// facility cannot reach every chunk,
/// [`Errno::Busy`] while another kernel hold on it lives,
/// [`Errno::OutOfMemory`] when the hold's chunk list cannot be allocated, and
/// [`Errno::LengthOutOfRange`] for chunks spanning more bytes than an offset
/// names. A refused hold releases its reference again.
pub fn kernel_hold(facility: &'static dyn SharedMemFacility, id: u64) -> Result<KernelHold, Errno> {
    let chunks = {
        let mut state = REGIONS.lock();
        let region = state.regions.get_mut(&id).ok_or(Errno::NotFound)?;
        if region.retired {
            return Err(Errno::PermissionDenied);
        }
        // A hold reads through the cacheable direct map, which such a device's
        // writes went past.
        if region.dma.is_some() || region.bypassed {
            return Err(Errno::NotImplemented);
        }
        if region.kernel_held {
            return Err(Errno::Busy);
        }
        region.refs += 1;
        region.kernel_held = true;
        region.chunks.clone()
    };
    match reach(facility, &chunks) {
        Ok((segments, len)) => Ok(KernelHold {
            facility,
            id,
            segments,
            len,
        }),
        Err(err) => {
            release_hold(facility, id);
            Err(err)
        }
    }
}

/// `chunks` as the kernel reaches them, end to end from the region's first
/// byte, with the bytes they span: [`Errno::NotImplemented`] where it cannot
/// reach one, [`Errno::OutOfMemory`] where the list cannot be allocated, and
/// [`Errno::LengthOutOfRange`] for chunks spanning more bytes than an offset
/// names.
fn reach(
    facility: &dyn SharedMemFacility,
    chunks: &[SharedChunk],
) -> Result<(SmallVec<Segment, 1>, usize), Errno> {
    let mut segments = SmallVec::new();
    segments
        .try_reserve(chunks.len())
        .map_err(|_| Errno::OutOfMemory)?;
    let mut start: usize = 0;
    for chunk in chunks {
        let base = facility.kernel_window(chunk).ok_or(Errno::NotImplemented)?;
        let len = chunk.bytes().ok_or(Errno::LengthOutOfRange)?;
        segments
            .try_push(Segment { base, start, len })
            .map_err(|_| Errno::OutOfMemory)?;
        start = start.checked_add(len).ok_or(Errno::LengthOutOfRange)?;
    }
    Ok((segments, start))
}

/// Reclaim every shared mapping `process` held when it exits or is torn down,
/// and everything it mapped into its device, dropping each reference and
/// freeing any region whose last reference this releases. Does **not** tear
/// down page-table entries (the task's address space is being destroyed). Its
/// device's domains are to have ended first, so each mapping confirms at once.
/// Idempotent.
///
/// A DMA region `process` carved and still maps is orphaned first, so its
/// frames reach the quarantine rather than the allocator. Returns the bytes of
/// the blocks orphaned, which join the process's own quarantined carves in its
/// audit record.
#[must_use]
pub fn reclaim_process(facility: &dyn SharedMemFacility, process: ProcessId) -> u64 {
    loop {
        let taken = {
            let mut state = REGIONS.lock();
            let first = state.devices.first(process);
            first.and_then(|place| Some((place, state.take_reach(process, place)?)))
        };
        let Some((place, (id, reach))) = taken else {
            break;
        };
        let lost = take_back(&reach.custodian, place.device_addr);
        reach.give_back(facility, id, lost);
    }
    let mut orphaned: u64 = 0;
    loop {
        let parted = REGIONS.lock().disown_next(process);
        let Some(blocks) = parted else {
            break;
        };
        orphaned = orphaned.saturating_add(blocks);
    }
    loop {
        let taken = {
            let mut state = REGIONS.lock();
            let first = state.mappings.first(process);
            first.and_then(|base| state.mappings.take(process, base))
        };
        let Some((id, ())) = taken else {
            break;
        };
        release_ref(facility, id);
    }
    orphaned
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    extern crate std;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::boxed::Box;
    use std::sync::Mutex;
    use std::vec::Vec;
    use tairix_kernel_mem::Unpublished;

    /// A process no other test names: every test's mappings lie in one
    /// registry, and go with whoever made them.
    fn process() -> ProcessId {
        ProcessId(crate::test_boot::claim_peer_task())
    }

    /// A deterministic [`SharedMemFacility`] double: it hands out a distinct
    /// physical base per allocation, derives the mapped VA from it, and
    /// records every `unmap` / `free` so a test can assert the refcounted
    /// zero-on-free fires exactly once at the last reference. Per-test (passed
    /// in), so the global `REGIONS` is the only shared state.
    struct FakeFacility {
        next_phys: AtomicU64,
        maps: Mutex<Vec<(u64, u64)>>,
        map_memory: Mutex<Vec<SharedMemory>>,
        /// How the device of each region carved for one meets the caches.
        drawn_for: Mutex<Vec<DmaCoherence>>,
        unmaps: Mutex<Vec<(u64, usize)>>,
        frees: Mutex<Vec<(u64, u32, u64)>>,
        /// The node each freed region was carved for, if for a device.
        freed_for: Mutex<Vec<Option<u32>>>,
        surrendered: Mutex<Vec<(u64, u32, u64)>>,
        fail_dma_alloc: bool,
        fail_map: bool,
        /// Breaks a contiguous backing into blocks, as no facility may.
        split_contiguous: bool,
        /// The largest region the window has a free run for; none is
        /// unbounded.
        window_room: Option<u64>,
    }

    impl FakeFacility {
        fn new() -> Self {
            Self {
                // A high, page-aligned base unlikely to collide with anything
                // a test reasons about; each alloc bumps it.
                next_phys: AtomicU64::new(0x1_0000_0000),
                maps: Mutex::new(Vec::new()),
                map_memory: Mutex::new(Vec::new()),
                drawn_for: Mutex::new(Vec::new()),
                unmaps: Mutex::new(Vec::new()),
                frees: Mutex::new(Vec::new()),
                freed_for: Mutex::new(Vec::new()),
                surrendered: Mutex::new(Vec::new()),
                fail_dma_alloc: false,
                fail_map: false,
                split_contiguous: false,
                window_room: None,
            }
        }
        fn va_for(phys: u64) -> u64 {
            0x9000_0000_0000 + phys
        }

        /// `pages` as whole blocks, each at a distinct base as a fragmented
        /// allocator would hand them out.
        fn scattered(&self, pages: u64) -> Vec<SharedChunk> {
            SharedChunk::whole_blocks(pages, |_| {
                self.next_phys.fetch_add(0x10_0000, Ordering::Relaxed)
            })
        }
    }

    impl SharedMemFacility for FakeFacility {
        fn window_room(&self, pages: u64) -> Result<(), Errno> {
            match self.window_room {
                Some(room) if pages > room => Err(Errno::OutOfMemory),
                _ => Ok(()),
            }
        }
        fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
            Ok(self.scattered(pages))
        }
        fn alloc_dma_region(
            &self,
            pages: u64,
            backing: DmaBacking,
            coherence: DmaCoherence,
        ) -> Result<Vec<SharedChunk>, Errno> {
            if self.fail_dma_alloc {
                return Err(Errno::OutOfMemory);
            }
            self.drawn_for.lock().unwrap().push(coherence);
            let limit = match backing {
                DmaBacking::Contiguous { .. } if self.split_contiguous => {
                    return Ok(self.scattered(pages));
                }
                DmaBacking::Contiguous { limit } => limit,
                DmaBacking::Scattered { .. } => return Ok(self.scattered(pages)),
            };
            let phys = self.next_phys.fetch_add(0x10_0000, Ordering::Relaxed);
            if limit != 0 && phys >= limit {
                return Err(Errno::OutOfRange);
            }
            Ok(alloc::vec![SharedChunk {
                phys_base: phys,
                order: pages.next_power_of_two().trailing_zeros(),
                pages,
                start: 0,
            }])
        }
        fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
            if self.fail_map {
                return Err(Errno::OutOfMemory);
            }
            // Record the first chunk's base and the total page count, so a
            // test can assert the mapped extent without knowing the split.
            let total: u64 = chunks.iter().map(|c| c.pages).sum();
            let first = chunks[0].phys_base;
            self.maps.lock().unwrap().push((first, total));
            self.map_memory.lock().unwrap().push(memory);
            Ok(Self::va_for(first))
        }
        fn unmap_region(&self, base: u64, len: usize, _: &mut dyn Retire) -> Result<(), Errno> {
            self.unmaps.lock().unwrap().push((base, len));
            Ok(())
        }
        fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>) {
            for c in chunks {
                self.frees
                    .lock()
                    .unwrap()
                    .push((c.phys_base, c.order, c.pages));
            }
            self.freed_for
                .lock()
                .unwrap()
                .push(device.map(|device| device.node));
        }
        fn surrender_region(&self, chunks: &[SharedChunk], custodian: &DmaCustodian) {
            for c in chunks {
                custodian
                    .custody()
                    .hold(custodian.node, custodian.generation, c.block());
                self.surrendered
                    .lock()
                    .unwrap()
                    .push((c.phys_base, c.order, c.pages));
            }
        }
    }

    #[test]
    fn create_maps_and_grants_an_owner_reference() {
        let fac = FakeFacility::new();
        let owner = process();
        let (va, id) = create(&fac, owner, 2, &mut Unpublished).expect("create");
        // The owner's mapping was created and the VA flows back from the
        // facility.
        assert_eq!(fac.maps.lock().unwrap().len(), 1);
        assert_eq!(fac.maps.lock().unwrap()[0].1, 2, "two pages mapped");
        assert_eq!(va, FakeFacility::va_for(fac.maps.lock().unwrap()[0].0));
        // Cleanup: the owner releases its only reference, freeing the region.
        drop(unmap(&fac, owner, va, &mut Unpublished).expect("unmap"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1, "freed at last ref");
        // The id is unforgeable to a later map once the region is gone.
        assert_eq!(
            map(&fac, owner, id, usize::MAX, &mut Unpublished),
            Err(Errno::NotFound)
        );
    }

    /// A region exists while any mapping keeps it, and once its last goes it
    /// is gone for good: its id is not issued again.
    #[test]
    fn a_region_exists_until_its_last_mapping_goes() {
        let fac = FakeFacility::new();
        let (owner, grantee) = (process(), process());
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmap"));
        assert!(exists(id), "a grantee's mapping keeps it");
        drop(unmap(&fac, grantee, grantee_va, &mut Unpublished).expect("grantee unmap"));
        assert!(!exists(id));
        let (va, next) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        assert_ne!(next, id, "a released id is not issued again");
        assert!(exists(next));
        drop(unmap(&fac, owner, va, &mut Unpublished).expect("unmap"));
    }

    #[test]
    fn region_frees_only_when_the_last_reference_is_released() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        // A grantee maps the same region: refs = 2. The reported length is
        // the registry's own record of the one-page region, never a claim.
        let (grantee_va, grantee_len) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        assert_eq!(grantee_len, PAGE_SIZE);
        assert_eq!(fac.maps.lock().unwrap().len(), 2);

        // The owner releases first: ref drops to 1, the frames are NOT freed
        // while the grantee still maps them (no use-after-free).
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmap"));
        assert!(
            fac.frees.lock().unwrap().is_empty(),
            "not freed while a grantee still maps the region"
        );
        // The grantee releases last: now the region's frames are scrubbed and
        // freed exactly once.
        drop(unmap(&fac, grantee, grantee_va, &mut Unpublished).expect("grantee unmap"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1, "freed at last ref");
        assert_eq!(
            fac.unmaps.lock().unwrap().len(),
            2,
            "both mappings torn down"
        );
    }

    /// Maps, then leaves the registry no room to record the mapping and
    /// cannot take it down again: a full heap and a failed unmap together.
    struct Unrecordable {
        inner: FakeFacility,
        stuck: AtomicBool,
    }

    impl SharedMemFacility for Unrecordable {
        fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
            self.inner.alloc_region(pages)
        }
        fn alloc_dma_region(
            &self,
            pages: u64,
            backing: DmaBacking,
            coherence: DmaCoherence,
        ) -> Result<Vec<SharedChunk>, Errno> {
            self.inner.alloc_dma_region(pages, backing, coherence)
        }
        fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
            let va = self.inner.map_region(chunks, memory)?;
            if self.stuck.load(Ordering::Relaxed) {
                crate::test_alloc::refuse_allocations_on_current_thread(true);
            }
            Ok(va)
        }
        fn unmap_region(
            &self,
            base: u64,
            len: usize,
            retire: &mut dyn Retire,
        ) -> Result<(), Errno> {
            crate::test_alloc::refuse_allocations_on_current_thread(false);
            if self.stuck.load(Ordering::Relaxed) {
                return Err(Errno::BadAddress);
            }
            self.inner.unmap_region(base, len, retire)
        }
        fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>) {
            self.inner.free_region(chunks, device);
        }
        fn surrender_region(&self, chunks: &[SharedChunk], custodian: &DmaCustodian) {
            self.inner.surrender_region(chunks, custodian);
        }
    }

    fn unrecordable(stuck: bool) -> Unrecordable {
        Unrecordable {
            inner: FakeFacility::new(),
            stuck: AtomicBool::new(stuck),
        }
    }

    /// A mapping that could not be recorded nor taken down still reaches the
    /// frames, so they are never handed back.
    #[test]
    fn a_region_an_unmap_could_not_take_down_keeps_its_frames() {
        let fac = unrecordable(true);
        assert_eq!(
            create(&fac, process(), 2, &mut Unpublished),
            Err(Errno::OutOfMemory)
        );
        assert!(fac.inner.frees.lock().unwrap().is_empty());

        let custody = leaked_custody();
        let made = create_dma(
            &fac,
            process(),
            custodian(custody),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        );
        assert_eq!(made.err(), Some(Errno::OutOfMemory));
        assert!(fac.inner.frees.lock().unwrap().is_empty());
        assert!(fac.inner.surrendered.lock().unwrap().is_empty());
        assert_eq!(
            *custody.unreserves.lock().unwrap(),
            [7],
            "its quarantine room goes back"
        );
    }

    /// A second mapping that could not be recorded nor taken down holds the
    /// region alive past its creator's own release.
    #[test]
    fn a_mapping_an_unmap_could_not_take_down_keeps_its_region_alive() {
        let fac = unrecordable(false);
        let creator = process();
        let (creator_va, id) = create(&fac, creator, 1, &mut Unpublished).expect("created");
        fac.stuck.store(true, Ordering::Relaxed);
        let mut grantees = Vec::new();
        // The registry has room for some before it asks for more.
        let refused = (0..100_000).find_map(|_| {
            let grantee = ProcessId(crate::test_boot::claim_peer_task());
            let mapped = map(&fac, grantee, id, usize::MAX, &mut Unpublished);
            crate::test_alloc::refuse_allocations_on_current_thread(false);
            grantees.push(grantee);
            mapped.err()
        });
        assert_eq!(refused, Some(Errno::OutOfMemory));
        fac.stuck.store(false, Ordering::Relaxed);
        drop(unmap(&fac, creator, creator_va, &mut Unpublished).expect("creator unmaps"));
        for grantee in grantees {
            assert_eq!(reclaim_process(&fac, grantee), 0);
        }
        assert!(
            fac.inner.frees.lock().unwrap().is_empty(),
            "a page may map it still"
        );
    }

    /// A facility on which the owner's last unmap lands while a grantee's map
    /// is installing its entries: the interleaving two CPUs can produce.
    struct UnmapDuringMap {
        inner: FakeFacility,
        owner: ProcessId,
        owner_va: AtomicU64,
    }

    impl SharedMemFacility for UnmapDuringMap {
        fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
            self.inner.alloc_region(pages)
        }
        fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
            let owner_va = self.owner_va.swap(0, Ordering::Relaxed);
            if owner_va != 0 {
                drop(
                    unmap(self, self.owner, owner_va, &mut Unpublished)
                        .expect("the owner's last unmap"),
                );
            }
            self.inner.map_region(chunks, memory)
        }
        fn unmap_region(
            &self,
            base: u64,
            len: usize,
            retire: &mut dyn Retire,
        ) -> Result<(), Errno> {
            self.inner.unmap_region(base, len, retire)
        }
        fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>) {
            self.inner.free_region(chunks, device);
        }
    }

    #[test]
    fn a_last_unmap_racing_a_map_cannot_free_the_frames_under_it() {
        let fac = UnmapDuringMap {
            inner: FakeFacility::new(),
            owner: process(),
            owner_va: AtomicU64::new(0),
        };
        let grantee = process();
        let (owner_va, id) = create(&fac, fac.owner, 1, &mut Unpublished).expect("create");
        fac.owner_va.store(owner_va, Ordering::Relaxed);

        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("the grantee maps");
        assert!(
            fac.inner.frees.lock().unwrap().is_empty(),
            "freed while the grantee's entries were being installed"
        );
        drop(unmap(&fac, grantee, grantee_va, &mut Unpublished).expect("grantee unmap"));
        assert_eq!(fac.inner.frees.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_unmapped_region_is_freed_only_when_its_reference_goes() {
        let fac = FakeFacility::new();
        let owner = process();
        let (va, _) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let unmapped = unmap(&fac, owner, va, &mut Unpublished).expect("unmap");
        assert_eq!(unmapped.len(), PAGE_SIZE);
        assert_eq!(fac.unmaps.lock().unwrap().len(), 1, "entries torn down");
        assert!(
            fac.frees.lock().unwrap().is_empty(),
            "freed before the caller withdrew its view"
        );
        drop(unmapped);
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_mapping_is_found_by_region_and_torn_down_in_the_space_named() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        assert_eq!(mapping_of(grantee, id), Some(grantee_va));
        assert_eq!(mapping_of(owner, id), Some(owner_va));
        assert_eq!(mapping_of(grantee, id + 1), None);

        assert_eq!(
            unmap_with(&fac, grantee, grantee_va, Some(id + 1), |_, _| Ok(())).err(),
            Some(Errno::NotFound),
            "a base that maps another region is left alone"
        );
        let mut torn = Vec::new();
        let unmapped = unmap_with(&fac, grantee, grantee_va, Some(id), |base, len| {
            torn.push((base, len));
            Ok(())
        })
        .expect("the teardown succeeds");
        assert_eq!(torn, [(grantee_va, PAGE_SIZE)]);
        assert_eq!(
            fac.unmaps.lock().unwrap().len(),
            0,
            "the named space, not the caller's"
        );
        assert_eq!(mapping_of(grantee, id), None);
        drop(unmapped);
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmaps"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_teardown_that_failed_keeps_the_region_allocated() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        assert_eq!(
            unmap_with(&fac, grantee, grantee_va, None, |_, _| Err(
                Errno::BadAddress
            ))
            .err(),
            Some(Errno::BadAddress)
        );
        assert_eq!(mapping_of(grantee, id), None);
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmaps"));
        assert!(
            fac.frees.lock().unwrap().is_empty(),
            "an entry may still map the frames"
        );
    }

    #[test]
    fn a_teardown_that_found_nothing_mapped_releases_the_reference() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        assert_eq!(
            unmap_with(&fac, grantee, grantee_va, None, |_, _| Err(Errno::NotFound)).err(),
            Some(Errno::NotFound)
        );
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmaps"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_retired_region_takes_no_new_mapping_or_hold_but_keeps_its_own() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");
        assert!(!is_retired(id));
        retire(id);
        assert!(is_retired(id));
        assert_eq!(
            map(&fac, process(), id, usize::MAX, &mut Unpublished).err(),
            Some(Errno::PermissionDenied)
        );
        let hold_fac: &'static FakeFacility = crate::forever(Box::new(FakeFacility::new()));
        assert_eq!(
            kernel_hold(hold_fac, id).err(),
            Some(Errno::PermissionDenied)
        );
        assert_eq!(
            mapping_of(grantee, id),
            Some(grantee_va),
            "standing mappings stay"
        );
        drop(unmap(&fac, grantee, grantee_va, &mut Unpublished).expect("grantee unmaps"));
        assert!(
            fac.frees.lock().unwrap().is_empty(),
            "the owner still maps it"
        );
        drop(unmap(&fac, owner, owner_va, &mut Unpublished).expect("owner unmaps"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
        assert!(!is_retired(id), "a region that is gone is not retired");
    }

    #[test]
    fn reclaim_process_drops_references_and_frees_at_zero() {
        let fac = FakeFacility::new();
        let owner = process();
        let grantee = process();
        let (_owner_va, id) = create(&fac, owner, 1, &mut Unpublished).expect("create");
        let (_grantee_va, _) =
            map(&fac, grantee, id, usize::MAX, &mut Unpublished).expect("grantee maps");

        // Reclaiming the grantee (e.g. a class driver unloaded on hot-removal)
        // drops its reference but does not free the region — the owner still
        // holds it.
        assert_eq!(reclaim_process(&fac, grantee), 0);
        assert!(fac.frees.lock().unwrap().is_empty());
        // Reclaiming the owner drops the last reference: the region is freed.
        assert_eq!(reclaim_process(&fac, owner), 0);
        assert_eq!(fac.frees.lock().unwrap().len(), 1, "freed at last ref");
        // Reclaiming a task with no mappings is a benign no-op (idempotent).
        assert_eq!(reclaim_process(&fac, owner), 0);
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
    }

    /// The pages of memory a [`WindowFacility`] serves chunks from.
    const WINDOW_PAGES: usize = 8;

    /// A facility double that splits a region into single-page chunks and
    /// serves each from memory of its own, two pages apart and last chunk
    /// first, so a copy that strays past a chunk lands where a test sees it.
    /// A chunk past [`WINDOW_PAGES`] is one the kernel cannot reach.
    struct WindowFacility {
        inner: FakeFacility,
        /// The first chunk's frame.
        first: u64,
        /// Allocated whole once and never resized, so what it served stays
        /// valid.
        memory: Mutex<Vec<u8>>,
    }

    impl WindowFacility {
        fn new() -> &'static Self {
            let inner = FakeFacility::new();
            let first = inner.next_phys.load(Ordering::Relaxed);
            crate::forever(Box::new(Self {
                inner,
                first,
                memory: Mutex::new(std::vec![0; 2 * WINDOW_PAGES * PAGE_SIZE]),
            }))
        }

        /// Where the memory the `index`th chunk is served from begins.
        fn served_at(index: usize) -> usize {
            2 * (WINDOW_PAGES - 1 - index) * PAGE_SIZE
        }

        /// A copy of `len` bytes of the memory from `at`.
        fn bytes(&self, at: usize, len: usize) -> Vec<u8> {
            self.memory.lock().unwrap()[at..at + len].to_vec()
        }
    }

    impl SharedMemFacility for WindowFacility {
        fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
            let mut chunks = Vec::new();
            for start in 0..pages {
                let phys = self
                    .inner
                    .next_phys
                    .fetch_add(PAGE_SIZE as u64, Ordering::Relaxed);
                chunks.push(SharedChunk {
                    phys_base: phys,
                    order: 0,
                    pages: 1,
                    start,
                });
            }
            Ok(chunks)
        }
        fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
            self.inner.map_region(chunks, memory)
        }
        fn unmap_region(
            &self,
            base: u64,
            len: usize,
            retire: &mut dyn Retire,
        ) -> Result<(), Errno> {
            self.inner.unmap_region(base, len, retire)
        }
        fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>) {
            self.inner.free_region(chunks, device);
        }
        fn alloc_dma_region(
            &self,
            pages: u64,
            backing: DmaBacking,
            coherence: DmaCoherence,
        ) -> Result<Vec<SharedChunk>, Errno> {
            self.inner.alloc_dma_region(pages, backing, coherence)
        }
        fn kernel_window(&self, chunk: &SharedChunk) -> Option<NonNull<u8>> {
            let index = chunk.phys_base.checked_sub(self.first)? / PAGE_SIZE as u64;
            let index = usize::try_from(index)
                .ok()
                .filter(|&index| index < WINDOW_PAGES)?;
            // `as_mut_ptr` forms no reference over the memory, so what it
            // served before stays usable.
            let mut memory = self.memory.lock().unwrap();
            NonNull::new(memory.as_mut_ptr().wrapping_add(Self::served_at(index)))
        }
    }

    #[test]
    fn kernel_hold_keeps_the_region_alive_past_the_owner() {
        let fac = WindowFacility::new();
        let owner = process();
        let (_va, id) = create(fac, owner, 1, &mut Unpublished).expect("create");
        let hold = kernel_hold(fac, id).expect("kernel hold");
        assert_eq!(hold.len(), PAGE_SIZE);
        assert!(!hold.is_empty());

        // The owner exits: its mapping is reclaimed, but the kernel's hold
        // keeps the frames alive.
        assert_eq!(reclaim_process(fac, owner), 0);
        assert!(fac.inner.frees.lock().unwrap().is_empty());
        // Dropping the hold releases the last reference and frees exactly
        // once.
        drop(hold);
        assert_eq!(fac.inner.frees.lock().unwrap().len(), 1);
        // The region is gone: a later hold fails closed.
        assert_eq!(kernel_hold(fac, id).err(), Some(Errno::NotFound));
    }

    /// A window the allocator found only in pieces is held whole, each chunk
    /// reached where it lies, so a served filesystem mounts on a fragmented
    /// machine.
    #[test]
    fn a_region_the_allocator_split_is_held_across_its_chunks() {
        let fac = WindowFacility::new();
        let owner = process();
        let (va, id) = create(fac, owner, 3, &mut Unpublished).expect("create");
        let hold = kernel_hold(fac, id).expect("held in three pieces");
        assert_eq!(hold.len(), 3 * PAGE_SIZE);
        let pattern: Vec<u8> = (0..3 * PAGE_SIZE)
            .map(|at| u8::try_from(at % 251).unwrap())
            .collect();
        // SAFETY: this test makes the hold's only copies.
        unsafe { hold.copy_in(0, &pattern) }.expect("the whole region");
        for chunk in 0..3 {
            let at = WindowFacility::served_at(chunk);
            assert_eq!(
                fac.bytes(at, PAGE_SIZE),
                &pattern[chunk * PAGE_SIZE..(chunk + 1) * PAGE_SIZE],
                "chunk {chunk} holds its own page"
            );
            assert!(
                fac.bytes(at + PAGE_SIZE, PAGE_SIZE)
                    .iter()
                    .all(|&byte| byte == 0),
                "nothing strays past chunk {chunk}"
            );
        }
        let mut across = [0u8; 6];
        // SAFETY: as above.
        unsafe { hold.copy_out(PAGE_SIZE - 3, &mut across) }.expect("across a seam");
        assert_eq!(across[..], pattern[PAGE_SIZE - 3..PAGE_SIZE + 3]);
        let mut second = std::vec![0u8; PAGE_SIZE];
        // SAFETY: as above.
        unsafe { hold.copy_out(PAGE_SIZE, &mut second) }.expect("one whole chunk");
        assert_eq!(second, &pattern[PAGE_SIZE..2 * PAGE_SIZE]);
        drop(hold);
        drop(unmap(fac, owner, va, &mut Unpublished).expect("unmap"));
        assert_eq!(
            fac.inner.frees.lock().unwrap().len(),
            3,
            "every chunk freed once"
        );
    }

    /// A copy running past the region is refused whole: nothing is written,
    /// and nothing read.
    #[test]
    fn a_copy_past_a_held_region_moves_nothing() {
        let fac = WindowFacility::new();
        let owner = process();
        let (va, id) = create(fac, owner, 2, &mut Unpublished).expect("create");
        let hold = kernel_hold(fac, id).expect("held");
        let end = hold.len();
        // SAFETY: this test makes the hold's only copies.
        unsafe {
            assert_eq!(hold.copy_in(end - 2, &[7; 4]), Err(Errno::LengthOutOfRange));
            assert_eq!(hold.copy_in(usize::MAX, &[7]), Err(Errno::LengthOutOfRange));
            assert_eq!(hold.copy_in(end, &[]), Ok(()));
        }
        assert!(
            fac.bytes(WindowFacility::served_at(1), PAGE_SIZE)
                .iter()
                .all(|&byte| byte == 0),
            "nothing written"
        );
        let mut out = [9u8; 4];
        // SAFETY: as above.
        let read = unsafe { hold.copy_out(end - 2, &mut out) };
        assert_eq!(read, Err(Errno::LengthOutOfRange));
        assert_eq!(out, [9; 4], "nothing read");
        drop(hold);
        drop(unmap(fac, owner, va, &mut Unpublished).expect("unmap"));
    }

    /// A region the kernel reaches only in part is not held, and the refused
    /// hold gives its reference back.
    #[test]
    fn a_region_the_kernel_reaches_only_in_part_is_not_held() {
        let fac = WindowFacility::new();
        let owner = process();
        let pages = WINDOW_PAGES + 1;
        let (va, id) = create(fac, owner, pages as u64, &mut Unpublished).expect("create");
        assert_eq!(kernel_hold(fac, id).err(), Some(Errno::NotImplemented));
        assert_eq!(
            kernel_hold(fac, id).err(),
            Some(Errno::NotImplemented),
            "a refused hold leaves none behind"
        );
        drop(unmap(fac, owner, va, &mut Unpublished).expect("unmap"));
        assert_eq!(
            fac.inner.frees.lock().unwrap().len(),
            pages,
            "freed at the last reference"
        );
    }

    /// A region is held by one kernel consumer at a time: a second hold is
    /// refused, taking no reference, and one let go may be taken again.
    #[test]
    fn a_region_has_one_kernel_hold_at_a_time() {
        let fac = WindowFacility::new();
        let owner = process();
        let (va, id) = create(fac, owner, 1, &mut Unpublished).expect("create");
        let first = kernel_hold(fac, id).expect("held");
        assert_eq!(kernel_hold(fac, id).err(), Some(Errno::Busy));
        drop(first);
        let again = kernel_hold(fac, id).expect("held again once let go");
        drop(unmap(fac, owner, va, &mut Unpublished).expect("unmap"));
        assert!(
            fac.inner.frees.lock().unwrap().is_empty(),
            "the hold keeps it"
        );
        drop(again);
        assert_eq!(
            fac.inner.frees.lock().unwrap().len(),
            1,
            "freed at the last reference"
        );
    }

    #[test]
    fn kernel_hold_fails_closed_when_the_kernel_cannot_reach_the_frames() {
        // `FakeFacility` inherits the fail-closed default `kernel_window`.
        let fac: &'static FakeFacility = crate::forever(Box::new(FakeFacility::new()));
        let owner = process();
        let (va, id) = create(fac, owner, 1, &mut Unpublished).expect("create");
        assert_eq!(kernel_hold(fac, id).err(), Some(Errno::NotImplemented));
        // The failed hold released its reference: the owner's unmap still
        // frees exactly once.
        drop(unmap(fac, owner, va, &mut Unpublished).expect("unmap"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
    }

    /// A custody recording every reservation, surrender and return, so a test
    /// can assert a DMA region reserves its node's custody for exactly its
    /// life.
    #[derive(Default)]
    struct FakeCustody {
        reserves: Mutex<Vec<u32>>,
        unreserves: Mutex<Vec<u32>>,
        held: Mutex<Vec<(u32, u64, u64)>>,
        refuse: bool,
    }

    impl tairix_kernel_mem::DmaCustody for FakeCustody {
        fn reserve(&self, node: u32) -> Result<(), tairix_kernel_mem::DmaError> {
            if self.refuse {
                return Err(tairix_kernel_mem::DmaError::Alloc(
                    tairix_kernel_mem::AllocError::OutOfMemory,
                ));
            }
            self.reserves.lock().unwrap().push(node);
            Ok(())
        }
        fn unreserve(&self, node: u32) {
            self.unreserves.lock().unwrap().push(node);
        }
        fn hold(&self, node: u32, generation: u64, block: tairix_kernel_mem::FrameBlock) {
            self.held
                .lock()
                .unwrap()
                .push((node, generation, block.frame.start().as_u64()));
        }
    }

    fn custodian(custody: &'static FakeCustody) -> DmaCustodian {
        custodian_of(custody, DmaCoherence::Snooped)
    }

    fn custodian_of(custody: &'static FakeCustody, coherence: DmaCoherence) -> DmaCustodian {
        DmaCustodian::untranslated(7, 3, custody, coherence)
    }

    fn leaked_custody() -> &'static FakeCustody {
        crate::forever(Box::new(FakeCustody::default()))
    }

    #[test]
    fn a_window_with_no_room_is_refused_before_anything_is_drawn() {
        let fac = FakeFacility {
            window_room: Some(1),
            ..FakeFacility::new()
        };
        let custody = leaked_custody();
        let drawn = || fac.next_phys.load(Ordering::Relaxed);
        let before = drawn();
        assert_eq!(
            create(&fac, process(), 2, &mut Unpublished),
            Err(Errno::OutOfMemory)
        );
        assert_eq!(
            create_dma(
                &fac,
                process(),
                custodian(custody),
                2,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            )
            .err(),
            Some(Errno::OutOfMemory)
        );
        assert_eq!(drawn(), before, "no backing was drawn");
        assert!(
            custody.reserves.lock().unwrap().is_empty(),
            "nor custody reserved"
        );
        assert!(fac.maps.lock().unwrap().is_empty());
    }

    #[test]
    fn a_dma_region_is_mapped_alike_everywhere_and_frees_once_its_creator_let_go() {
        use DmaCaching::{Coherent, Settled};
        use DmaCoherence::{Snooped, Unsnooped};
        for (coherence, caching, memory) in [
            (Unsnooped, Coherent, SharedMemory::DmaCoherent),
            (Unsnooped, Settled, SharedMemory::DmaSettled),
            (Snooped, Coherent, SharedMemory::DmaSnooped),
            (Snooped, Settled, SharedMemory::DmaSnooped),
        ] {
            let fac = FakeFacility::new();
            let custody = leaked_custody();
            let creator = process();
            let consumer = process();
            let made = create_dma(
                &fac,
                creator,
                custodian_of(custody, coherence),
                3,
                (0, DmaAccess::ReadWrite, caching),
                &mut Unpublished,
            )
            .expect("carves");
            assert_eq!(*fac.drawn_for.lock().unwrap(), [coherence]);
            // The region is the three pages asked, though a four-page block
            // holds them, so a consumer bounding its map by them maps it.
            assert_eq!(fac.maps.lock().unwrap()[0], (made.device_addr, 3));
            let (consumer_va, len) = map(&fac, consumer, made.id, 3 * PAGE_SIZE, &mut Unpublished)
                .expect("consumer maps");
            assert_eq!(len, 3 * PAGE_SIZE);
            assert_eq!(*fac.map_memory.lock().unwrap(), [memory, memory]);
            assert_eq!(*custody.reserves.lock().unwrap(), [7]);

            // The creator releases its own mapping while alive — its claim
            // that the device is stopped — so the last release frees
            // normally.
            drop(unmap(&fac, creator, made.base_va, &mut Unpublished).expect("creator unmaps"));
            assert!(fac.frees.lock().unwrap().is_empty());
            drop(unmap(&fac, consumer, consumer_va, &mut Unpublished).expect("consumer unmaps"));
            assert_eq!(*fac.frees.lock().unwrap(), [(made.device_addr, 2, 3)]);
            assert_eq!(*fac.freed_for.lock().unwrap(), [Some(7)]);
            assert!(fac.surrendered.lock().unwrap().is_empty());
            assert_eq!(*custody.unreserves.lock().unwrap(), [7]);
        }
    }

    #[test]
    fn a_dma_region_whose_creator_died_holding_it_reaches_the_quarantine() {
        let fac = FakeFacility::new();
        let custody = leaked_custody();
        let creator = process();
        let consumer = process();
        let made = create_dma(
            &fac,
            creator,
            custodian(custody),
            3,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        let (consumer_va, _) =
            map(&fac, consumer, made.id, usize::MAX, &mut Unpublished).expect("consumer maps");

        // The creator dies still mapping it: the device may still master the
        // block, so the bytes of all of it are reported and nothing is freed
        // yet.
        assert_eq!(reclaim_process(&fac, creator), 4 * PAGE_SIZE as u64);
        assert!(fac.frees.lock().unwrap().is_empty());
        assert!(custody.held.lock().unwrap().is_empty());

        // The consumer's release is the last: the block goes to the node's
        // quarantine under the dead driver's generation, never the allocator.
        drop(unmap(&fac, consumer, consumer_va, &mut Unpublished).expect("consumer unmaps"));
        assert!(fac.frees.lock().unwrap().is_empty());
        assert_eq!(*custody.held.lock().unwrap(), [(7, 3, made.device_addr)]);
        assert!(
            custody.unreserves.lock().unwrap().is_empty(),
            "the surrender spent the region's reservation"
        );
    }

    #[test]
    fn a_dma_region_its_dead_creator_last_mapped_is_quarantined_at_once() {
        let fac = FakeFacility::new();
        let custody = leaked_custody();
        let creator = process();
        let made = create_dma(
            &fac,
            creator,
            custodian(custody),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        assert_eq!(reclaim_process(&fac, creator), PAGE_SIZE as u64);
        assert_eq!(*custody.held.lock().unwrap(), [(7, 3, made.device_addr)]);
        assert!(custody.unreserves.lock().unwrap().is_empty());
        assert!(fac.frees.lock().unwrap().is_empty());
        assert_eq!(
            map(&fac, creator, made.id, usize::MAX, &mut Unpublished),
            Err(Errno::NotFound)
        );
    }

    /// A carve its driver let go of is the driver's to ask after while both last,
    /// and nobody's once the driver has ended: a later process of its number
    /// carved nothing, and leaves nothing of it for the quarantine.
    #[test]
    fn a_carve_is_its_driver_s_and_no_later_process_s_of_its_number() {
        let fac = FakeFacility::new();
        let custody = leaked_custody();
        let (driver, consumer) = (process(), process());
        let made = create_dma(
            &fac,
            driver,
            custodian(custody),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carved");
        let (consumer_va, _) =
            map(&fac, consumer, made.id, usize::MAX, &mut Unpublished).expect("consumer maps");
        drop(unmap(&fac, driver, made.base_va, &mut Unpublished).expect("driver unmaps"));
        assert!(lives(driver, made.id));
        assert!(!lives(consumer, made.id));

        assert_eq!(reclaim_process(&fac, driver), 0, "it mapped nothing");
        assert!(exists(made.id) && !lives(driver, made.id));
        map(&fac, driver, made.id, usize::MAX, &mut Unpublished).expect("its successor maps it");
        assert_eq!(reclaim_process(&fac, driver), 0, "it carved nothing");
        drop(unmap(&fac, consumer, consumer_va, &mut Unpublished).expect("consumer unmaps"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
        assert!(custody.held.lock().unwrap().is_empty());
    }

    /// A carve outliving its driver, which its unit cannot confirm the device lost,
    /// is kept for good rather than filed for a driver that is gone.
    #[test]
    fn a_translated_carve_outliving_its_driver_is_never_freed_unconfirmed() {
        let fac = FakeFacility::new();
        let translation: &'static FakeTranslation = crate::forever(Box::new(FakeTranslation {
            unconfirmed: true,
            ..FakeTranslation::default()
        }));
        let (driver, consumer) = (process(), process());
        let made = create_dma(
            &fac,
            driver,
            translated(translation),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carved");
        let phys = fac.maps.lock().unwrap()[0].0;
        let (consumer_va, _) =
            map(&fac, consumer, made.id, usize::MAX, &mut Unpublished).expect("consumer maps");
        drop(unmap(&fac, driver, made.base_va, &mut Unpublished).expect("driver unmaps"));
        assert_eq!(reclaim_process(&fac, driver), 0);
        drop(unmap(&fac, consumer, consumer_va, &mut Unpublished).expect("consumer unmaps"));
        assert!(fac.frees.lock().unwrap().is_empty());
        assert_eq!(*translation.custody.held.lock().unwrap(), [(7, 3, phys)]);
        assert!(!exists(made.id));
    }

    #[test]
    fn kernel_hold_refuses_a_dma_region() {
        let fac = WindowFacility::new();
        let creator = process();
        let made = create_dma(
            fac,
            creator,
            custodian(leaked_custody()),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        assert_eq!(kernel_hold(fac, made.id).err(), Some(Errno::NotImplemented));
        // The refusal took no reference: the creator's unmap is the last.
        drop(unmap(fac, creator, made.base_va, &mut Unpublished).expect("creator unmaps"));
        assert_eq!(fac.inner.frees.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_grantee_ending_never_orphans_a_dma_region() {
        let fac = FakeFacility::new();
        let custody = leaked_custody();
        let creator = process();
        let consumer = process();
        let made = create_dma(
            &fac,
            creator,
            custodian(custody),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        map(&fac, consumer, made.id, usize::MAX, &mut Unpublished).expect("consumer maps");
        assert_eq!(reclaim_process(&fac, consumer), 0);
        drop(unmap(&fac, creator, made.base_va, &mut Unpublished).expect("creator unmaps"));
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
        assert!(custody.held.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_dma_create_leaves_nothing_reserved_or_allocated() {
        let refusing: &'static FakeCustody = crate::forever(Box::new(FakeCustody {
            refuse: true,
            ..FakeCustody::default()
        }));
        let fac = FakeFacility::new();
        assert_eq!(
            create_dma(
                &fac,
                process(),
                custodian(refusing),
                1,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::OutOfMemory)
        );
        assert!(fac.maps.lock().unwrap().is_empty());

        let custody = leaked_custody();
        let failing_alloc = FakeFacility {
            fail_dma_alloc: true,
            ..FakeFacility::new()
        };
        assert_eq!(
            create_dma(
                &failing_alloc,
                process(),
                custodian(custody),
                1,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::OutOfMemory)
        );
        let failing_map = FakeFacility {
            fail_map: true,
            ..FakeFacility::new()
        };
        assert_eq!(
            create_dma(
                &failing_map,
                process(),
                custodian(custody),
                1,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::OutOfMemory)
        );
        assert_eq!(failing_map.frees.lock().unwrap().len(), 1);
        // A block past the device's reach is refused, and reserves nothing.
        let fac = FakeFacility::new();
        assert_eq!(
            create_dma(
                &fac,
                process(),
                custodian(custody),
                1,
                (0x1000, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::OutOfRange)
        );
        assert_eq!(*custody.reserves.lock().unwrap(), [7, 7, 7]);
        assert_eq!(*custody.unreserves.lock().unwrap(), [7, 7, 7]);
    }

    const IOVA: u64 = 0x7F_FFF0_0000;

    /// One recorded map: each block's `(physical base, order)`, the limit, and
    /// the device's access.
    type MapCall = (Vec<(u64, u32)>, u64, DmaAccess);

    /// A translation recording each map's blocks and limit and each unmap,
    /// confirming unmaps unless told not to.
    #[derive(Default)]
    struct FakeTranslation {
        maps: Mutex<Vec<MapCall>>,
        unmaps: Mutex<Vec<u64>>,
        unconfirmed: bool,
        refuse: Option<tairix_kernel_mem::DmaError>,
        /// What it keeps as the custody of its device's carves.
        custody: FakeCustody,
    }

    impl tairix_kernel_mem::DmaCustody for FakeTranslation {
        fn reserve(&self, node: u32) -> Result<(), tairix_kernel_mem::DmaError> {
            self.custody.reserve(node)
        }
        fn unreserve(&self, node: u32) {
            self.custody.unreserve(node);
        }
        fn hold(&self, node: u32, generation: u64, block: tairix_kernel_mem::FrameBlock) {
            self.custody.hold(node, generation, block);
        }
    }

    impl tairix_kernel_mem::DeviceTranslation for FakeTranslation {
        fn map(
            &self,
            _node: u32,
            _generation: u64,
            _context: u32,
            blocks: &[FrameBlock],
            limit: u64,
            access: DmaAccess,
        ) -> Result<u64, tairix_kernel_mem::DmaError> {
            if let Some(err) = self.refuse {
                return Err(err);
            }
            let blocks = blocks
                .iter()
                .map(|block| (block.frame.start().as_u64(), block.order))
                .collect();
            self.maps.lock().unwrap().push((blocks, limit, access));
            Ok(IOVA)
        }

        fn unmap(
            &self,
            _node: u32,
            _generation: u64,
            _context: u32,
            iova: u64,
        ) -> Result<(), tairix_kernel_mem::DmaError> {
            self.unmaps.lock().unwrap().push(iova);
            if self.unconfirmed {
                Err(tairix_kernel_mem::DmaError::Unconfirmed)
            } else {
                Ok(())
            }
        }

        fn end(&self, _node: u32, _generation: u64) {}
    }

    fn translated(translation: &'static FakeTranslation) -> DmaCustodian {
        DmaCustodian::translated(
            7,
            3,
            0,
            translation,
            u64::MAX,
            tairix_abi::DmaCoherence::Snooped,
        )
    }

    #[test]
    fn a_translated_dma_region_hands_out_its_iova_and_frees_once_unmapped() {
        let fac = FakeFacility::new();
        let translation: &'static FakeTranslation = crate::forever(Box::default());
        let custody = &translation.custody;
        let creator = process();
        let consumer = process();
        let made = create_dma(
            &fac,
            creator,
            translated(translation),
            1,
            (0x1000, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("the limit bounds the IOVA, not the frame");
        assert_eq!(made.device_addr, IOVA);
        let phys = fac.maps.lock().unwrap()[0].0;
        assert_eq!(
            *translation.maps.lock().unwrap(),
            [(std::vec![(phys, 0)], 0x1000, DmaAccess::ReadWrite)]
        );
        let (consumer_va, _) =
            map(&fac, consumer, made.id, usize::MAX, &mut Unpublished).expect("consumer maps");

        // The creator dies still mapping it, but its device's reach goes with
        // the unmap, so the block frees rather than reaching custody.
        assert_eq!(reclaim_process(&fac, creator), PAGE_SIZE as u64);
        drop(unmap(&fac, consumer, consumer_va, &mut Unpublished).expect("consumer unmaps"));
        assert_eq!(*translation.unmaps.lock().unwrap(), [IOVA]);
        assert_eq!(*fac.frees.lock().unwrap(), [(phys, 0, 1)]);
        assert!(custody.held.lock().unwrap().is_empty());
        assert_eq!(*custody.unreserves.lock().unwrap(), [7]);
    }

    /// A device is mapped a region's pages, as the aligned blocks that tile
    /// them, and none of the block they lie in past them.
    #[test]
    fn a_device_is_mapped_a_region_s_pages_and_none_of_its_block_past_them() {
        let base = 0x4000_0000;
        let at = |page: u64, order| FrameBlock {
            frame: Frame::containing(PhysAddr::new(base + page * PAGE_SIZE as u64)),
            order,
        };
        let chunk = |pages| SharedChunk {
            phys_base: base,
            order: 10,
            pages,
            start: 0,
        };
        assert_eq!(
            dma_blocks(&[chunk(1000)]).expect("room").as_slice(),
            [
                at(0, 9),
                at(512, 8),
                at(768, 7),
                at(896, 6),
                at(960, 5),
                at(992, 3)
            ]
        );
        assert_eq!(
            dma_blocks(&[chunk(1024)]).expect("room").as_slice(),
            [at(0, 10)],
            "a chunk filling its block is that block"
        );
    }

    #[test]
    fn a_translated_dma_region_is_its_pages_wherever_they_lie_mapped_end_to_end() {
        let fac = FakeFacility::new();
        let translation: &'static FakeTranslation = crate::forever(Box::default());
        let custody = &translation.custody;
        let creator = process();
        let made = create_dma(
            &fac,
            creator,
            translated(translation),
            3,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        assert_eq!(made.pages, 3, "nothing rounded up to a buddy block");
        let (first, total) = fac.maps.lock().unwrap()[0];
        assert_eq!(total, 3);
        let mapped = translation.maps.lock().unwrap()[0].0.clone();
        assert_eq!(mapped, [(first, 1), (first + 0x10_0000, 0)]);
        drop(unmap(&fac, creator, made.base_va, &mut Unpublished).expect("creator unmaps"));
        assert_eq!(*translation.unmaps.lock().unwrap(), [IOVA]);
        assert_eq!(
            *fac.frees.lock().unwrap(),
            [(first, 1, 2), (first + 0x10_0000, 0, 1)]
        );
        assert_eq!(*custody.unreserves.lock().unwrap(), [7]);
    }

    /// A carve its driver ended still mapping, whose device its unit never
    /// confirmed stopped, is kept for good.
    #[test]
    fn a_translated_dma_region_its_unit_cannot_confirm_gone_is_never_freed() {
        let fac = FakeFacility::new();
        let translation: &'static FakeTranslation = crate::forever(Box::new(FakeTranslation {
            unconfirmed: true,
            ..FakeTranslation::default()
        }));
        let custody = &translation.custody;
        let creator = process();
        let made = create_dma(
            &fac,
            creator,
            translated(translation),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        let phys = fac.maps.lock().unwrap()[0].0;
        assert_eq!(reclaim_process(&fac, creator), PAGE_SIZE as u64);
        assert!(fac.frees.lock().unwrap().is_empty());
        assert_eq!(*custody.held.lock().unwrap(), [(7, 3, phys)]);
        assert!(!exists(made.id));
    }

    /// A translated region whose mapping could be neither recorded nor taken
    /// down keeps its frames and the device's reach to them alike: a page may
    /// still map them, so nothing it could reach is handed back.
    #[test]
    fn a_translated_region_an_unmap_could_not_take_down_keeps_its_frames_and_reach() {
        let fac = unrecordable(true);
        let translation: &'static FakeTranslation = crate::forever(Box::default());
        let made = create_dma(
            &fac,
            process(),
            translated(translation),
            1,
            (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
            &mut Unpublished,
        );
        assert_eq!(made.err(), Some(Errno::OutOfMemory));
        assert_eq!(translation.maps.lock().unwrap().len(), 1);
        assert!(translation.unmaps.lock().unwrap().is_empty());
        assert!(fac.inner.frees.lock().unwrap().is_empty());
        assert!(fac.inner.surrendered.lock().unwrap().is_empty());
        assert_eq!(*translation.custody.unreserves.lock().unwrap(), [7]);
    }

    #[test]
    fn a_refused_translation_frees_the_block_unless_it_is_unconfirmed() {
        let refusing: &'static FakeTranslation = crate::forever(Box::new(FakeTranslation {
            refuse: Some(tairix_kernel_mem::DmaError::Translation),
            ..FakeTranslation::default()
        }));
        let fac = FakeFacility::new();
        assert_eq!(
            create_dma(
                &fac,
                process(),
                translated(refusing),
                1,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::DeviceFault)
        );
        assert_eq!(fac.frees.lock().unwrap().len(), 1);
        assert_eq!(*refusing.custody.unreserves.lock().unwrap(), [7]);

        let unconfirmed: &'static FakeTranslation = crate::forever(Box::new(FakeTranslation {
            refuse: Some(tairix_kernel_mem::DmaError::Unconfirmed),
            ..FakeTranslation::default()
        }));
        let fac = FakeFacility::new();
        assert_eq!(
            create_dma(
                &fac,
                process(),
                translated(unconfirmed),
                1,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            ),
            Err(Errno::DeviceFault)
        );
        assert!(fac.frees.lock().unwrap().is_empty());
        assert_eq!(unconfirmed.custody.held.lock().unwrap().len(), 1);
        assert!(unconfirmed.custody.unreserves.lock().unwrap().is_empty());
    }

    /// A facility breaking a contiguous backing into blocks fails the create
    /// closed: the device would be told one run spans frames that do not.
    #[test]
    fn a_contiguous_backing_of_several_blocks_fails_closed() {
        let fac = FakeFacility {
            split_contiguous: true,
            ..FakeFacility::new()
        };
        let custody = leaked_custody();
        assert_eq!(
            create_dma(
                &fac,
                process(),
                custodian(custody),
                3,
                (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
                &mut Unpublished
            )
            .err(),
            Some(Errno::BadAddress)
        );
        assert_eq!(fac.frees.lock().unwrap().len(), 2, "both blocks went back");
        assert!(fac.maps.lock().unwrap().is_empty(), "nothing was mapped");
        assert_eq!(*custody.unreserves.lock().unwrap(), [7]);
    }

    /// A device no unit translates reaches every frame it is told of, so a
    /// region it may only read is refused before anything is reserved.
    #[test]
    fn a_read_only_region_of_an_untranslated_device_is_refused_before_anything_is_drawn() {
        let fac = FakeFacility::new();
        let custody = leaked_custody();
        let made = create_dma(
            &fac,
            process(),
            custodian(custody),
            1,
            (0, DmaAccess::Read, DmaCaching::Coherent),
            &mut Unpublished,
        );
        assert_eq!(made.err(), Some(Errno::NotSupported));
        assert!(custody.reserves.lock().unwrap().is_empty());
        assert_eq!(fac.next_phys.load(Ordering::Relaxed), 0x1_0000_0000);
        assert!(fac.maps.lock().unwrap().is_empty());
    }

    #[test]
    fn a_translated_read_only_region_is_mapped_for_reading_alone() {
        let fac = FakeFacility::new();
        let translation: &'static FakeTranslation = crate::forever(Box::default());
        let creator = process();
        let made = create_dma(
            &fac,
            creator,
            translated(translation),
            1,
            (0, DmaAccess::Read, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carves");
        assert_eq!(translation.maps.lock().unwrap()[0].2, DmaAccess::Read);
        drop(unmap(&fac, creator, made.base_va, &mut Unpublished).expect("creator unmaps"));
        assert_eq!(*translation.unmaps.lock().unwrap(), [IOVA]);
    }

    #[test]
    fn map_and_unmap_fail_closed_for_unknown_ids() {
        let fac = FakeFacility::new();
        let process = process();
        // A region id that was never created.
        assert_eq!(
            map(&fac, process, 0xDEAD_BEEF, usize::MAX, &mut Unpublished),
            Err(Errno::NotFound)
        );
        // A base VA the process never mapped.
        assert_eq!(
            unmap(&fac, process, 0x1234, &mut Unpublished).err(),
            Some(Errno::NotFound)
        );
        // Neither touched the facility's free path.
        assert!(fac.frees.lock().unwrap().is_empty());
    }

    pub(crate) mod device;
    mod held;
}
