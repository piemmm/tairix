//! The MMIO-map facility seam the `mmio_map` (`abi-v1` number 26) syscall
//! drives (`plans/PI.md` P10 chunk 5d-0 — the `DriverHost` MMIO/DMA surface
//! reachable over IPC).
//!
//! A user-space driver does not map raw physical memory. It maps a
//! **granted** device resource: when the device manager autoloads a driver
//! for a hardware-tree node the kernel mints the driver
//! one unforgeable handle per [`HwResource`] that node requested — and *no
//! more* (no ambient authority). The `mmio_map` syscall takes such a
//! handle (plus the `[offset, offset + len)` sub-region to map) and the
//! kernel resolves it **against the calling task** through the per-task
//! grant table that lives in
//! [`AddressSpaceRegistry`](crate::aspace::AddressSpaceRegistry) (minted at
//! driver admission, reclaimed when the task is withdrawn on exit — the same
//! per-process lifecycle as the task's streams and limits, so handle forgery
//! is rejected exactly as `irq_wait` re-checks its binding). This
//! module owns the two pieces of the handler that are *not* that table:
//!
//! * [`mappable_subwindow`] — the input-validation half: confirm a resolved
//!   grant names a memory window `mmio_map` can map and the requested
//!   sub-region lies wholly inside it, returning that sub-region's
//!   `(phys_base, len)`, or a fail-closed [`Errno`].
//! * [`MmioMapFacility`] — the *mechanism* half: map a validated physical
//!   window into the caller's live address space. Naming a port's concrete
//!   page table and direct physical map is irreducibly architecture-specific, so — like [`crate::memmap::MemMap`] — the
//!   concrete producer is installed at boot through a `with_*` builder and
//!   the handler reaches it through this trait. Until one is installed the
//!   handler holds [`NULL_MMIO_MAP_FACILITY`], which fails closed with
//!   [`Errno::NotImplemented`].
//!
//! Keeping the grant *policy* in the per-task registry (where the
//! capability/grant decision belongs) and the page-table
//! *mechanism* behind this trait keeps page-table knowledge out of
//! `kernel/core`.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::driver::{DmaReach, RegionCaching};
use tairix_abi::hwtree::{FramebufferMemory, HwResource, HwResourceKind};
use tairix_abi::{DmaCoherence, Errno, MsiAllocation, PortValue, PortWidth};
use tairix_collections::HashMap;
use tairix_hash::BuildFastHash;
use tairix_kernel_mem::{
    DmaCustodian, DmaCustody, DmaError, Frame, FrameBlock, PhysAddr, Retire, SharedMemory,
    PAGE_SIZE,
};

/// The memory type a mapped device window is given.
///
/// Decided before the mapping is installed: a register block is
/// [`Self::Device`], a scan-out surface [`Self::WriteBack`] or
/// [`Self::WriteCombine`] according to its discovered backing, and a part of
/// a device's memory region whatever caching the device states for it. The
/// distinction is both correctness and performance policy.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MmioMemoryKind {
    /// Device / strongly-ordered registers, caching disabled. The memory a
    /// [`HwResourceKind::Mmio`] / [`HwResourceKind::BusWindow`] grant names:
    /// every access is a distinct, ordered hardware transaction.
    Device,
    /// Memory the device keeps coherent with the CPU, mapped write-back: a
    /// framebuffer in ordinary RAM, or a cached part of a memory region.
    WriteBack,
    /// A write-mostly display aperture, or a write-combining part of a memory
    /// region, mapped write-combining.
    WriteCombine,
}

