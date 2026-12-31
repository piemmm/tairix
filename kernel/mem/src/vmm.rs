//! Virtual-memory manager — per-process address space.
//!
//! `kernel/mem` is architecture-neutral. The actual page-table format
//! (4-level x86_64, 4-level aarch64, Sv39 riscv64, WASM linear memory)
//! is implemented in `kernel/arch/*` and plugged in through the Arch HAL
//! page-table surface — [`tairix_arch_api::mmu::AddressSpace`] for the
//! map / translate / unmap walk and [`tairix_arch_api::tlb::TlbShootdown`]
//! for the per-page TLB invalidation. `kernel/mem` names **only** those
//! HAL traits; it no longer defines its own page-table trait
//! (one vocabulary; `plans/WIRING.md` Stage W5b-2).
//!
//! [`AddressSpace`] is a *thin* generic façade over a port's HAL
//! [`tairix_arch_api::mmu::AddressSpace`] (`+ TlbShootdown`)
//! implementation. It owns the page-table object, exposes
//! capability-checked map / unmap / translate operations in
//! `kernel/mem`'s own [`Page`] / [`Frame`] / [`MapFlags`] currency
//! (bridged to the HAL's `u64` / [`tairix_arch_api::mmu::PageFlags`]
//! vocabulary at the boundary), and tracks the high-level mapping ranges
//! (so leak-checking and double-mapping detection can be done
//! independently of the arch).
//!
//! # Host-testability
//!
//! A `HostPageTable` test double — an ordered map of leaves by address —
//! is provided under `#[cfg(test)]`. It exercises every public path of
//! [`AddressSpace`] on a developer workstation without ever touching a
//! real CPU page table.

use core::fmt;
use core::num::NonZeroU64;

use tairix_arch_api::mmu::{AccessTracking, AddressSpace as HalAddressSpace, MapError, PageFlags};
use tairix_arch_api::tlb::TlbShootdown;
#[cfg(any(test, feature = "host-tests"))]
use tairix_collections::OrderedMap;
use tairix_collections::RadixTree;

use crate::error::AllocError;
use crate::frame::{Frame, PhysAddr, PAGE_SHIFT, PAGE_SIZE};
use crate::retire::SpaceTlb;

