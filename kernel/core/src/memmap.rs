//! The kernel-side anonymous-memory seam the `mem_map` (`abi-v1` number
//! 14) and `mem_unmap` (number 15) syscalls use (`plans/SPAWN.md` SP5).
//!
//! [`MemMap`] is the one object-safe boundary between the arch-neutral
//! syscall handler in `kernel/core` and the architecture-specific producer
//! in `kernel/mem` that mutates a *live* user address space — mapping fresh
//! zeroed frames into it and unmapping them with the necessary TLB
//! shootdown. Naming a port's concrete page table and direct physical map is
//! irreducibly architecture-specific, so — like
//! the [`ArchImageBuilder`](crate::spawn::ArchImageBuilder) producer — the concrete
//! implementation is installed at boot through a `with_*` builder and the
//! handler reaches it through this trait.
//!
//! Until a producer is installed the handler holds [`NULL_MEM_MAP`], which
//! fails closed with [`Errno::NotImplemented`]. A build
//! whose `kernel/mem` live-mapping producer is not yet wired (the state
//! before `plans/SPAWN.md` `SP5b` lands a real producer) therefore announces
//! an intentionally inert interface rather than pretending a mapping
//! succeeded — exactly as [`NULL_CONSOLE`](crate::console::NULL_CONSOLE) and
//! [`NULL_ARCH_IMAGE_BUILDER`](crate::spawn::NULL_ARCH_IMAGE_BUILDER) do for their
//! syscalls.

use tairix_abi::{Errno, MapFlags};
use tairix_kernel_mem::{Retire, PAGE_SIZE};

/// The kernel-side producer of anonymous user memory.
///
/// Implemented by the architecture-port-installed producer that maps fresh
/// zeroed frames into, and unmaps them from, the **caller's own**
/// hardware-isolated address space (no global user heap, no
/// cross-process mapping). The trait is deliberately minimal — the two
/// already-validated user-facing operations — so `kernel/core` stays free of
/// any page-table knowledge and the syscall handler owns
/// the capability and argument validation, never the producer.
///
/// Implementations must be [`Sync`]: the single installed producer is shared
/// by the per-CPU syscall handlers, exactly like the console device and the
/// spawn producer.
pub trait MemMap: Sync {
    /// Reserve `len` bytes (rounded up to whole pages) of anonymous `RW`
    /// address space in the caller's own space, returning the base address
    /// of the reserved region. **No frame is committed and no page-table
    /// entry is made**: the region costs nothing until a fault lands in it
    /// and the anonymous fault path (`resolve_anon_fault`) backs that one
    /// page with a fresh zeroed `RW` frame.
    ///
    /// This is the demand-paged sibling of [`MemMap::map`]: `mem_map`
    /// reserves so a large mapping never zeroes and commits thousands of
    /// pages in one non-preemptible syscall (the lock-up this replaces);
    /// the pages fault in one at a time, bounding per-fault kernel work to
    /// a single page. When `flags` contains [`MapFlags::FIXED`] the
    /// reservation is at exactly `addr_hint` or fails closed; otherwise
    /// `addr_hint` is advisory and `0` means "producer chooses".
    ///
    /// # Errors
    ///
    /// Returns [`Errno::OutOfMemory`] when the caller's anonymous window
    /// cannot hold the reservation (deterministic, fail-closed refusal).
    /// The default producer ([`NullMemMap`]) returns
    /// [`Errno::NotImplemented`] to mark an inert interface.
    fn reserve(&self, len: usize, flags: MapFlags, addr_hint: u64) -> Result<u64, Errno>;

    /// Reserve physical headroom for `pages` demand-paged anonymous pages
    /// whose *address space is already reserved* — the stack-growth case,
    /// where the growth room was carved at spawn and only the no-overcommit
    /// commitment is taken here, immediately before the pages are backed by
    /// [`MemMap::map`]. This is the commitment half of [`MemMap::reserve`]
    /// with no address-space placement, so the no-overcommit refusal for a
    /// stack that cannot grow surfaces here as a `Result` rather than as a
    /// fault-time kill.
    ///
    /// # Errors
    ///
    /// Returns [`Errno::OutOfMemory`] when the commitment cannot be admitted
    /// without overcommitting. The default producer ([`NullMemMap`]) returns
    /// [`Errno::NotImplemented`].
    fn commit(&self, pages: u64) -> Result<(), Errno>;

    /// Give back what [`MemMap::commit`] took for `pages` pages that were not
    /// mapped after all.
    fn uncommit(&self, pages: u64);

    /// Grow a stack down onto the `pages` pages from `base`, highest first,
    /// telling `backed` of each as it becomes resident, so a mark of how far
    /// the stack reaches never passes the memory beneath it.
    ///
    /// Headroom is taken for all of them before any is mapped, so a stack
    /// that cannot grow is refused whole. What no page used goes back: that
    /// of one another resolution backed first, and of all past a refusal.
    ///
    /// # Errors
    ///
    /// The refusal of [`MemMap::commit`] or [`MemMap::map`]; the pages
    /// `backed` was told of stay resident.
    fn grow_down(&self, base: u64, pages: u64, backed: &mut dyn FnMut(u64)) -> Result<(), Errno> {
        self.commit(pages)?;
        let mut unused = pages;
        let grown = (0..pages).rev().try_for_each(|index| {
            let page = base + index * PAGE_SIZE as u64;
            match self.map(PAGE_SIZE, MapFlags::FIXED, page) {
                Ok(_) => unused -= 1,
                // Already resident, whoever backed it.
                Err(Errno::AlreadyExists) => {}
                Err(refused) => return Err(refused),
            }
            backed(page);
            Ok(())
        });
        if unused > 0 {
            self.uncommit(unused);
        }
        grown
    }