impl MmioMemoryKind {
    /// The mapping kind of a window of a validated hardware-tree resource
    /// mapped with `caching`: what the grant names, or for a memory region
    /// the caching the driver states, which no other grant takes.
    ///
    /// Uncached memory is mapped as device memory, as the region's device
    /// owns its ordering.
    ///
    /// # Errors
    ///
    /// Returns [`Errno::NotSupported`] for a memory region mapped with no
    /// caching or another grant mapped with one, [`Errno::OutOfRange`] for a
    /// non-window resource or an unknown framebuffer policy, and
    /// [`Errno::BadMagic`] for corrupt reserved flag bits.
    pub fn of_mapping(
        resource: &HwResource,
        caching: Option<RegionCaching>,
    ) -> Result<Self, Errno> {
        match (resource.kind(), caching) {
            (Some(HwResourceKind::MemoryRegion), Some(caching)) => Ok(match caching {
                RegionCaching::WriteBack => Self::WriteBack,
                RegionCaching::WriteCombine => Self::WriteCombine,
                RegionCaching::Uncached => Self::Device,
            }),
            (Some(HwResourceKind::MemoryRegion), None) | (_, Some(_)) => Err(Errno::NotSupported),
            (Some(HwResourceKind::Framebuffer), None) => match resource.framebuffer_memory()? {
                FramebufferMemory::WriteBack => Ok(Self::WriteBack),
                FramebufferMemory::WriteCombine => Ok(Self::WriteCombine),
            },
            (Some(HwResourceKind::Mmio | HwResourceKind::BusWindow), None) => Ok(Self::Device),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// The kernel-side producer that maps a validated device window into the
/// caller's own live address space, and takes one back.
///
/// Implemented by the architecture-port-installed producer. The handler
/// has already resolved + validated the grant (caller ownership, resource
/// kind, length); this trait performs only the page-table mechanism —
/// installing a mapping of `[phys_base, phys_base + len)` (with the memory
/// type its [`MmioMemoryKind`] selects) into the **caller's own**
/// hardware-isolated address space and reporting its base user virtual
/// address.
///
/// Implementations must be [`Sync`], shared by the per-CPU handlers exactly
/// like [`crate::memmap::MemMap`].
pub trait MmioMapFacility: Sync {
    /// Map `len` bytes of device physical memory beginning at `phys_base`
    /// into the caller's own address space with the memory type `kind`
    /// selects; return the base user virtual address of the new mapping.
    ///
    /// The handler guarantees `len` is non-zero and that
    /// `phys_base + len` does not overflow before calling this. The
    /// implementation never makes the mapping executable (W^X for a register window is meaningless and unsafe) and
    /// maps into the *running caller's* space (the active address space on
    /// the CPU servicing the syscall), exactly like
    /// [`crate::memmap::MemMap::map`].
    ///
    /// # Errors
    ///
    /// Returns a stable [`Errno`] — [`Errno::OutOfMemory`] when no
    /// page-table frame or virtual window is available (deterministic OOM,
    /// never a panic), or another stable code the
    /// platform reports. The default producer ([`NullMmioMapFacility`])
    /// returns [`Errno::NotImplemented`] to mark an inert interface.
    fn map_window(&self, phys_base: u64, len: usize, kind: MmioMemoryKind) -> Result<u64, Errno>;

    /// Unmap the window based at `base` from the caller's own address space,
    /// returning how many pages it held; no CPU, nor `retire`'s view, reaches it
    /// once this returns. The pages leave that view while the space is this
    /// call's still, so none a sibling maps there next goes with them. They are
    /// the device's, so nothing is freed.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a `base` that is not where a live window of the
    /// caller begins, which unmaps nothing; another stable code the platform
    /// reports; [`Errno::NotImplemented`] from the default producer.
    fn unmap_window(&self, base: u64, retire: &mut dyn Retire) -> Result<u64, Errno>;

    /// Keep the caller's device windows unmapped while its device resets,
    /// until [`Self::end_reset`].
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while the caller maps any device window or another of
    /// its threads resets the device; [`Errno::NotImplemented`] from the
    /// default producer.
    fn begin_reset(&self) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    /// End the caller's reset: its device windows may be mapped again where
    /// the device `answered`, and stay unmapped while it is held where not.
    fn end_reset(&self, answered: bool) {
        let _ = answered;
    }
}

/// A DMA buffer the [`DmaAllocFacility`] carved for a driver.
///
/// `cpu_va` is the base user virtual address the driver's CPU accesses go
/// through; `device_addr` is the **device-visible** base the driver
/// programs into the hardware: an IOVA in its node's domain behind a
/// translation unit, else the CPU-physical base, which a translating inbound
/// viewport then maps onto the far-side bus address.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct DmaCarve {
    /// Base user virtual address of the mapped, guard-bracketed buffer.
    pub cpu_va: u64,
    /// Device-visible base address the driver hands to the hardware.
    pub device_addr: u64,
    /// Backing length in bytes: the request rounded up to a power-of-two
    /// page count, or for a translated device to whole pages.
    pub len: u64,
}

/// The kernel-side producer that carves a coherent DMA buffer into the
/// caller's own live address space (`plans/PI.md` P10 chunk 5d-0).
///
/// Implemented by the architecture-port-installed producer, mirroring
/// [`MmioMapFacility`]: the handler has already resolved + owner-checked the
/// grant and validated its kind/constraint; this
/// trait performs only the carve mechanism — zeroed, coherent memory mapped
/// `RW`, non-executable, guard-bracketed into the **caller's own** address
/// space, bounded by `addr_limit`: one physically contiguous block for a
/// device that reaches it at its physical address, its pages wherever frames
/// are free for one a translation unit confines.
///
/// Implementations must be [`Sync`], shared by the per-CPU handlers exactly
/// like [`MmioMapFacility`].
pub trait DmaAllocFacility: Sync {
    /// Carve `len` bytes of zeroed, coherent DMA memory into the caller's own
    /// address space, bounded so the device reaches it wholly below
    /// `addr_limit` when it is non-zero (the granted device addressing
    /// constraint; `0` declares no constraint). Return the buffer's CPU
    /// virtual base and the base its device reaches it at.
    ///
    /// `custodian` is where the caller's space surrenders the buffer if the
    /// caller dies holding it; the carve reserves room in its custody first.
    /// A custodian naming a translation maps the carve into its node's
    /// domain.
    ///
    /// The handler guarantees `len` is non-zero before calling this.
    ///
    /// # Errors
    ///
    /// Returns a stable [`Errno`] — [`Errno::OutOfMemory`] when no free block
    /// lies below the addressing limit, the DMA window has no free slot, or
    /// the custody cannot make room for the block (deterministic OOM);
    /// [`Errno::OutOfRange`] when no RAM lies below the limit or an
    /// untranslated request exceeds the largest contiguous block;
    /// [`Errno::DeviceOffline`] once the
    /// custodian's node has left the tree; [`Errno::BadAddress`] for a
    /// page-table or direct-map failure; and [`Errno::NotImplemented`] with no
    /// live space or no custody wired. The default producer
    /// ([`NullDmaAllocFacility`]) returns [`Errno::NotImplemented`].
    fn alloc(
        &self,
        len: usize,
        addr_limit: u64,
        custodian: DmaCustodian,
    ) -> Result<DmaCarve, Errno>;

    /// Release the DMA buffer whose CPU virtual base is `cpu_va` from the
    /// caller's own address space, zeroing every backing byte (zero-on-free)
    /// before its frames return to the allocator — the symmetric free for
    /// [`Self::alloc`].
    ///
    /// The handler has already resolved + owner-checked the grant; this only
    /// performs the release mechanism on the caller's own live space. Only
    /// `cpu_va` is taken from the caller; the buffer's extent is the
    /// allocator's authoritative record, so a `cpu_va` that is not the base of
    /// a live carve fails closed without releasing anything.
    ///
    /// Reports the byte length released. The buffer's pages leave `retire`'s
    /// view before its frames are scrubbed and freed.
    ///
    /// # Errors
    ///
    /// Returns a stable [`Errno`] — [`Errno::OutOfRange`] when `cpu_va` is not
    /// the base of a live DMA carve of the caller's space (covering a forged,
    /// stale, or double free). The default producer
    /// ([`NullDmaAllocFacility`]) returns [`Errno::NotImplemented`].
    fn free(&self, cpu_va: u64, retire: &mut dyn Retire) -> Result<usize, Errno>;
}

/// The DMA-alloc facility installed before any real one exists.
///
/// Every carve fails closed with [`Errno::NotImplemented`] — the fail-closed
/// default require. Mirrors [`NullMmioMapFacility`].
#[derive(Debug, Default, Copy, Clone)]
pub struct NullDmaAllocFacility;

impl DmaAllocFacility for NullDmaAllocFacility {
    fn alloc(
        &self,
        _len: usize,
        _addr_limit: u64,
        _custodian: DmaCustodian,
    ) -> Result<DmaCarve, Errno> {
        Err(Errno::NotImplemented)
    }

    fn free(&self, _cpu_va: u64, _retire: &mut dyn Retire) -> Result<usize, Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullDmaAllocFacility`] the syscall handler defaults to.
pub static NULL_DMA_ALLOC_FACILITY: NullDmaAllocFacility = NullDmaAllocFacility;

/// The kernel's custody of DMA memory whose device may outlive the driver
/// that carved it (`plans/OPEN-DEFECTS.md` D167): the [`DmaCustody`] a
/// torn-down owner surrenders to, plus the decisions that return what it
/// holds to the allocator and the removals that end a node's carving.
pub trait DmaQuarantineFacility: DmaCustody {
    /// A driver of `node`, admitted as `generation`, has reset its device:
    /// free every block an earlier instance carved, now and on arrival.
    /// Returns the bytes freed now.
    ///
    /// Sound because a node has at most one live driver, so no earlier
    /// instance can still be programming the device.
    ///
    /// # Errors
    ///
    /// [`Errno::NotImplemented`] from the inert default.
    fn release(&self, node: u32, generation: u64) -> Result<u64, Errno>;

    /// `node`'s device is gone (a surprise removal): free every block carved
    /// for it, now and on arrival, and take no carve for it again. Sound
    /// because a node id is never reissued, so no later device can be named
    /// by it. Returns the bytes freed now.
    ///
    /// # Errors
    ///
    /// [`Errno::NotImplemented`] from the inert default.
    fn retire(&self, node: u32) -> Result<u64, Errno>;

    /// `node` left the tree in an orderly removal while its device may still
    /// run: take no carve for it again, and keep what it holds until a reset
    /// by a driver of the node frees it.
    fn detach(&self, node: u32);
}

/// The quarantine installed before any real one exists.
///
/// It refuses every reservation, so no owner can carve DMA memory without
/// real custody behind it, and it frees nothing it is given — a block that
/// reaches it is leaked, the fail-safe for memory a device may still master.
#[derive(Debug, Default, Copy, Clone)]
pub struct NullDmaQuarantine;

impl DmaCustody for NullDmaQuarantine {
    fn reserve(&self, _node: u32) -> Result<(), DmaError> {
        Err(DmaError::NoCustody)
    }

    fn unreserve(&self, _node: u32) {}

    fn hold(&self, _node: u32, _generation: u64, _block: FrameBlock) {}
}

impl DmaQuarantineFacility for NullDmaQuarantine {
    fn release(&self, _node: u32, _generation: u64) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn retire(&self, _node: u32) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn detach(&self, _node: u32) {}
}

/// The shared [`NullDmaQuarantine`] the syscall handler defaults to.
pub static NULL_DMA_QUARANTINE: NullDmaQuarantine = NullDmaQuarantine;

/// The MMIO-map facility installed before any real one exists.
///
/// Every map fails closed with [`Errno::NotImplemented`] — the fail-closed
/// default require, so a `mmio_map` issued before
/// the boot path installs the `kernel/mem` producer announces an inert
/// interface rather than pretending a window was mapped. Mirrors
/// [`crate::memmap::NullMemMap`].
#[derive(Debug, Default, Copy, Clone)]
pub struct NullMmioMapFacility;

impl MmioMapFacility for NullMmioMapFacility {
    fn map_window(
        &self,
        _phys_base: u64,
        _len: usize,
        _kind: MmioMemoryKind,
    ) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn unmap_window(&self, _base: u64, _retire: &mut dyn Retire) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullMmioMapFacility`] the syscall handler defaults to.
///
/// `KernelSyscallHandlers::new` points its `mmio_map_facility` borrow here
/// so the field is always valid without an `Option` branch on the hot
/// path; the boot path replaces it with the real producer through
/// `KernelSyscallHandlers::with_mmio_map_facility`.
pub static NULL_MMIO_MAP_FACILITY: NullMmioMapFacility = NullMmioMapFacility;

/// The kernel-side producer that issues one legacy I/O port transfer.
///
/// The `in`/`out` instructions exist only on the x86 family and are
/// irreducibly architecture-specific, so — like [`MmioMapFacility`] — the
/// concrete producer is installed at boot through a `with_*` builder and the
/// handler reaches it through this trait. A port with no I/O space never
/// installs one, so the trap fails closed there rather than each port
/// carrying a stub.
///
/// The handler has already resolved the caller's grant, confirmed it names a
/// port range, and bounded `port .. port + width` inside it: this trait is
/// the *mechanism* only and performs no authorisation of its own. A port that
/// installs no producer has no inert stand-in — the handler refuses before it
/// would reach one — so there is no null implementation to reach by accident.
pub trait PortIoFacility: Sync {
    /// Read one transfer of `width` from I/O port `port`.
    fn read(&self, port: u16, width: PortWidth) -> PortValue;

    /// Write `value` — already exactly as wide as the instruction to issue —
    /// to I/O port `port`.
    fn write(&self, port: u16, value: PortValue);

    /// Whether a `width` transfer at `port` reaches a port the kernel keeps
    /// for itself, which no grant opens: the PCI configuration space it owns
    /// is reached through such ports, and a process able to write them could
    /// make any function a bus master.
    fn kernel_owned(&self, port: u16, width: PortWidth) -> bool;
}

/// Number of addresses in the architectural I/O port space.
///
/// A fixed bound the hardware sets, not a capacity: `in`/`out` take a 16-bit
/// port, so a transfer reaching past this addresses nothing.
const PORT_SPACE_LEN: u64 = 0x1_0000;

/// Validate a port transfer against a granted resource, returning the port
/// to address.
///
/// The grant must name a port range of this driver's, and the whole
/// `port .. port + width` transfer must lie inside it: a wider access than
/// the grant covers reaches a neighbouring device's registers, so the width
/// is validated, not trusted. Every other kind, an out-of-range port, and an
/// access escaping the grant are refused before a single instruction is
/// issued (fail closed — unbounded port I/O is privilege escalation).
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a grant of the wrong kind, a port outside the
/// architectural 16-bit space, or a transfer escaping the granted range.
pub fn addressable_port(resource: &HwResource, port: u64, width: PortWidth) -> Result<u16, Errno> {
    if resource.kind() != Some(HwResourceKind::Port) {
        return Err(Errno::OutOfRange);
    }
    // A port at the very top of the space, or a malformed grant whose base
    // plus length wraps, names no real range.
    let end = port.checked_add(width.bytes()).ok_or(Errno::OutOfRange)?;
    let grant_end = resource
        .base()
        .checked_add(resource.length())
        .ok_or(Errno::OutOfRange)?;
    // A zero-length grant has `grant_end == base`, so every transfer's end
    // exceeds it and nothing is addressable through it.
    if port < resource.base() || end > grant_end {
        return Err(Errno::OutOfRange);
    }
    // The whole transfer, not just its first byte, must lie inside the
    // architectural 16-bit space: a word at `0xFFFF` would run off the end of
    // it, and a grant declaring such a range is malformed rather than an
    // invitation to wrap. Checking `end` rather than `port` is what makes
    // this total — a base-only check admits the overhang.
    if end > PORT_SPACE_LEN {
        return Err(Errno::OutOfRange);
    }
    u16::try_from(port).map_err(|_| Errno::OutOfRange)
}

/// The kernel-side producer that allocates a message-signalled interrupt
/// (MSI) vector and reports the architecture-built doorbell for it (the
/// `msi_alloc` syscall seam).
///
/// Allocating an MSI vector and bringing the platform's MSI controller up
/// is irreducibly architecture-specific (a root complex's internal MSI
/// controller, an x86 IO-APIC/LAPIC MSI domain, …), so — like
/// [`MmioMapFacility`] / [`DmaAllocFacility`] — the concrete producer is
/// installed at boot through a `with_*` builder and the handler reaches it
/// through this trait. The handler owns the *policy* (capability gate,
/// minting the caller's device-resource grant, copying the result out); this
/// trait performs only the *mechanism* — minting a free vector, lazily
/// bringing the controller up, and building the doorbell.
///
/// Implementations must be [`Sync`], shared by the per-CPU handlers exactly
/// like [`MmioMapFacility`].
pub trait MsiAllocFacility: Sync {
    /// Allocate one MSI vector and return the [`MsiAllocation`] naming the
    /// virtual interrupt line it is delivered on and the doorbell
    /// `(address, data)` a PCI function's MSI capability is programmed with
    /// to route its message to that line.
    ///
    /// Idempotently brings the platform's MSI controller up on the first
    /// allocation (routing + enabling its shared interrupt line).
    ///
    /// # Errors
    ///
    /// Returns a stable [`Errno`] — [`Errno::OutOfRange`] when the vector
    /// space is exhausted, or another stable code the platform reports. The
    /// default producer ([`NullMsiAllocFacility`]) returns
    /// [`Errno::NotImplemented`] to mark an inert interface (a platform with
    /// no MSI controller).
    fn allocate(&self) -> Result<MsiAllocation, Errno>;
}

/// The MSI-alloc facility installed before any real one exists.
///
/// Every allocation fails closed with [`Errno::NotImplemented`] — the
/// fail-closed default, so an `msi_alloc` issued on a platform with no MSI
/// controller announces an inert interface rather than fabricating a vector.
/// Mirrors [`NullMmioMapFacility`].
#[derive(Debug, Default, Copy, Clone)]
pub struct NullMsiAllocFacility;

impl MsiAllocFacility for NullMsiAllocFacility {
    fn allocate(&self) -> Result<MsiAllocation, Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullMsiAllocFacility`] the syscall handler defaults to.
pub static NULL_MSI_ALLOC_FACILITY: NullMsiAllocFacility = NullMsiAllocFacility;

/// The producer of the MSI vectors the kernel takes itself and hands to no
/// process, such as a translation unit's fault interrupt. Unlike a driver's,
/// a vector the kernel is done with is returned.
pub trait KernelMsiFacility: Sync {
    /// Allocate one vector, as [`MsiAllocFacility::allocate`] does.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when the vector space is exhausted, or another
    /// stable code the platform reports.
    fn allocate(&self) -> Result<MsiAllocation, Errno>;

    /// Return `allocation`'s vector for reuse. Only for one nothing can still
    /// raise: no device was told it, or every one told was stopped.
    fn release(&self, allocation: &MsiAllocation);
}

/// The MSI vectors allocated for each node's device. A node keeps its vectors
/// across its drivers, so a restarted driver claims them back rather than
/// draining the controller. Node ids are never reused, so a removed node's
/// vectors are claimed by no one again: its device may still raise them.
pub struct NodeVectors {
    by_node: HashMap<u32, Vec<MsiAllocation>, BuildFastHash>,
}

impl NodeVectors {
    /// No node holding a vector.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            by_node: HashMap::with_hasher(BuildFastHash::new()),
        }
    }

    /// The first of `node`'s vectors its driver does not `hold`, else a new
    /// one from `facility`, kept as `node`'s.
    ///
    /// # Errors
    ///
    /// The facility's refusal, or [`Errno::OutOfMemory`] when a new vector
    /// could not be kept, in which case none is allocated.
    pub fn claim(
        &mut self,
        node: u32,
        holds: impl Fn(&MsiAllocation) -> bool,
        facility: &dyn MsiAllocFacility,
    ) -> Result<MsiAllocation, Errno> {
        if let Some(kept) = self
            .by_node
            .get(&node)
            .and_then(|vectors| vectors.iter().find(|vector| !holds(vector)))
        {
            return Ok(*kept);
        }
        if self.by_node.get(&node).is_none() {
            self.by_node
                .try_insert(node, Vec::new())
                .map_err(|_| Errno::OutOfMemory)?;
        }
        let vectors = self.by_node.get_mut(&node).ok_or(Errno::OutOfMemory)?;
        vectors.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let vector = facility.allocate()?;
        vectors.push(vector);
        Ok(vector)
    }
}

impl Default for NodeVectors {
    fn default() -> Self {
        Self::new()
    }
}

/// Where a DMA region's frames may lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaBacking {
    /// One physically contiguous block wholly below `limit` (`0`: anywhere),
    /// for a device that reaches frames by their physical address.
    Contiguous {
        /// The device's physical reach.
        limit: u64,
    },
    /// Blocks largest first, wherever frames are free below
    /// `output_limit`, for a device a translation unit lets reach scattered
    /// frames.
    Scattered {
        /// The exclusive physical address the device's unit can name up to.
        output_limit: u64,
    },
}

/// One physically-contiguous block of a shared region's backing.
///
/// A region is a *list* of chunks, as many as its size and the frame
/// allocator's fragmentation make it, that [`SharedMemFacility::map_region`]
/// maps into one contiguous virtual window, so the region size is bounded by
/// available RAM rather than a buddy order. The registry stores the list to
/// free it at the last reference.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct SharedChunk {
    /// Physical base of this contiguous block.
    pub phys_base: u64,
    /// Buddy order of the block (handed back to free it).
    pub order: u32,
    /// Pages of the block the region holds, from its base: all of them but in
    /// a contiguous carve, whose request need not fill its block. The rest is
    /// mapped nowhere.
    pub pages: u64,
    /// Pages of the region before this block's.
    pub start: u64,
}

impl SharedChunk {
    /// Which of its region's bytes the block holds.
    #[must_use]
    pub const fn span(&self) -> Range<u64> {
        let from = self.start.saturating_mul(PAGE_SIZE as u64);
        from..from.saturating_add(self.pages.saturating_mul(PAGE_SIZE as u64))
    }

    /// How many bytes of its region the block holds, or `None` for more than an
    /// offset names.
    #[must_use]
    pub fn bytes(&self) -> Option<usize> {
        usize::try_from(self.pages).ok()?.checked_mul(PAGE_SIZE)
    }

    /// The whole block's size in pages, all of which are zeroed before the
    /// block is freed.
    #[must_use]
    pub const fn block_pages(&self) -> u64 {
        1 << self.order
    }

    /// The whole block, as the frame allocator handed it out.
    #[must_use]
    pub fn block(&self) -> FrameBlock {
        FrameBlock {
            frame: Frame::containing(PhysAddr::new(self.phys_base)),
            order: self.order,
        }
    }
}

#[cfg(test)]
impl SharedChunk {
    /// `pages` as whole blocks, one per set bit, largest first, each at the
    /// base `base` names for its order: how the frame allocator draws a
    /// region under its single-block ceiling that fragmentation splits no
    /// further.
    pub(crate) fn whole_blocks(pages: u64, mut base: impl FnMut(u32) -> u64) -> Vec<Self> {
        let mut start = 0;
        (0..u64::BITS)
            .rev()
            .filter(|order| pages & (1 << order) != 0)
            .map(|order| {
                let chunk = Self {
                    phys_base: base(order),
                    order,
                    pages: 1 << order,
                    start,
                };
                start += chunk.pages;
                chunk
            })
            .collect()
    }
}

/// The kernel-side producer that backs the cross-process shared-memory
/// syscalls (`shm_create` / `shm_map` / `shm_unmap`, `plans/USB.md`).
///
/// A shared-memory region is a block of kernel-owned RAM the kernel
/// allocates once, zeroes, and maps (cacheable, `RW`, non-executable,
/// guard-bracketed) into one or more processes' own live address spaces so
/// they can exchange bulk data without a kernel copy. The backing is a set of
/// one or more physically-contiguous [`SharedChunk`]s mapped into one
/// contiguous virtual window, so a region may exceed the single buddy-block
/// ceiling. The *policy* — the per-region registry, reference counting, the
/// per-region capability grant, and the capability gate — lives in
/// `kernel/core`; this trait performs only the *mechanism* that needs the
/// frame allocator and the running task's live space:
///
/// * [`alloc_region`](Self::alloc_region) — allocate a **zeroed** chunk-set
///   backing of `pages` frames (no cross-process leak);
/// * [`alloc_dma_region`](Self::alloc_dma_region) — allocate a zeroed
///   backing a DMA master may reach;
/// * [`map_region`](Self::map_region) — map an existing region into the
///   **calling** task's own live space as one contiguous window;
/// * [`unmap_region`](Self::unmap_region) — release the caller's mapping;
/// * [`free_region`](Self::free_region) — zero (zero-on-free) and return a
///   region's chunks to the allocator at its last reference;
/// * [`surrender_region`](Self::surrender_region) — hand a DMA region whose
///   device may still master it to its node's quarantine instead;
/// * [`clean_region`](Self::clean_region) — settle a cacheable region's bytes
///   between the CPUs' caches and a device that snoops none.
///
/// Clearing is done through the kernel direct map
/// of *whatever task is currently running* (the map is identical in every
/// process and covers all RAM), so the last-reference free works even when
/// the task whose teardown drops it is not the region's owner (a hot-removed
/// driver torn down by the device manager). Implementations must be [`Sync`]
/// like [`MmioMapFacility`].
pub trait SharedMemFacility: Sync {
    /// Refuse, before any frame is drawn, a region of `pages` the caller's
    /// shared window has no free run for. [`Self::map_region`] decides; this
    /// only spares the draw and scrub of a backing it would then refuse, so
    /// the default, which refuses nothing, is sound.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`], as [`Self::map_region`] would answer, or
    /// [`Errno::NotImplemented`] where the caller has no window.
    fn window_room(&self, pages: u64) -> Result<(), Errno> {
        let _ = pages;
        Ok(())
    }

    /// Allocate a **zeroed** backing of `pages` frames the kernel owns as a
    /// set of one or more physically-contiguous chunks, each a whole block of
    /// order `≤ MAX_ORDER`, returning the [`SharedChunk`] list the caller must
    /// hand back to [`Self::free_region`].
    ///
    /// The chunks are as many as the size and the allocator's fragmentation
    /// make them — always several for a size that is not a power of two —
    /// and [`Self::map_region`] maps them into one contiguous virtual window.
    /// The region size is therefore bounded by what the machine can spare,
    /// not a fixed buddy order: a region is admitted against the kernel's
    /// reserve and every page already promised before a frame is drawn.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the machine cannot spare the backing
    /// (deterministic OOM), [`Errno::LengthOutOfRange`] when `pages` is zero,
    /// [`Errno::BadAddress`] when the kernel cannot reach a frame to zero it,
    /// or [`Errno::NotImplemented`] for the inert default.
    fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno>;

    /// Allocate a **zeroed** backing of `pages` frames laid out as `backing`
    /// says, for a device of `coherence`: cleaned to memory for one that snoops
    /// no cache, so it and an uncached mapping read the zeros. A contiguous
    /// backing is one block, of the least buddy order that holds the request,
    /// whose chunk holds the request's pages alone. Admitted as
    /// [`Self::alloc_region`] is.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] for a device that snoops no cache on a machine
    /// that cannot clean its own, [`Errno::LengthOutOfRange`] for zero pages or
    /// a contiguous block past the largest buddy order, [`Errno::OutOfRange`]
    /// when no RAM lies below the limit, [`Errno::OutOfMemory`] when the machine
    /// cannot spare the frames, [`Errno::BadAddress`] when the kernel cannot
    /// reach one to zero it, or [`Errno::NotImplemented`] for the inert default.
    fn alloc_dma_region(
        &self,
        pages: u64,
        backing: DmaBacking,
        coherence: DmaCoherence,
    ) -> Result<Vec<SharedChunk>, Errno> {
        let _ = (pages, backing, coherence);
        Err(Errno::NotImplemented)
    }

    /// Map the existing region backed by `chunks` into the calling task's own
    /// live space as one contiguous window with the region's `memory`
    /// attribute, returning its base user virtual address: each chunk's
    /// pages, back to back, so the caller sees one flat buffer.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] (no virtual slot), [`Errno::NotImplemented`]
    /// (no live space / inert default), or another stable code the platform
    /// reports.
    fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno>;

    /// Release the calling task's shared mapping based at `base` (`len`
    /// bytes), tearing down only its page-table entries. Its pages leave
    /// `retire`'s view as [`MmioMapFacility::unmap_window`]'s do.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] if `base` does not name a live shared mapping of
    /// the caller, or [`Errno::NotImplemented`] for the inert default.
    fn unmap_region(&self, base: u64, len: usize, retire: &mut dyn Retire) -> Result<(), Errno>;

    /// Zero (zero-on-free) and return every block in `chunks` to the
    /// allocator: a region carved for `device`, if for any, which has lost it.
    /// A translated device's unit confirmed that it had. An untranslated one
    /// has only its driver's word, and may yet reach what it was told to leave,
    /// so its blocks are left for it to fetch zeros from
    /// ([`scrub`](tairix_kernel_mem::scrub)) and go back as holding anything. A
    /// block that cannot be reached for scrubbing stays
    /// allocated for good, since what it held may reach no one else (the
    /// inert default is a no-op).
    fn free_region(&self, chunks: &[SharedChunk], device: Option<&DmaCustodian>);

    /// Zero every block of a DMA region and pass it, frames still allocated,
    /// to `custodian`'s quarantine, which frees it once the device is proven
    /// quiet. The default frees nothing: the frames stay allocated for good,
    /// which costs memory and never lets a device reach reused RAM.
    fn surrender_region(&self, chunks: &[SharedChunk], custodian: &DmaCustodian) {
        let _ = (chunks, custodian);
    }

    /// Write the `len` bytes of a region's backing from `phys` back to memory
    /// and drop them from every CPU's caches: a device that snoops none then
    /// reads what the CPUs wrote, and they read what it did.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] on a machine that cannot, which gives such a
    /// device no memory the CPUs cache; [`Errno::BadAddress`] where the kernel
    /// cannot reach the bytes, or [`Errno::NotImplemented`] for the inert
    /// default.
    fn clean_region(&self, phys: u64, len: usize) -> Result<(), Errno> {
        let _ = (phys, len);
        Err(Errno::NotImplemented)
    }

    /// `chunk`'s pages as the kernel reaches them (its direct map), for a
    /// **kernel** consumer of a shared region — a block client or a served
    /// filesystem's proxy, which move data through the region with no user
    /// mapping of their own. `None` where the kernel cannot reach them (the
    /// inert default); the caller fails closed.
    fn kernel_window(&self, chunk: &SharedChunk) -> Option<core::ptr::NonNull<u8>> {
        let _ = chunk;
        None
    }
}

/// The shared-memory facility installed before any real one exists.
///
/// Every operation fails closed with [`Errno::NotImplemented`] (and
/// [`free_region`](SharedMemFacility::free_region) is an inert no-op), so a
/// `shm_*` syscall on a build with no live-space producer announces an inert
/// interface rather than pretending a region exists. Mirrors
/// [`NullMmioMapFacility`].
#[derive(Debug, Default, Copy, Clone)]
pub struct NullSharedMemFacility;

impl SharedMemFacility for NullSharedMemFacility {
    fn alloc_region(&self, _pages: u64) -> Result<Vec<SharedChunk>, Errno> {
        Err(Errno::NotImplemented)
    }
    fn map_region(&self, _chunks: &[SharedChunk], _memory: SharedMemory) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }
    fn unmap_region(&self, _base: u64, _len: usize, _retire: &mut dyn Retire) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }
    fn free_region(&self, _chunks: &[SharedChunk], _device: Option<&DmaCustodian>) {}
}