// `bitflags_like!` — a tiny in-crate macro that synthesises just enough of
// the well-known `bitflags` crate to avoid adding a dependency for one
// type. It is defined here at the top of the module so the `MapFlags!`
// invocation below has it in scope.
macro_rules! bitflags_like {
    (
        $(#[$outer:meta])*
        $vis:vis struct $Name:ident($T:ty) {
            $( $(#[$inner:meta])* const $Flag:ident = $Value:expr; )*
        }
    ) => {
        $(#[$outer])*
        $vis struct $Name($T);

        impl $Name {
            $(
                $(#[$inner])*
                pub const $Flag: Self = Self($Value);
            )*

            /// The empty set.
            #[must_use]
            pub const fn empty() -> Self { Self(0) }

            /// `true` if `self` contains every bit in `other`.
            #[must_use]
            pub const fn contains(self, other: Self) -> bool {
                (self.0 & other.0) == other.0
            }

            /// Raw bit pattern.
            #[must_use]
            pub const fn bits(self) -> $T { self.0 }

            /// The union of two sets — the `const` counterpart of
            /// [`core::ops::BitOr`], usable when building a flag constant.
            #[must_use]
            pub const fn union(self, other: Self) -> Self { Self(self.0 | other.0) }
        }

        impl core::ops::BitOr for $Name {
            type Output = Self;
            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl core::ops::BitAnd for $Name {
            type Output = Self;
            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
    };
}

/// Virtual byte address.
///
/// Mirrors [`crate::PhysAddr`] for the virtual half of the world.
/// Keeping them distinct types prevents accidental cross-use in kernel
/// APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtAddr(u64);

impl VirtAddr {
    /// Wrap a raw `u64` as a virtual address.
    #[must_use]
    pub const fn new(addr: u64) -> Self {
        Self(addr)
    }

    /// The numeric value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// `true` if this address is page-aligned.
    #[must_use]
    pub const fn is_page_aligned(self) -> bool {
        (self.0 & (PAGE_SIZE as u64 - 1)) == 0
    }
}

impl fmt::Display for VirtAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#018x}", self.0)
    }
}

/// A page-aligned virtual address.
///
/// Pages always exist at frame granularity (4 KiB). Constructing a
/// `Page` from a misaligned [`VirtAddr`] is a programmer error and
/// surfaces as [`PageTableError::Misaligned`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Page(VirtAddr);

impl Page {
    /// Create a [`Page`] from a page-aligned virtual address.
    ///
    /// # Errors
    ///
    /// [`PageTableError::Misaligned`] if `addr` is not page-aligned.
    pub fn from_addr(addr: VirtAddr) -> Result<Self, PageTableError> {
        if addr.is_page_aligned() {
            Ok(Self(addr))
        } else {
            Err(PageTableError::Misaligned)
        }
    }

    /// Start address of the page.
    #[must_use]
    pub fn start(self) -> VirtAddr {
        self.0
    }

    /// The page whose [`number`](Self::number) is `number`.
    fn numbered(number: u64) -> Self {
        Self(VirtAddr::new(number << PAGE_SHIFT))
    }

    /// Page number (`addr >> 12`).
    #[must_use]
    pub fn number(self) -> u64 {
        self.0.as_u64() >> PAGE_SHIFT
    }
}

bitflags_like! {
    /// Permission and attribute bits a page may carry.
    ///
    /// This is an architecture-neutral subset of the bits every Tier-1
    /// MMU supports. Architecture crates translate these into native
    /// page-table entries during Stage 3.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct MapFlags(u8) {
        /// Page is readable.
        const READ      = 0b0000_0001;
        /// Page is writable.
        const WRITE     = 0b0000_0010;
        /// Page is executable.
        const EXEC      = 0b0000_0100;
        /// Page is accessible from ring 3 / EL0 / U-mode.
        const USER      = 0b0000_1000;
        /// Page is mapped with caching disabled (MMIO).
        const NO_CACHE  = 0b0001_0000;
        /// Page backs a buffer shared with a DMA master that does not snoop
        /// the CPU's caches (the HAL [`PageFlags::DMA_COHERENT`]): mapped
        /// Normal Non-Cacheable, or refused by a port that cannot. Distinct
        /// from [`Self::NO_CACHE`] (Device/MMIO): a DMA buffer is accessed
        /// with ordinary loads and stores.
        const DMA_COHERENT = 0b0010_0000;
        /// Page is a write-mostly framebuffer aperture whose stores may be
        /// gathered and combined.
        const WRITE_COMBINE = 0b0100_0000;
        /// Page backs a buffer a DMA master reads or writes, whatever its
        /// memory type (the HAL [`PageFlags::DMA`]).
        const DMA = 0b1000_0000;
    }
}

impl MapFlags {
    /// Every attribute that maps a page as something other than ordinary
    /// write-back RAM.
    pub const NOT_CACHEABLE: Self = Self::NO_CACHE
        .union(Self::DMA_COHERENT)
        .union(Self::WRITE_COMBINE);
}

/// Errors a page-table operation may report.
///
/// These are *distinct* from [`AllocError`] because the caller wants to
/// distinguish "the operation itself was malformed" from "we ran out of
/// memory while servicing it".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PageTableError {
    /// The address was not page-aligned.
    Misaligned,
    /// The page is already mapped (caller must unmap first).
    AlreadyMapped,
    /// The page is not currently mapped.
    NotMapped,
    /// A contiguous virtual-page or physical-frame range overflowed its
    /// address representation before any mapping was installed.
    AddressOverflow,
    /// The flags are inconsistent (e.g. `EXEC | WRITE` for a process
    /// that requested W^X). Defensive — the trait implementation may
    /// also use this to surface MMU constraints.
    InvalidFlags,
    /// The underlying allocator failed.
    AllocFailed(AllocError),
    /// The backend cannot do what was asked (the fail-closed
    /// [`tairix_arch_api::mmu::MapError::Unsupported`]): a memory type its
    /// page tables cannot state, such as a buffer a device that does not
    /// snoop shares on a port with no uncached memory type.
    Unsupported,
}

impl From<AllocError> for PageTableError {
    fn from(e: AllocError) -> Self {
        Self::AllocFailed(e)
    }
}

/// The page-table backend a [`AddressSpace`] drives.
///
/// `kernel/mem` no longer defines its own page-table trait: the backend
/// is exactly the Arch HAL [`tairix_arch_api::mmu::AddressSpace`] (the
/// map / translate / unmap walk) plus [`TlbShootdown`] (the per-page
/// invalidation the map/unmap path issues), held together by this alias
/// so the bound is written once. Every
/// architecture port implements both traits; the in-crate
/// `HostPageTable` double implements them too so the façade stays
/// host-testable.
pub trait PageTable: HalAddressSpace + TlbShootdown {}

impl<T: HalAddressSpace + TlbShootdown> PageTable for T {}

/// Translate `kernel/mem`'s [`MapFlags`] into the HAL's neutral
/// [`PageFlags`] permission set (one decode at the boundary). `kernel/mem`'s `NO_CACHE` is the HAL's `DEVICE`
/// (uncached / strongly-ordered) attribute.
fn to_page_flags(flags: MapFlags) -> PageFlags {
    let mut out = PageFlags::empty();
    if flags.contains(MapFlags::READ) {
        out = out | PageFlags::READ;
    }
    if flags.contains(MapFlags::WRITE) {
        out = out | PageFlags::WRITE;
    }
    if flags.contains(MapFlags::EXEC) {
        out = out | PageFlags::EXEC;
    }
    if flags.contains(MapFlags::USER) {
        out = out | PageFlags::USER;
    }
    if flags.contains(MapFlags::NO_CACHE) {
        out = out | PageFlags::DEVICE;
    }
    if flags.contains(MapFlags::DMA_COHERENT) {
        out = out | PageFlags::DMA_COHERENT;
    }
    if flags.contains(MapFlags::WRITE_COMBINE) {
        out = out | PageFlags::WRITE_COMBINE;
    }
    if flags.contains(MapFlags::DMA) {
        out = out | PageFlags::DMA;
    }
    out
}

/// Inverse of [`to_page_flags`]: decode a HAL [`PageFlags`] leaf back
/// into `kernel/mem`'s [`MapFlags`] currency.
fn from_page_flags(flags: PageFlags) -> MapFlags {
    let mut out = MapFlags::empty();
    if flags.contains(PageFlags::READ) {
        out = out | MapFlags::READ;
    }
    if flags.contains(PageFlags::WRITE) {
        out = out | MapFlags::WRITE;
    }
    if flags.contains(PageFlags::EXEC) {
        out = out | MapFlags::EXEC;
    }
    if flags.contains(PageFlags::USER) {
        out = out | MapFlags::USER;
    }
    if flags.contains(PageFlags::DEVICE) {
        out = out | MapFlags::NO_CACHE;
    }
    if flags.contains(PageFlags::DMA_COHERENT) {
        out = out | MapFlags::DMA_COHERENT;
    }
    if flags.contains(PageFlags::WRITE_COMBINE) {
        out = out | MapFlags::WRITE_COMBINE;
    }
    if flags.contains(PageFlags::DMA) {
        out = out | MapFlags::DMA;
    }
    out
}

/// Map a HAL [`MapError`] onto `kernel/mem`'s [`PageTableError`] at the
/// boundary. A pool-exhaustion failure becomes the allocator's
/// [`AllocError::OutOfMemory`], so callers see one OOM type.
fn from_map_error(err: MapError) -> PageTableError {
    match err {
        MapError::Misaligned => PageTableError::Misaligned,
        MapError::AlreadyMapped => PageTableError::AlreadyMapped,
        MapError::InvalidFlags => PageTableError::InvalidFlags,
        MapError::PoolExhausted => PageTableError::AllocFailed(AllocError::OutOfMemory),
        MapError::NotMapped => PageTableError::NotMapped,
        // `kernel/mem`'s map/unmap façade only ever drives `map_page`,
        // `translate`, and `unmap`, none of which return `Unsupported`.
        // The arm carries the failure faithfully so a future caller that
        // *does* route such an operation through this layer fails closed
        // rather than seeing a mislabelled error.
        MapError::Unsupported => PageTableError::Unsupported,
    }
}

/// Per-process virtual address space.
///
/// `AddressSpace` is generic over `P: PageTable` — the Arch HAL
/// page-table backend (a port's [`tairix_arch_api::mmu::AddressSpace`]
/// `+ TlbShootdown`). The arch crates provide one (their `paging`
/// `AddressSpace`); this crate's tests use `HostPageTable`.
pub struct AddressSpace<P: PageTable> {
    table: P,
    /// The number of every page this layer mapped: what it counts, searches
    /// and tears down by, without walking the table. Taking a page out keeps
    /// its nodes, so putting it back allocates nothing.
    live: RadixTree<()>,
    /// The other CPUs a cleared entry must be discarded on; [`None`] for a
    /// space no dispatcher makes active.
    tlb: Option<SpaceTlb>,
}

impl<P: PageTable> AddressSpace<P> {
    /// Construct a new address space wrapping `table`.
    ///
    /// The supplied table is expected to be empty. We do not assert it,
    /// because Stage-3 arch implementations may pre-install kernel
    /// fixed mappings before handing the table off.
    #[must_use]
    pub fn new(table: P) -> Self {
        Self {
            table,
            live: RadixTree::new(),
            tlb: None,
        }
    }

    /// Reach the CPUs `tlb` tracks whenever an entry of this space is cleared.
    /// Done before the space is made active on any CPU, which crate privacy
    /// holds to: only a live space's construction attaches one.
    pub(crate) fn attach_tlb(&mut self, tlb: SpaceTlb) {
        self.tlb = Some(tlb);
    }

    /// The reach a live space's construction attached, if any.
    #[must_use]
    pub fn tlb(&self) -> Option<&SpaceTlb> {
        self.tlb.as_ref()
    }

    /// Discard `pages` cleared pages from `base` on every other CPU the space
    /// may be cached on, returning once none can use them.
    pub(crate) fn shoot_remote(&self, base: u64, pages: u64) {
        if let Some(tlb) = &self.tlb {
            tlb.shoot_remote(base, pages);
        }
    }

    /// Make `pages` pages newly mapped from `base` reachable from the other
    /// CPUs the space runs on ([`SpaceTlb::publish_remote`]).
    pub(crate) fn publish_remote(&self, base: u64, pages: u64) {
        if let Some(tlb) = &self.tlb {
            tlb.publish_remote(base, pages);
        }
    }

    /// Map `page` → `frame`, recording the mapping and
    /// [publishing](TlbShootdown::publish_mappings) it to the calling CPU: the
    /// page held nothing, so there is no translation of it to discard.
    ///
    /// # Errors
    ///
    /// [`PageTableError::AlreadyMapped`] if this layer already records a
    /// mapping for `page`, [`PageTableError::AllocFailed`] if it has no memory
    /// to record one; otherwise propagates the bridged HAL [`MapError`] from
    /// [`tairix_arch_api::mmu::AddressSpace::map_page`]. Nothing is mapped on
    /// a refusal.
    pub fn map(&mut self, page: Page, frame: Frame, flags: MapFlags) -> Result<(), PageTableError> {
        // Recorded before the entry is made, so a refused record leaves no
        // entry behind.
        match self.live.try_insert(page.number(), ()) {
            Ok(None) => {}
            Ok(Some(())) => return Err(PageTableError::AlreadyMapped),
            Err(_) => return Err(PageTableError::AllocFailed(AllocError::OutOfMemory)),
        }
        let vaddr = page.start().as_u64();
        if let Err(err) = self
            .table
            .map_page(vaddr, frame.start().as_u64(), to_page_flags(flags))
        {
            self.live.remove(page.number());
            return Err(from_map_error(err));
        }
        self.table.publish_mappings(vaddr, 1);
        Ok(())
    }

    /// Map `page_count` consecutive virtual pages to consecutive physical
    /// frames and publish them as one range, as [`Self::map`] does one page.
    ///
    /// The operation validates the complete range before editing the page
    /// table. If a backend rejects a leaf after an earlier leaf was installed,
    /// every leaf from this call is removed and discarded on every CPU running
    /// the space before the error returns: a sibling thread may have used one,
    /// and the caller may give the frames to another. A zero page count is a
    /// successful no-op.
    ///
    /// # Errors
    ///
    /// Returns [`PageTableError::AddressOverflow`] when either range cannot be
    /// represented, [`PageTableError::AlreadyMapped`] when any destination
    /// page is live, [`PageTableError::AllocFailed`] when a page's record
    /// cannot be allocated, or the bridged backend error from
    /// [`HalAddressSpace::map_page`].
    pub fn map_contiguous(
        &mut self,
        start_page: Page,
        start_frame: Frame,
        page_count: usize,
        flags: MapFlags,
    ) -> Result<(), PageTableError> {
        if page_count == 0 {
            return Ok(());
        }
        let last_index = page_count - 1;
        let last_byte_offset = u64::try_from(last_index)
            .ok()
            .and_then(|index| index.checked_mul(PAGE_SIZE as u64))
            .ok_or(PageTableError::AddressOverflow)?;
        let start_vaddr = start_page.start().as_u64();
        let last_vaddr = start_vaddr
            .checked_add(last_byte_offset)
            .ok_or(PageTableError::AddressOverflow)?;
        start_frame
            .0
            .checked_add(last_index)
            .ok_or(PageTableError::AddressOverflow)?;
        if self
            .next_live(start_page, Page(VirtAddr::new(last_vaddr)))
            .is_some()
        {
            return Err(PageTableError::AlreadyMapped);
        }

        for offset in 0..page_count {
            let vaddr = start_vaddr + offset as u64 * PAGE_SIZE as u64;
            let page = Page(VirtAddr::new(vaddr));
            let frame = Frame(start_frame.0 + offset);
            let mapped = match self.live.try_insert(page.number(), ()) {
                Ok(_) => self
                    .table
                    .map_page(vaddr, frame.start().as_u64(), to_page_flags(flags))
                    .map_err(from_map_error),
                Err(_) => Err(PageTableError::AllocFailed(AllocError::OutOfMemory)),
            };
            if let Err(err) = mapped {
                self.live.remove(page.number());
                for rollback in 0..offset {
                    let rollback_vaddr = start_vaddr + rollback as u64 * PAGE_SIZE as u64;
                    let rollback_page = Page(VirtAddr::new(rollback_vaddr));
                    let _ = self.table.unmap(rollback_vaddr);
                    self.live.remove(rollback_page.number());
                }
                self.table.flush_range(start_vaddr, offset);
                self.shoot_remote(start_vaddr, offset as u64);
                return Err(err);
            }
        }
        self.table.publish_mappings(start_vaddr, page_count);
        Ok(())
    }

    /// Tear down the mapping at `page` and return the frame that was
    /// mapped there, flushing the page's TLB entry on the calling CPU.
    ///
    /// # Errors
    ///
    /// [`PageTableError::NotMapped`] if `page` has no live mapping.
    pub fn unmap(&mut self, page: Page) -> Result<Frame, PageTableError> {
        let frame = self.unmap_entry(page)?;
        self.live.remove(page.number());
        Ok(frame)
    }

    /// Take the lowest page this layer records as mapped out of its record.
    fn forget_lowest(&mut self) -> Option<Page> {
        let (number, ()) = self.live.next(0)?;
        self.live.remove(number);
        Some(Page::numbered(number))
    }

    /// Unmap the lowest page this layer records as mapped, returning it with
    /// the frame that was there, or `None` once none remains: a teardown walk
    /// that allocates nothing. The page leaves the record even when the
    /// backend refuses the unmap, so the walk always makes progress.
    pub fn unmap_lowest(&mut self) -> Option<(Page, Result<Frame, PageTableError>)> {
        let page = self.forget_lowest()?;
        Some((page, self.unmap_entry(page)))
    }

    /// [`Self::unmap_lowest`] without the TLB flush: the teardown of a space
    /// no CPU can use a translation of again.
    ///
    /// # Safety
    ///
    /// No CPU may run the space or come to, so the only entries left of it lie
    /// under a tag each CPU discards before it gives the tag another space.
    pub(crate) unsafe fn clear_lowest(&mut self) -> Option<(Page, Result<Frame, PageTableError>)> {
        let page = self.forget_lowest()?;
        let cleared = self
            .table
            .unmap(page.start().as_u64())
            .map(|paddr| Frame::containing(PhysAddr::new(paddr)))
            .map_err(from_map_error);
        Some((page, cleared))
    }

    /// Clear `page`'s page-table entry and flush it, leaving the record to the
    /// caller.
    fn unmap_entry(&mut self, page: Page) -> Result<Frame, PageTableError> {
        let vaddr = page.start().as_u64();
        let paddr = self.table.unmap(vaddr).map_err(from_map_error)?;
        self.table.flush_page(vaddr);
        Ok(Frame::containing(PhysAddr::new(paddr)))
    }

    /// Translate `page` to `(frame, flags)`, or `None` if unmapped.
    #[must_use]
    pub fn translate(&self, page: Page) -> Option<(Frame, MapFlags)> {
        self.table
            .translate(page.start().as_u64())
            .map(|(paddr, flags)| {
                (
                    Frame::containing(PhysAddr::new(paddr)),
                    from_page_flags(flags),
                )
            })
    }

    /// Number of live mappings in this address space.
    #[must_use]
    pub fn mapped_pages(&self) -> usize {
        self.live.len()
    }

    /// Whether this layer records `page` as mapped.
    #[must_use]
    pub fn is_mapped(&self, page: Page) -> bool {
        self.live.contains_key(page.number())
    }

    /// Discard this CPU's cached translation of `page`: a fault found it
    /// already mapped by another CPU, and a port may cache the absence the
    /// fault walked, which would keep it faulting.
    pub fn discard_stale(&mut self, page: Page) {
        self.table.flush_page(page.start().as_u64());
    }

    /// The lowest page this layer records as mapped in `from..=last`: how a
    /// release of a sparse range visits its resident pages alone.
    #[must_use]
    pub fn next_live(&self, from: Page, last: Page) -> Option<Page> {
        let (number, ()) = self.live.next(from.number())?;
        (number <= last.number()).then(|| Page::numbered(number))
    }

    /// How many of the `within` pages just below `page` this layer records as
    /// mapped.
    #[must_use]
    pub fn mapped_below(&self, page: Page, within: u64) -> u64 {
        self.live.count_below(page.number(), within)
    }

    /// Iterate over every page this layer currently records as mapped, in
    /// ascending page order — the enumeration a space teardown walks to
    /// release each remaining mapping exactly once.
    pub fn live_pages(&self) -> impl Iterator<Item = Page> + '_ {
        self.live.iter().map(|(number, ())| Page::numbered(number))
    }

    /// This space's backend declaration of whether it reports a per-page
    /// referenced bit — the honesty the cold-page scanner
    /// ([`crate::coldscan`]) consults before it classifies any page cold.
    #[must_use]
    pub fn access_tracking(&self) -> AccessTracking {
        self.table.access_tracking()
    }

    /// Read and clear the referenced (accessed) bit for `page`, returning
    /// whether it had been touched since the previous clear.
    ///
    /// The referenced-bit half of a clock / second-chance page-replacement
    /// scan (`plans/SWAPSWAPSWAP.md`): the backend clears the bit and
    /// invalidates the page's TLB entry so the next access re-sets it, so a
    /// later probe reading it still-clear proves the page is genuinely cold.
    ///
    /// # Errors
    ///
    /// [`PageTableError::Unsupported`] on a backend whose
    /// [`Self::access_tracking`] is not [`AccessTracking::Supported`]
    /// (fail closed — no fabricated verdict), [`PageTableError::NotMapped`]
    /// if `page` has no live leaf, or [`PageTableError::Misaligned`].
    pub fn test_and_clear_accessed(&mut self, page: Page) -> Result<bool, PageTableError> {
        self.table
            .test_and_clear_accessed(page.start().as_u64())
            .map_err(from_map_error)
    }

    /// Return every allocator-drawn page-table frame of the backend to its
    /// frame source, leaving this space unusable — the forwarding view of
    /// [`tairix_arch_api::mmu::AddressSpace::reclaim_table_frames`], called
    /// by a task's live-space teardown after the last mapping is released.
    ///
    /// # Safety
    ///
    /// As the HAL contract: this space must not be, or ever again become,
    /// the active translation regime of any CPU, and no other reference
    /// into its tables may be live. After the call the space translates
    /// nothing.
    pub(crate) unsafe fn reclaim_table_frames(&mut self) {
        // SAFETY: forwarded caller contract (see above).
        unsafe { self.table.reclaim_table_frames() }
    }

    /// Borrow the underlying page table immutably. Provided so arch
    /// code can inspect (e.g. to dump for a crash report). Mutable
    /// access is intentionally not exposed: mapping must go through
    /// the bookkeeping in [`Self::map`] / [`Self::unmap`].
    #[must_use]
    pub fn table(&self) -> &P {
        &self.table
    }

    /// Mutable access to the backend, for tests only (e.g. to drive a
    /// `HostPageTable`'s modelled referenced bit through `mark_accessed`).
    /// Never compiled into production kernel builds, so the map/unmap
    /// bookkeeping invariant cannot be bypassed at runtime.
    #[cfg(any(test, feature = "host-tests"))]
    pub fn table_mut_for_test(&mut self) -> &mut P {
        &mut self.table
    }

    /// Freeze this address space's live mappings into a registry-storable
    /// [`FrozenAddressSpace`], the `Send + Sync` form the kernel-wide
    /// address-space registry holds for the user-memory copy path.
    ///
    /// A production arch [`PageTable`] backend is not `Send + Sync` (it
    /// owns a `&'static mut` root table and a non-`Sync` page-table frame
    /// source), so a *live* `AddressSpace<P>` cannot be stored behind the
    /// registry's shared lock. Freezing walks each live page through
    /// [`Self::translate`] once — recording the exact `(frame, flags)` the
    /// backend resolves rather than the bookkept flags alone — and yields a
    /// plain, POD snapshot that answers the copy path's permission checks
    /// identically to the source space.
    ///
    /// # Errors
    ///
    /// [`AllocError::OutOfMemory`] when the snapshot cannot be allocated.
    pub fn freeze(&self) -> Result<FrozenAddressSpace, AllocError> {
        let mut mappings = RadixTree::new();
        for page in self.live_pages() {
            if let Some((frame, flags)) = self.translate(page) {
                mappings
                    .try_insert(page.number(), Mapped::new(frame, flags))
                    .map_err(|_| AllocError::OutOfMemory)?;
            }
        }
        Ok(FrozenAddressSpace { mappings })
    }
}

/// A page's frame and flags in one word: the frame's address, whose low bits
/// are nought, over the flags and a set bit that keeps the word from nought.
#[derive(Copy, Clone)]
struct Mapped(NonZeroU64);

impl Mapped {
    fn new(frame: Frame, flags: MapFlags) -> Self {
        let set = NonZeroU64::MIN;
        Self(set | frame.start().as_u64() | u64::from(flags.bits()) << 1)
    }

    fn mapping(self) -> (Frame, MapFlags) {
        let word = self.0.get();
        let [flags, ..] = (word >> 1).to_le_bytes();
        (Frame::containing(PhysAddr::new(word)), MapFlags(flags))
    }
}

/// A frozen, `Send + Sync` read-only snapshot of an [`AddressSpace`]'s
/// live user mappings.
///
/// Produced by [`AddressSpace::freeze`]; see that method for why a live
/// [`AddressSpace`] cannot itself be registry-stored. The snapshot owns
/// only `Copy` plain-old-data (`page -> (frame, flags)`), so it is
/// unconditionally `Send + Sync` and outlives the source space.
///
/// It reflects the mappings present **when it was frozen**, kept current by
/// the kernel publishing each change into it: a syscall or fault that knows
/// which pages it changed applies them through [`Self::apply_page_delta`],
/// and only a whole-space event with no smaller delta to name re-freezes and
/// re-registers. Either way the registry's view describes the current
/// mappings — and it is never widened to a live mutable view.
pub struct FrozenAddressSpace {
    /// By page number.
    mappings: RadixTree<Mapped>,
}

impl UserAddressSpace for FrozenAddressSpace {
    fn translate(&self, page: Page) -> Option<(Frame, MapFlags)> {
        self.mappings.get(page.number()).map(|held| held.mapping())
    }

    fn mapped_pages(&self) -> usize {
        self.mappings.len()
    }

    fn apply_page_delta(&mut self, page: Page, mapping: Option<(Frame, MapFlags)>) -> bool {
        if let Some((frame, flags)) = mapping {
            let mapped = Mapped::new(frame, flags);
            self.mappings.try_insert(page.number(), mapped).is_ok()
        } else {
            self.mappings.remove(page.number());
            true
        }
    }
}

/// Object-safe, read-only view of a task's user address space.
///
/// [`AddressSpace`] is generic over its [`PageTable`] backend, so the
/// kernel cannot hold one address space per task — each potentially a
/// different architecture's page table — behind a single concrete type.
/// `UserAddressSpace` erases that backend down to the *one* operation the
/// [`crate::uaccess`] page walk needs: translating a [`Page`] to its
/// backing `(`[`Frame`]`, `[`MapFlags`]`)`. A per-task registry (the
/// kernel orchestrator in `kernel/core`) keys `dyn UserAddressSpace`
/// values by task id and hands the user-memory copy path a
/// `&dyn UserAddressSpace` to walk (
/// `tests/SECURITY.md` §5).
///
/// The trait deliberately exposes **only** read-side observations: the
/// copy path must never be able to *mutate* a caller's mappings, and a
/// read-only translation is all the fail-closed permission checks in
/// [`crate::uaccess`] require ([`Self::mapped_pages`] serves the System
/// Information memory figure). Mapping and unmapping stay behind
/// [`AddressSpace`]'s own accounted [`AddressSpace::map`] /
/// [`AddressSpace::unmap`] (no widening of the
/// interface to "make access easier").
pub trait UserAddressSpace {
    /// Translate `page` to its backing `(frame, flags)`, or `None` when
    /// the page is not currently mapped.
    ///
    /// Mirrors [`AddressSpace::translate`] exactly; the blanket impl
    /// forwards to it so there is one translation definition, not two.
    fn translate(&self, page: Page) -> Option<(Frame, MapFlags)>;

    /// Number of pages currently mapped in this space — image, stack, and
    /// every anonymous region alike.
    ///
    /// A read-only observation for the System Information process feed
    /// (`mem_bytes = mapped_pages * PAGE_SIZE`); mirrors
    /// [`AddressSpace::mapped_pages`] so there is one counting
    /// definition, not two.
    fn mapped_pages(&self) -> usize;

    /// Apply a **single-page** mapping delta to a stored snapshot: record
    /// `page → mapping` (`Some` on a fresh backing, `None` on an unmap),
    /// returning `true` if the snapshot could absorb the delta in place.
    ///
    /// This is the one narrow write the kernel's demand-fault resolver needs
    /// and it is **not** a copy-path operation: the [`crate::uaccess`] page
    /// walk calls only [`Self::translate`] / [`Self::mapped_pages`], never
    /// this, so a caller can still never mutate its own mappings through the
    /// copy path. Demand-faulting a large mapping backs a few pages a fault;
    /// without this the resolver would re-freeze the *entire* address space
    /// per fault, turning an N-page touch into O(N²) work (a multi-megabyte
    /// buffer then costs tens of seconds under emulation). A snapshot that
    /// cannot absorb an in-place delta — the default, or a frozen one with no
    /// memory to record a page — returns `false`, and the resolver falls back
    /// to a full re-freeze, so the fast path is an optimisation, never a
    /// correctness dependency.
    fn apply_page_delta(&mut self, page: Page, mapping: Option<(Frame, MapFlags)>) -> bool {
        let _ = (page, mapping);
        false
    }
}

impl<P: PageTable> UserAddressSpace for AddressSpace<P> {
    fn translate(&self, page: Page) -> Option<(Frame, MapFlags)> {
        AddressSpace::translate(self, page)
    }

    fn mapped_pages(&self) -> usize {
        AddressSpace::mapped_pages(self)
    }
}

// ---------------------------------------------------------------------------
// Host test double.
// ---------------------------------------------------------------------------

/// A pure-software page table used only in unit and integration tests.
///
/// It tracks `vaddr → (paddr, `[`PageFlags`]`)` entries in an
/// [`OrderedMap`], implementing the Arch HAL
/// [`tairix_arch_api::mmu::AddressSpace`] + [`TlbShootdown`] surface in
/// pure software. No CPU page-table writes happen. The point is to
/// exercise every code path in [`AddressSpace`] on host hardware
/// (all algorithms that do not need hardware must be
/// host-tested).
///
/// Visible to downstream crates only behind the `host-tests` cargo
/// feature so production kernel builds never link the test double.
#[cfg(any(test, feature = "host-tests"))]
#[derive(Debug, Default)]
pub struct HostPageTable {
    entries: OrderedMap<u64, (u64, PageFlags)>,
    /// The referenced (accessed) bit each live leaf carries, modelling a
    /// hardware access flag in pure software so the cold-page scanner
    /// (`crate::coldscan`) is host-testable. `true` = touched since the
    /// last [`HalAddressSpace::test_and_clear_accessed`]. A fresh mapping
    /// starts untouched; a test simulates a CPU access with
    /// [`Self::mark_accessed`].
    accessed: OrderedMap<u64, bool>,
    /// Counts how many times [`TlbShootdown::flush_page`] has been
    /// called, so tests can assert the TLB-flush discipline is correct.
    pub(crate) flush_count: usize,
    /// How many times [`TlbShootdown::publish_mappings`] has been.
    pub(crate) publish_count: usize,
    /// Refuse every map, as a port does once its table frames have run out.
    pub(crate) exhausted: bool,
}

#[cfg(any(test, feature = "host-tests"))]
impl HostPageTable {
    /// Construct an empty host page table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: OrderedMap::new(),
            accessed: OrderedMap::new(),
            flush_count: 0,
            publish_count: 0,
            exhausted: false,
        }
    }

    /// Simulate a CPU touching the leaf mapping `vaddr`, setting its
    /// modelled referenced bit exactly as hardware (or the software
    /// access-flag-fault path) would on a real port. A no-op if `vaddr`
    /// has no live leaf.
    pub fn mark_accessed(&mut self, vaddr: u64) {
        if let Some(bit) = self.accessed.get_mut(&vaddr) {
            *bit = true;
        }
    }
}