    /// Map `len` bytes (rounded up to whole pages) of fresh anonymous `RW`
    /// memory into the caller's own address space, returning the base
    /// address of the new region.
    ///
    /// The dispatcher and handler have already validated that `len` is
    /// non-zero, that `flags` carries no reserved bit, and the capability
    /// posture (`mem_map` is unprivileged). The
    /// implementation zeroes the pages before the mapping is visible and
    /// never makes the region executable (W^X). When
    /// `flags` contains [`MapFlags::FIXED`] it maps at exactly `addr_hint`
    /// or fails closed; otherwise `addr_hint` is advisory and `0` means
    /// "producer chooses".
    ///
    /// # Errors
    ///
    /// Returns [`Errno::OutOfMemory`] when no backing frame (or page-table
    /// frame) is available — deterministic OOM, never a panic — and
    /// [`Errno::AlreadyExists`] when a page of it is already resident, as one
    /// another fault backed first is. The default producer ([`NullMemMap`])
    /// returns [`Errno::NotImplemented`] to mark an inert interface.
    fn map(&self, len: usize, flags: MapFlags, addr_hint: u64) -> Result<u64, Errno>;

    /// Back the one reserved page at `page_va` as [`MemMap::map`] does, but
    /// only if `holds` — asked under the lock of the caller's own space —
    /// answers that the caller still holds it. A release takes its range out
    /// of the holding before it takes that lock to release a page, so none can
    /// slip between the answer and the mapping and leave a page mapped that no
    /// record holds.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when `holds` answers no; otherwise as
    /// [`MemMap::map`].
    fn map_held(&self, page_va: u64, holds: &dyn Fn() -> bool) -> Result<(), Errno>;

    /// Release the region of `len` bytes based at `base` previously reserved
    /// by [`MemMap::reserve`] from the caller's own address space.
    ///
    /// A demand-paged region is **sparsely resident** — only the pages that
    /// actually faulted in hold frames — so the release tolerates unbacked
    /// pages in the range, tearing down and zeroing (secret hygiene) only
    /// the frames that are present, each once `retire` no longer reaches it.
    /// It fails closed when `(base, len)` does not name a region the caller
    /// reserved.
    ///
    /// # Errors
    ///
    /// Returns a stable [`Errno`] when the range cannot be unmapped. The
    /// default producer ([`NullMemMap`]) returns [`Errno::NotImplemented`].
    fn unmap(&self, base: u64, len: usize, retire: &mut dyn Retire) -> Result<(), Errno>;
}

/// The anonymous-memory producer installed before any real one exists.
///
/// Every operation fails closed with [`Errno::NotImplemented`] — the
/// fail-closed default require, so a `mem_map` or
/// `mem_unmap` issued before the boot path installs the `kernel/mem`
/// producer (the state before `plans/SPAWN.md` `SP5b`) announces an inert
/// interface rather than pretending a region was mapped or freed.
#[derive(Debug, Default, Copy, Clone)]
pub struct NullMemMap;

impl MemMap for NullMemMap {
    fn reserve(&self, _len: usize, _flags: MapFlags, _addr_hint: u64) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn commit(&self, _pages: u64) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn uncommit(&self, _pages: u64) {}

    fn map(&self, _len: usize, _flags: MapFlags, _addr_hint: u64) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn map_held(&self, _page_va: u64, _holds: &dyn Fn() -> bool) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn unmap(&self, _base: u64, _len: usize, _retire: &mut dyn Retire) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullMemMap`] instance the syscall handler defaults to.
///
/// `KernelSyscallHandlers::new` points its `mem_map` borrow here so the
/// field is always valid without an `Option` branch on the hot path; the
/// boot path replaces it with the real producer through
/// `KernelSyscallHandlers::with_mem_map` once `plans/SPAWN.md` `SP5b` lands.
pub static NULL_MEM_MAP: NullMemMap = NullMemMap;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_mem_map_map_fails_closed() {
        assert_eq!(
            NULL_MEM_MAP.map(0x1000, MapFlags::empty(), 0),
            Err(Errno::NotImplemented)
        );
        // Even a FIXED request with a hint announces the inert interface
        // rather than pretending a placement succeeded.
        assert_eq!(
            NullMemMap.map(0x1000, MapFlags::FIXED, 0x10_0000),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn null_mem_map_reserve_fails_closed() {
        assert_eq!(
            NULL_MEM_MAP.reserve(0x1000, MapFlags::empty(), 0),
            Err(Errno::NotImplemented)
        );
        assert_eq!(
            NullMemMap.reserve(0x1000, MapFlags::FIXED, 0x10_0000),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn null_mem_map_unmap_fails_closed() {
        assert_eq!(
            NULL_MEM_MAP.unmap(0x10_0000, 0x1000, &mut tairix_kernel_mem::Unpublished),
            Err(Errno::NotImplemented)
        );
    }
}