/// The boot-installed production shared-memory facility, recorded once so
/// kernel-internal consumers that are not threaded through the boot
/// handover — the runtime volume attach path's [`crate::sharedreg`] kernel
/// hold — reach the same allocator/direct-map mechanism the `shm_*`
/// syscalls use. First-wins: the boot path's instances are
/// interchangeable (they borrow the same shared allocator and direct map).
static INSTALLED_SHARED_MEM: tairix_sync::OnceCell<&'static (dyn SharedMemFacility + 'static)> =
    tairix_sync::OnceCell::new();

/// Record the boot-built production shared-memory facility. Idempotent
/// (first-wins); never called with the inert null.
pub fn install_shared_mem_facility(facility: &'static (dyn SharedMemFacility + 'static)) {
    let _ = INSTALLED_SHARED_MEM.set(facility);
}

/// The boot-installed shared-memory facility, or the fail-closed
/// [`NULL_SHARED_MEM_FACILITY`] before boot installs one (every consumer
/// then fails closed with [`Errno::NotImplemented`]).
#[must_use]
pub fn installed_shared_mem_facility() -> &'static (dyn SharedMemFacility + 'static) {
    match INSTALLED_SHARED_MEM.get() {
        Ok(Some(facility)) => *facility,
        _ => &NULL_SHARED_MEM_FACILITY,
    }
}