#[cfg(any(test, feature = "host-tests"))]
impl HalAddressSpace for HostPageTable {
    fn map_page(&mut self, vaddr: u64, paddr: u64, flags: PageFlags) -> Result<(), MapError> {
        if vaddr & (PAGE_SIZE as u64 - 1) != 0 || paddr & (PAGE_SIZE as u64 - 1) != 0 {
            return Err(MapError::Misaligned);
        }
        // TAIRiX's default leaf policy is W^X: a
        // simultaneous write+exec leaf is refused, mirroring what a real
        // port does at the HAL boundary.
        if flags.is_write_exec() {
            return Err(MapError::InvalidFlags);
        }
        if self.entries.contains_key(&vaddr) {
            return Err(MapError::AlreadyMapped);
        }
        if self.exhausted {
            return Err(MapError::PoolExhausted);
        }
        self.entries
            .try_insert(vaddr, (paddr, flags))
            .map_err(|_| MapError::PoolExhausted)?;
        // A fresh mapping has not been referenced yet; a test drives the
        // referenced bit explicitly through `mark_accessed`.
        if self.accessed.try_insert(vaddr, false).is_err() {
            self.entries.remove(&vaddr);
            return Err(MapError::PoolExhausted);
        }
        Ok(())
    }

    fn translate(&self, vaddr: u64) -> Option<(u64, PageFlags)> {
        self.entries.get(&vaddr).copied()
    }

    fn unmap(&mut self, vaddr: u64) -> Result<u64, MapError> {
        if vaddr & (PAGE_SIZE as u64 - 1) != 0 {
            return Err(MapError::Misaligned);
        }
        let (paddr, _) = self.entries.remove(&vaddr).ok_or(MapError::NotMapped)?;
        self.accessed.remove(&vaddr);
        Ok(paddr)
    }

    fn root_phys(&self) -> u64 {
        // The double has no real root table; a non-zero sentinel keeps
        // it honouring the `root_phys` contract (non-null once built).
        PAGE_SIZE as u64
    }

    fn access_tracking(&self) -> AccessTracking {
        // The double models a per-leaf referenced bit in software, so the
        // cold-page scanner can be exercised on host hardware.
        AccessTracking::Supported
    }

    fn test_and_clear_accessed(&mut self, vaddr: u64) -> Result<bool, MapError> {
        if vaddr & (PAGE_SIZE as u64 - 1) != 0 {
            return Err(MapError::Misaligned);
        }
        let bit = self.accessed.get_mut(&vaddr).ok_or(MapError::NotMapped)?;
        let was = *bit;
        *bit = false;
        // Clearing the referenced bit requires invalidating the leaf's TLB
        // entry on a real port so the next access re-sets it; the double
        // models that by charging a flush.
        self.flush_count += 1;
        Ok(was)
    }