/// The shared [`NullSharedMemFacility`] the syscall handler defaults to.
pub static NULL_SHARED_MEM_FACILITY: NullSharedMemFacility = NullSharedMemFacility;

/// Validate that the caller's `[offset, offset + len)` sub-region of a
/// granted [`HwResource`] is a memory window `mmio_map` can map, returning
/// the `(phys_base, len)` the [`MmioMapFacility`] takes (the sub-region's
/// physical base and length).
///
/// This is the input-validation half of the `mmio_map` handler, kept here
/// as a pure function so it is exercised directly by unit tests
/// (validate every input):
///
/// * the resource must be a window ([`HwResourceKind::is_window`]) — a kind
///   whose far side is a memory-mapped block. A [`HwResourceKind::Port`]
///   (x86 I/O ports), [`HwResourceKind::Irq`], or [`HwResourceKind::Dma`]
///   grant is **not** a mappable window and is refused with
///   [`Errno::OutOfRange`], even though its required capability may also be
///   `CAP_MMIO_MAP`;
/// * `len` must be non-zero and fit in `usize` on the target;
/// * `[offset, offset + len)` must lie **wholly inside** the granted
///   window (`offset + len <= resource.length()`) — a driver maps a
///   sub-region *inside* its grant, never past it (no
///   ambient authority;). Mapping a bounded sub-region is what lets a
///   driver granted a large outbound bus aperture map just the single BAR
///   it enumerated, instead of the whole 1 GiB window;
/// * `base + offset + len` must not overflow the address space.
///
/// # Errors
///
/// * [`Errno::OutOfRange`] — the resource is not a mappable memory window,
///   its wire discriminant is unknown, or the sub-region escapes the
///   granted window.
/// * [`Errno::LengthOutOfRange`] — `len` is zero, exceeds `usize`, or the
///   absolute `base + offset + len` overflows.
pub fn mappable_subwindow(
    resource: &HwResource,
    offset: u64,
    len: usize,
) -> Result<(u64, usize), Errno> {
    // A known-but-non-window kind, or an unknown discriminant, is the wrong
    // shape for `mmio_map`; refuse rather than mapping it.
    if !resource.kind().is_some_and(HwResourceKind::is_window) {
        return Err(Errno::OutOfRange);
    }
    if len == 0 {
        return Err(Errno::LengthOutOfRange);
    }
    let len_u64 = u64::try_from(len).map_err(|_| Errno::LengthOutOfRange)?;
    // The requested sub-region must lie wholly inside the granted window:
    // `offset + len <= grant length`. A sub-region that escapes the grant
    // would reach memory the driver was never granted, so it is refused
    // (fail closed; no ambient authority).
    let end = offset.checked_add(len_u64).ok_or(Errno::OutOfRange)?;
    if end > resource.length() {
        return Err(Errno::OutOfRange);
    }
    // The absolute physical base of the sub-region; an overflow names no
    // real region (validate every input, never wrap).
    let phys_base = resource
        .base()
        .checked_add(offset)
        .ok_or(Errno::LengthOutOfRange)?;
    phys_base
        .checked_add(len_u64)
        .ok_or(Errno::LengthOutOfRange)?;
    Ok((phys_base, len))
}

/// The validated shape of a granted DMA constraint the `dma_alloc` handler
/// bounds a carve by.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct DmaConstraint {
    /// Exclusive CPU-side addressing upper bound a device behind this grant
    /// may reach (`0` declares no constraint).
    pub addr_limit: u64,
    /// Maximum buffer extent in bytes the grant permits (`0` declares no
    /// declared maximum).
    pub max_len: u64,
    /// Far-side (bus/PCIe-space) base of a translating inbound viewport,
    /// which may itself be `0`.
    pub translated_base: u64,
    /// The grant is a translating viewport, whose `max_len` is the window's
    /// extent, rather than an untranslated constraint.
    pub translated: bool,
    /// How the device's accesses meet the CPU's caches.
    pub coherence: DmaCoherence,
}

/// Validate that a granted [`HwResource`] is a [`HwResourceKind::Dma`]
/// constraint `dma_alloc` can bound a carve by, returning its
/// [`DmaConstraint`].
///
/// # Errors
///
/// [`Errno::OutOfRange`] — the resource is not a DMA constraint, or its wire
/// discriminant is unknown.
pub fn dma_constraint(resource: &HwResource) -> Result<DmaConstraint, Errno> {
    // A known-but-non-DMA kind, or an unknown discriminant, is the wrong shape
    // for `dma_alloc`; refuse rather than carving against it.
    let coherence = resource.dma_coherence().ok_or(Errno::OutOfRange)?;
    Ok(DmaConstraint {
        addr_limit: resource.base(),
        max_len: resource.length(),
        translated_base: resource.translated_base(),
        translated: resource.is_translated_dma_window(),
        coherence,
    })
}