    unsafe fn activate(&self) {
        // The host double never activates a translation regime; the
        // façade only ever calls map/translate/unmap on it.
    }
}

#[cfg(any(test, feature = "host-tests"))]
impl TlbShootdown for HostPageTable {
    fn flush_page(&mut self, _vaddr: u64) {
        self.flush_count += 1;
    }

    fn flush_range(&mut self, _start_vaddr: u64, page_count: usize) {
        if page_count != 0 {
            self.flush_count += 1;
        }
    }

    fn publish_mappings(&mut self, _start_vaddr: u64, page_count: usize) {
        if page_count != 0 {
            self.publish_count += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn p(n: u64) -> Page {
        Page::from_addr(VirtAddr::new(n * PAGE_SIZE as u64)).unwrap()
    }

    #[test]
    fn unmapping_the_lowest_page_drains_in_order_and_survives_a_refused_unmap() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(3), Frame(30), MapFlags::READ).unwrap();
        s.map(p(1), Frame(10), MapFlags::READ).unwrap();
        s.map(p(2), Frame(20), MapFlags::READ).unwrap();
        s.table.entries.remove(&p(2).start().as_u64());
        assert_eq!(s.unmap_lowest(), Some((p(1), Ok(Frame(10)))));
        assert_eq!(
            s.unmap_lowest(),
            Some((p(2), Err(PageTableError::NotMapped))),
            "a refused unmap still leaves the record"
        );
        assert_eq!(s.unmap_lowest(), Some((p(3), Ok(Frame(30)))));
        assert_eq!(s.unmap_lowest(), None);
        assert_eq!(s.mapped_pages(), 0);
    }