/// Resolve the **device-visible** base address a driver programs into its
/// hardware for the `len` bytes at CPU-physical `cpu_phys`, honouring the
/// grant's inbound-viewport translation.
///
/// * An **untranslated** constraint passes addresses through: the device
///   names a buffer by its CPU-physical base.
/// * A **translated** window, whatever bus address it starts at, zero
///   included, maps the CPU window `[cpu_base, addr_limit)` onto the bus
///   window `[translated_base, translated_base + max_len)`, where
///   `cpu_base = addr_limit - max_len`. A buffer at `cpu_phys` is seen by
///   the device at `translated_base + (cpu_phys - cpu_base)`, and only a
///   buffer the window holds whole is named at all: memory carved under
///   another grant may lie partly outside this one.
///
/// # Errors
///
/// [`Errno::OutOfRange`] when the `len` bytes do not lie wholly within the
/// translating viewport's CPU window, or the translated address overflows.
pub fn translate_device_addr(
    constraint: &DmaConstraint,
    cpu_phys: u64,
    len: u64,
) -> Result<u64, Errno> {
    if !constraint.translated {
        return Ok(cpu_phys);
    }
    tairix_abi::hwtree::translate_dma_window(
        constraint.addr_limit,
        constraint.max_len,
        constraint.translated_base,
        cpu_phys,
        len.max(1),
    )
    .ok_or(Errno::OutOfRange)
}