    #[test]
    fn clearing_an_inactive_space_flushes_nothing() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(2), Frame(20), MapFlags::READ).unwrap();
        s.map(p(1), Frame(10), MapFlags::READ).unwrap();
        let flushes = s.table.flush_count;
        // SAFETY: the host double is active on no CPU.
        unsafe {
            assert_eq!(s.clear_lowest(), Some((p(1), Ok(Frame(10)))));
            assert_eq!(s.clear_lowest(), Some((p(2), Ok(Frame(20)))));
            assert_eq!(s.clear_lowest(), None);
        }
        assert_eq!(s.table.flush_count, flushes);
        assert!(s.translate(p(1)).is_none() && s.translate(p(2)).is_none());
        assert_eq!(s.mapped_pages(), 0);
    }

    #[test]
    fn page_rejects_misaligned() {
        assert!(matches!(
            Page::from_addr(VirtAddr::new(0x1234)),
            Err(PageTableError::Misaligned)
        ));
    }

    #[test]
    fn map_then_translate_round_trip() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(7), MapFlags::READ | MapFlags::WRITE)
            .unwrap();
        let (f, fl) = s.translate(p(1)).unwrap();
        assert_eq!(f, Frame(7));
        assert!(fl.contains(MapFlags::READ));
        assert!(fl.contains(MapFlags::WRITE));
        assert!(!fl.contains(MapFlags::EXEC));
    }

    #[test]
    fn the_pages_mapped_below_one_are_counted_as_far_as_asked() {
        let mut s = AddressSpace::new(HostPageTable::new());
        for page in [0, 1, 3, 4, 5, 9] {
            s.map(p(page), Frame(7), MapFlags::READ).unwrap();
        }
        assert_eq!(s.mapped_below(p(6), 16), 5, "past the gap");
        assert_eq!(s.mapped_below(p(6), 2), 2, "no further than asked");
        assert_eq!(s.mapped_below(p(5), 2), 2, "nor the page itself");
        assert_eq!(s.mapped_below(p(9), 3), 0);
        assert_eq!(s.mapped_below(p(0), 16), 0);
        s.unmap(p(4)).unwrap();
        assert_eq!(s.mapped_below(p(6), 16), 4);
    }

    #[test]
    fn contiguous_map_publishes_once_for_the_whole_range() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map_contiguous(p(4), Frame(20), 3, MapFlags::READ | MapFlags::WRITE)
            .unwrap();

        assert_eq!(s.translate(p(4)).map(|entry| entry.0), Some(Frame(20)));
        assert_eq!(s.translate(p(5)).map(|entry| entry.0), Some(Frame(21)));
        assert_eq!(s.translate(p(6)).map(|entry| entry.0), Some(Frame(22)));
        assert_eq!(s.mapped_pages(), 3);
        assert_eq!((s.table.publish_count, s.table.flush_count), (1, 0));
    }

    #[test]
    fn contiguous_map_rejects_a_live_destination_without_partial_changes() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(5), Frame(50), MapFlags::READ).unwrap();

        assert_eq!(
            s.map_contiguous(p(4), Frame(20), 3, MapFlags::READ),
            Err(PageTableError::AlreadyMapped)
        );
        assert!(s.translate(p(4)).is_none());
        assert_eq!(s.translate(p(5)).map(|entry| entry.0), Some(Frame(50)));
        assert!(s.translate(p(6)).is_none());
        assert_eq!(s.mapped_pages(), 1);
        assert_eq!((s.table.publish_count, s.table.flush_count), (1, 0));
    }

    #[test]
    fn empty_contiguous_map_is_a_noop() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map_contiguous(p(4), Frame(20), 0, MapFlags::READ)
            .unwrap();
        assert_eq!(s.mapped_pages(), 0);
        assert_eq!((s.table.publish_count, s.table.flush_count), (0, 0));
    }

    #[test]
    fn double_map_rejected() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(7), MapFlags::READ).unwrap();
        let e = s.map(p(1), Frame(8), MapFlags::READ).unwrap_err();
        assert!(matches!(e, PageTableError::AlreadyMapped));
        assert_eq!(s.translate(p(1)), Some((Frame(7), MapFlags::READ)));
        assert_eq!(s.mapped_pages(), 1);
    }

    #[test]
    fn unmap_returns_frame() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(2), Frame(11), MapFlags::READ).unwrap();
        let f = s.unmap(p(2)).unwrap();
        assert_eq!(f, Frame(11));
        assert!(s.translate(p(2)).is_none());
    }

    #[test]
    fn unmap_not_mapped() {
        let mut s = AddressSpace::new(HostPageTable::new());
        assert!(matches!(s.unmap(p(5)), Err(PageTableError::NotMapped)));
    }

    #[test]
    fn wxor_x_enforced_by_host_double() {
        let mut s = AddressSpace::new(HostPageTable::new());
        let e = s
            .map(p(0), Frame(0), MapFlags::WRITE | MapFlags::EXEC)
            .unwrap_err();
        assert!(matches!(e, PageTableError::InvalidFlags));
    }

    /// Mapping a page flushes nothing, and unmapping it flushes it.
    ///
    /// Regression: every page a program first touched was flushed as it was mapped,
    /// which on aarch64 is a broadcast every CPU has to answer.
    #[test]
    fn a_map_publishes_and_an_unmap_flushes() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(3), Frame(3), MapFlags::READ).unwrap();
        assert_eq!((s.table.publish_count, s.table.flush_count), (1, 0));
        s.unmap(p(3)).unwrap();
        assert_eq!((s.table.publish_count, s.table.flush_count), (1, 1));
        assert!(s
            .map(p(3), Frame(3), MapFlags::WRITE | MapFlags::EXEC)
            .is_err());
        assert_eq!((s.table.publish_count, s.table.flush_count), (1, 1));
    }

    #[test]
    fn mapped_pages_accounting() {
        let mut s = AddressSpace::new(HostPageTable::new());
        assert_eq!(s.mapped_pages(), 0);
        s.map(p(0), Frame(0), MapFlags::READ).unwrap();
        s.map(p(1), Frame(1), MapFlags::READ).unwrap();
        assert_eq!(s.mapped_pages(), 2);
        s.unmap(p(0)).unwrap();
        assert_eq!(s.mapped_pages(), 1);
    }

    #[test]
    fn freeze_snapshots_live_mappings_and_flags() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(9), MapFlags::READ | MapFlags::USER)
            .unwrap();
        s.map(
            p(4),
            Frame(12),
            MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        )
        .unwrap();
        let frozen = s.freeze().unwrap();

        // Every mapped page resolves through the snapshot exactly as it
        // does through the source space.
        let (frame, flags) = frozen.translate(p(1)).expect("page 1 frozen");
        assert_eq!(frame, Frame(9));
        assert!(flags.contains(MapFlags::READ));
        assert!(flags.contains(MapFlags::USER));
        assert!(!flags.contains(MapFlags::WRITE));

        let (frame, flags) = frozen.translate(p(4)).expect("page 4 frozen");
        assert_eq!(frame, Frame(12));
        assert!(flags.contains(MapFlags::WRITE));

        // An unmapped page is absent from the snapshot.
        assert!(frozen.translate(p(2)).is_none());
    }

    #[test]
    fn freeze_is_a_point_in_time_snapshot() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(9), MapFlags::READ | MapFlags::USER)
            .unwrap();
        let frozen = s.freeze().unwrap();
        // Mutating the source after freezing does not change the snapshot.
        s.unmap(p(1)).unwrap();
        s.map(p(7), Frame(70), MapFlags::READ | MapFlags::USER)
            .unwrap();
        assert!(frozen.translate(p(1)).is_some());
        assert!(frozen.translate(p(7)).is_none());
    }

    #[test]
    fn freeze_of_empty_space_resolves_nothing() {
        let s = AddressSpace::new(HostPageTable::new());
        let frozen = s.freeze().unwrap();
        assert!(frozen.translate(p(0)).is_none());
    }

    #[test]
    fn apply_page_delta_updates_the_frozen_snapshot_in_place() {
        // The demand-fault resolver's fast path: after a fault backs one
        // page, the snapshot is updated with that single page instead of
        // being re-frozen from scratch (which would be O(N²) over a large
        // mapping). The result must be identical to a full re-freeze.
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(9), MapFlags::READ | MapFlags::USER)
            .unwrap();
        let mut frozen = s.freeze().unwrap();
        assert!(frozen.translate(p(4)).is_none());

        // Back a new page in the source, then apply just its delta.
        s.map(
            p(4),
            Frame(12),
            MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        )
        .unwrap();
        assert!(frozen.apply_page_delta(p(4), s.translate(p(4))));
        let (frame, flags) = frozen.translate(p(4)).expect("delta page resolves");
        assert_eq!(frame, Frame(12));
        assert!(flags.contains(MapFlags::WRITE));
        // The incremental snapshot equals a full re-freeze of the source.
        let full = s.freeze().unwrap();
        assert_eq!(frozen.mapped_pages(), full.mapped_pages());
        assert_eq!(frozen.translate(p(1)), full.translate(p(1)));

        // A `None` delta removes the page (the unmap case).
        assert!(frozen.apply_page_delta(p(1), None));
        assert!(frozen.translate(p(1)).is_none());
    }

    #[test]
    fn apply_page_delta_defaults_to_false_on_a_non_snapshot_space() {
        // A live `AddressSpace` is never registry-stored, so it keeps the
        // trait's default no-op delta: the resolver then falls back to a full
        // re-freeze rather than silently dropping the update.
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(1), Frame(9), MapFlags::READ | MapFlags::USER)
            .unwrap();
        let erased: &mut dyn UserAddressSpace = &mut s;
        assert!(!erased.apply_page_delta(p(2), Some((Frame(2), MapFlags::READ))));
    }

    /// A `FrozenAddressSpace` is `Send + Sync` (it owns only POD), so it can
    /// be stored behind the kernel-wide registry's lock — the property the
    /// live arch `AddressSpace` lacks.
    #[test]
    fn frozen_address_space_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<FrozenAddressSpace>();
    }

    #[test]
    fn map_flags_bit_ops_compose() {
        let f = MapFlags::READ | MapFlags::WRITE | MapFlags::USER;
        assert!(f.contains(MapFlags::READ));
        assert!(f.contains(MapFlags::USER));
        assert!(!f.contains(MapFlags::EXEC));
        let masked = f & MapFlags::WRITE;
        assert_eq!(masked.bits(), MapFlags::WRITE.bits());
    }

    #[test]
    fn allocerror_converts_into_pagetableerror() {
        let e: PageTableError = AllocError::OutOfMemory.into();
        assert!(matches!(
            e,
            PageTableError::AllocFailed(AllocError::OutOfMemory)
        ));
    }

    #[test]
    fn virt_addr_alignment_helper() {
        assert!(VirtAddr::new(0).is_page_aligned());
        assert!(VirtAddr::new(PAGE_SIZE as u64).is_page_aligned());
        assert!(!VirtAddr::new(1).is_page_aligned());
    }

    #[test]
    fn user_address_space_trait_object_forwards_translate() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.map(p(4), Frame(9), MapFlags::READ | MapFlags::USER)
            .unwrap();
        // Erase the concrete `HostPageTable` backend: the registry that
        // composes this increment stores `dyn UserAddressSpace`.
        let erased: &dyn UserAddressSpace = &s;
        let (f, fl) = erased.translate(p(4)).expect("mapped page resolves");
        assert_eq!(f, Frame(9));
        assert!(fl.contains(MapFlags::READ));
        assert!(fl.contains(MapFlags::USER));
        assert!(erased.translate(p(5)).is_none());
    }

    #[test]
    fn a_mapping_refused_for_want_of_memory_maps_nothing() {
        let mut s = AddressSpace::new(HostPageTable::new());
        let flags = MapFlags::READ | MapFlags::USER;
        assert_eq!(
            tairix_fuzzseed::meter::refusing_above(0, || s.map(p(1), Frame(9), flags)),
            Err(PageTableError::AllocFailed(AllocError::OutOfMemory))
        );
        assert_eq!(s.mapped_pages(), 0);
        assert!(!s.is_mapped(p(1)));
        assert!(s.translate(p(1)).is_none());
        s.map(p(1), Frame(9), flags).expect("the retry maps it");
        assert_eq!(s.translate(p(1)).map(|(frame, _)| frame), Some(Frame(9)));
    }

    /// A contiguous map refused at any of its allocations — a page's record or
    /// the page table — removes every page it had installed.
    #[test]
    fn a_contiguous_map_refused_part_way_leaves_nothing_mapped() {
        let mut s = AddressSpace::new(HostPageTable::new());
        let flags = MapFlags::READ | MapFlags::USER;
        for granted in 0..64 {
            let mapped = tairix_fuzzseed::meter::refusing_after(granted, || {
                s.map_contiguous(p(16), Frame(64), 40, flags)
            });
            if mapped.is_ok() {
                assert!(granted > 0, "the map needed the allocator");
                assert_eq!(s.mapped_pages(), 40);
                return;
            }
            assert_eq!(
                mapped,
                Err(PageTableError::AllocFailed(AllocError::OutOfMemory))
            );
            assert_eq!(s.mapped_pages(), 0, "refused after {granted} grants");
            assert!(s.translate(p(16)).is_none());
        }
        panic!("the map never went through");
    }

    /// A run the table refuses part-way is discarded on every CPU running the
    /// space, not only the one mapping it. Regression: a sibling thread on
    /// another kept writing through what it had cached, into frames their owner
    /// had since given to someone else.
    #[test]
    fn a_contiguous_map_undone_is_discarded_on_every_cpu() {
        let mut s = AddressSpace::new(HostPageTable::new());
        s.attach_tlb(crate::test_fixture::running_elsewhere());
        let flags = MapFlags::READ | MapFlags::WRITE | MapFlags::USER;
        // A leaf the table holds and this layer has no record of.
        let taken = p(19).start().as_u64();
        s.table
            .map_page(taken, Frame(9).start().as_u64(), to_page_flags(flags))
            .unwrap();
        assert_eq!(
            s.map_contiguous(p(16), Frame(64), 8, flags),
            Err(PageTableError::AlreadyMapped)
        );
        let undone = (p(16).start().as_u64(), 3);
        assert_eq!(crate::test_fixture::shot_down(), [undone]);
        assert_eq!(s.mapped_pages(), 0);
    }

    #[test]
    fn a_page_refused_its_record_is_not_mapped() {
        let mut s = AddressSpace::new(HostPageTable::new());
        assert_eq!(
            tairix_fuzzseed::meter::refusing_above(0, || s.map(p(4), Frame(20), MapFlags::READ)),
            Err(PageTableError::AllocFailed(AllocError::OutOfMemory))
        );
        assert!(s.translate(p(4)).is_none());
        assert_eq!((s.mapped_pages(), s.table.publish_count), (0, 0));
    }

    /// What a compression the tier refuses rests on: its page goes back
    /// however short of memory the machine is.
    #[test]
    fn a_page_taken_out_goes_back_with_nothing_allocated() {
        let mut s = AddressSpace::new(HostPageTable::new());
        // Each alone in its nodes, the last what the tree is tall for.
        let pages = [p(5), p(70_000), p(1 << 35)];
        for (page, frame) in pages.into_iter().zip(1..) {
            s.map(page, Frame(frame), MapFlags::READ).unwrap();
        }
        for page in pages {
            s.unmap(page).unwrap();
        }
        assert_eq!(s.mapped_pages(), 0);
        tairix_fuzzseed::meter::refusing_above(0, || {
            for (page, frame) in pages.into_iter().zip(1..) {
                assert_eq!(s.map(page, Frame(frame), MapFlags::READ), Ok(()));
            }
        });
        assert!(s.live_pages().eq(pages));
    }

    /// The word a snapshot holds a page as loses nothing of it.
    #[test]
    fn a_page_s_frame_and_flags_come_back_from_their_one_word() {
        let highest = Frame::containing(PhysAddr::new(u64::MAX));
        for frame in [Frame(0), Frame(1), Frame(0x12_3456), highest] {
            for bits in 0..=u8::MAX {
                let mapping = (frame, MapFlags(bits));
                assert_eq!(Mapped::new(frame, MapFlags(bits)).mapping(), mapping);
            }
        }
    }

    #[test]
    fn a_freeze_or_a_delta_with_no_memory_is_refused_and_a_removal_is_not() {
        let mut s = AddressSpace::new(HostPageTable::new());
        let flags = MapFlags::READ | MapFlags::USER;
        s.map(p(1), Frame(9), flags).unwrap();
        assert_eq!(
            tairix_fuzzseed::meter::refusing_above(0, || s.freeze().err()),
            Some(AllocError::OutOfMemory)
        );
        let mut frozen = AddressSpace::new(HostPageTable::new()).freeze().unwrap();
        let mapping = Some((Frame(9), flags));
        assert!(!tairix_fuzzseed::meter::refusing_above(0, || {
            frozen.apply_page_delta(p(1), mapping)
        }));
        assert!(frozen.translate(p(1)).is_none());
        assert!(frozen.apply_page_delta(p(1), mapping));
        assert!(tairix_fuzzseed::meter::refusing_above(0, || {
            frozen.apply_page_delta(p(1), None)
        }));
        assert!(frozen.translate(p(1)).is_none());
    }
}