/// The bound a carve under `constraint` is placed below for a device driving
/// `reach`, `0` answering that none applies: the grant's own, narrowed where
/// the device reaches less, never widened. The reach bounds the address the
/// device sees, so across a translating viewport it is brought back to the
/// CPU window the bus side maps.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a reach that stops short of a translating
/// viewport's bus side.
pub fn carve_limit(constraint: &DmaConstraint, reach: DmaReach) -> Result<u64, Errno> {
    let Some(device_end) = reach.end() else {
        return Ok(constraint.addr_limit);
    };
    let cpu_end = if constraint.translated {
        let cpu_base = constraint
            .addr_limit
            .checked_sub(constraint.max_len)
            .ok_or(Errno::OutOfRange)?;
        let reached = device_end
            .checked_sub(constraint.translated_base)
            .filter(|&reached| reached != 0)
            .ok_or(Errno::OutOfRange)?;
        cpu_base.saturating_add(reached)
    } else {
        device_end
    };
    Ok(match constraint.addr_limit {
        0 => cpu_end,
        limit => limit.min(cpu_end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use tairix_kernel_mem::Unpublished;

    #[test]
    fn null_facility_fails_closed() {
        assert_eq!(
            NULL_MMIO_MAP_FACILITY.map_window(0xFE00_0000, 0x1000, MmioMemoryKind::Device),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            NullMmioMapFacility.map_window(0, 0x1000, MmioMemoryKind::WriteBack),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            NullMmioMapFacility.map_window(0, 0x1000, MmioMemoryKind::WriteCombine),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            NULL_MMIO_MAP_FACILITY.unmap_window(0x4000_0000, &mut Unpublished),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn mappable_subwindow_accepts_the_whole_mmio_and_bus_windows() {
        // Offset 0, full length: the whole granted window (the register-block
        // case where the request equals the grant).
        let mmio = HwResource::mmio(0xFE98_0000, 0x4000);
        assert_eq!(
            mappable_subwindow(&mmio, 0, 0x4000),
            Ok((0xFE98_0000, 0x4000))
        );

        let bus = HwResource::bus_window(0x6000_0000, 0x400_0000, 0xF800_0000);
        assert_eq!(
            mappable_subwindow(&bus, 0, 0x400_0000),
            Ok((0x6000_0000, 0x400_0000))
        );

        // A linear scan-out surface maps exactly like a plain window (the
        // display service's grant, `plans/DISPLAY.md` D7b): whole window
        // in, escape refused.
        let mode = tairix_abi::driver::display::DisplayMode {
            width_px: 1280,
            height_px: 720,
            stride_bytes: 5120,
            format: tairix_abi::driver::display::DisplayFormat::Bgra8888,
        };
        let fb = HwResource::framebuffer(
            0x4000_0000,
            &mode,
            tairix_abi::hwtree::FramebufferMemory::WriteCombine,
        )
        .expect("valid mode");
        assert_eq!(
            mappable_subwindow(&fb, 0, 5120 * 720),
            Ok((0x4000_0000, 5120 * 720))
        );
        assert_eq!(
            mappable_subwindow(&fb, 0, 5120 * 720 + 1),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn mappable_subwindow_maps_only_the_requested_sub_region() {
        // A small BAR inside a large (1 GiB) outbound bus window: the
        // sub-region's absolute physical base is `grant.base() + offset` and
        // its length is the request, never the whole 1 GiB grant
        // (the defect this fixes).
        let bus = HwResource::bus_window(0x6_0000_0000, 0x4000_0000, 0xC000_0000);
        assert_eq!(
            mappable_subwindow(&bus, 0x3D50_0000, 0x1000),
            Ok((0x6_3D50_0000, 0x1000))
        );
    }

    #[test]
    fn mappable_subwindow_rejects_a_sub_region_escaping_the_grant() {
        // `offset + len` past the granted window would reach memory the
        // driver was never granted: refused fail-closed.
        let mmio = HwResource::mmio(0xFE98_0000, 0x4000);
        assert_eq!(
            mappable_subwindow(&mmio, 0x3000, 0x2000),
            Err(Errno::OutOfRange)
        );
        // An offset already at the end, any non-zero len: still out of range.
        assert_eq!(
            mappable_subwindow(&mmio, 0x4000, 0x1000),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn mappable_subwindow_rejects_non_window_kinds() {
        // A DMA constraint, an IRQ line, and an x86 port range are not
        // memory windows `mmio_map` can map.
        assert_eq!(
            mappable_subwindow(
                &HwResource::dma(0x4000_0000, 0, tairix_abi::DmaCoherence::Snooped),
                0,
                0x1000
            ),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            mappable_subwindow(&HwResource::irq(33, 1), 0, 0x1000),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            mappable_subwindow(&HwResource::port(0x3F8, 8), 0, 0x1000),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn mappable_subwindow_rejects_zero_length() {
        assert_eq!(
            mappable_subwindow(&HwResource::mmio(0xFE00_0000, 0x1000), 0, 0),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn mappable_subwindow_rejects_overflowing_window() {
        // base + offset + len wraps the 64-bit address space: no real region.
        // The grant length is large enough that the bound check passes and the
        // absolute-base overflow is the rejecting condition.
        assert_eq!(
            mappable_subwindow(&HwResource::mmio(u64::MAX - 0x10, u64::MAX), 0, 0x1000),
            Err(Errno::LengthOutOfRange)
        );
    }

    fn null_custodian() -> DmaCustodian {
        DmaCustodian::untranslated(
            1,
            1,
            &NULL_DMA_QUARANTINE,
            tairix_abi::DmaCoherence::Snooped,
        )
    }

    #[test]
    fn null_dma_facility_fails_closed() {
        assert_eq!(
            NULL_DMA_ALLOC_FACILITY.alloc(0x1000, 0, null_custodian()),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            NullDmaAllocFacility.alloc(0x1000, 0x4000_0000, null_custodian()),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn the_null_quarantine_refuses_custody_and_frees_nothing() {
        // No custody means no carve: every reservation is refused.
        assert_eq!(NULL_DMA_QUARANTINE.reserve(3), Err(DmaError::NoCustody));
        assert_eq!(
            NULL_DMA_QUARANTINE.release(3, 9),
            Err(Errno::NotImplemented)
        );
        assert_eq!(NULL_DMA_QUARANTINE.retire(3), Err(Errno::NotImplemented));
    }

    #[test]
    fn dma_constraint_accepts_a_dma_grant() {
        // An untranslated constraint: the limit + extent are recovered and
        // there is no far-side viewport base.
        let plain = HwResource::dma(0x4000_0000, 0x1_0000, DmaCoherence::Snooped);
        assert_eq!(
            dma_constraint(&plain),
            Ok(DmaConstraint {
                addr_limit: 0x4000_0000,
                max_len: 0x1_0000,
                translated_base: 0,
                translated: false,
                coherence: DmaCoherence::Snooped,
            })
        );

        // A translating inbound viewport carries the far-side bus base, and a
        // device that does not snoop says so.
        let translated = HwResource::dma_translated(
            0xC000_0000,
            0x10_0000,
            0x4_0000_0000,
            DmaCoherence::Unsnooped,
        );
        assert_eq!(
            dma_constraint(&translated),
            Ok(DmaConstraint {
                addr_limit: 0xC000_0000,
                max_len: 0x10_0000,
                translated_base: 0x4_0000_0000,
                translated: true,
                coherence: DmaCoherence::Unsnooped,
            })
        );
    }

    #[test]
    fn dma_constraint_rejects_non_dma_kinds() {
        // An MMIO window, a bus window, an IRQ line, and a port range are not
        // DMA constraints `dma_alloc` can carve against.
        assert_eq!(
            dma_constraint(&HwResource::mmio(0xFE00_0000, 0x1000)),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            dma_constraint(&HwResource::bus_window(
                0x6000_0000,
                0x400_0000,
                0xF800_0000
            )),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            dma_constraint(&HwResource::irq(33, 1)),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            dma_constraint(&HwResource::port(0x3F8, 8)),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn translate_device_addr_passes_an_untranslated_constraint_through() {
        // A coherent (untranslated) constraint names the device by the
        // CPU-physical base unchanged.
        let coherent = dma_constraint(&HwResource::dma(
            0x4000_0000,
            0x1_0000,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert_eq!(
            translate_device_addr(&coherent, 0x10_0000, 1),
            Ok(0x10_0000)
        );
        // A zero base passes through too.
        assert_eq!(translate_device_addr(&coherent, 0, 1), Ok(0));
    }

    #[test]
    fn translate_device_addr_rebases_a_translating_viewport() {
        // An inbound viewport: CPU window [0, 0x2_0000_0000) mapped onto
        // bus window [0x4_0000_0000, 0x6_0000_0000) (cpu_base = top - len = 0).
        // A buffer carved at CPU-physical 0x10_0000 is seen by the device at
        // 0x4_0000_0000 + 0x10_0000.
        let viewport = dma_constraint(&HwResource::dma_translated(
            0x2_0000_0000,
            0x2_0000_0000,
            0x4_0000_0000,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert_eq!(
            translate_device_addr(&viewport, 0x10_0000, 1),
            Ok(0x4_0010_0000)
        );
        // The lowest CPU address maps to the far-side base exactly.
        assert_eq!(translate_device_addr(&viewport, 0, 1), Ok(0x4_0000_0000));
    }

    #[test]
    fn translate_device_addr_rebases_a_nonzero_cpu_base_viewport() {
        // A viewport whose CPU window does not start at 0: top 0x3000,
        // extent 0x1000 → cpu_base 0x2000, mapped onto bus base 0x9000_0000.
        let viewport = dma_constraint(&HwResource::dma_translated(
            0x3000,
            0x1000,
            0x9000_0000,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert_eq!(translate_device_addr(&viewport, 0x2000, 1), Ok(0x9000_0000));
        assert_eq!(translate_device_addr(&viewport, 0x2800, 1), Ok(0x9000_0800));
        // A base below the viewport's CPU base fails closed (never wraps).
        assert_eq!(
            translate_device_addr(&viewport, 0x1000, 1),
            Err(Errno::OutOfRange)
        );
        // A base at the aperture top is out of the viewport.
        assert_eq!(
            translate_device_addr(&viewport, 0x3000, 1),
            Err(Errno::OutOfRange)
        );
        // So is a buffer that starts inside it and ends past its top.
        assert_eq!(
            translate_device_addr(&viewport, 0x2800, 0x800),
            Ok(0x9000_0800)
        );
        assert_eq!(
            translate_device_addr(&viewport, 0x2800, 0x801),
            Err(Errno::OutOfRange)
        );
    }

    fn reach(bits: u32) -> DmaReach {
        DmaReach::new(bits).unwrap()
    }

    #[test]
    fn a_carve_is_bounded_by_the_narrower_of_the_grant_and_the_device() {
        let unbounded =
            dma_constraint(&HwResource::dma(0, 0, tairix_abi::DmaCoherence::Snooped)).unwrap();
        assert_eq!(carve_limit(&unbounded, DmaReach::FULL), Ok(0));
        assert_eq!(carve_limit(&unbounded, reach(32)), Ok(1 << 32));
        let low = dma_constraint(&HwResource::dma(
            0x4000_0000,
            0,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert_eq!(
            carve_limit(&low, reach(32)),
            Ok(0x4000_0000),
            "never widened"
        );
        assert_eq!(carve_limit(&low, reach(24)), Ok(1 << 24));
    }

    #[test]
    fn a_device_reach_bounds_the_bus_side_of_a_viewport() {
        // CPU [0x8000_0000, 0x1_8000_0000) seen at bus [0x4000_0000, ..).
        let viewport = dma_constraint(&HwResource::dma_translated(
            0x1_8000_0000,
            0x1_0000_0000,
            0x4000_0000,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert_eq!(carve_limit(&viewport, DmaReach::FULL), Ok(0x1_8000_0000));
        // Bus addresses below 4 GiB are the window's first 3 GiB.
        assert_eq!(
            carve_limit(&viewport, reach(32)),
            Ok(0x8000_0000 + 0xC000_0000)
        );
        assert_eq!(
            translate_device_addr(&viewport, 0x8000_0000 + 0xC000_0000 - 0x1000, 1),
            Ok(0xFFFF_F000)
        );
        // A device whose reach ends at or below the bus base reaches none.
        assert_eq!(carve_limit(&viewport, reach(30)), Err(Errno::OutOfRange));
    }

    #[test]
    fn translate_device_addr_rebases_a_window_whose_bus_side_starts_at_zero() {
        // `dma-ranges` mapping bus 0 onto CPU 0x8000_0000: the device names a
        // buffer by its offset into the window, never by its CPU address.
        let window = dma_constraint(&HwResource::dma_translated(
            0x8000_0000 + 0x4000_0000,
            0x4000_0000,
            0,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .unwrap();
        assert!(window.translated);
        assert_eq!(translate_device_addr(&window, 0x8000_1000, 1), Ok(0x1000));
        assert_eq!(
            translate_device_addr(&window, 0x7FFF_F000, 1),
            Err(Errno::OutOfRange)
        );
    }
}
