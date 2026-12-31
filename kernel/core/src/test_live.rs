//! The shared recording [`LiveUserSpace`] double, for the host tests that
//! route through a live space without a real page table.

extern crate std;
use std::vec::Vec;

use alloc::sync::Arc;

use tairix_kernel_mem::{
    AddressSpace, AnonError, DmaCustodian, DmaMapping, FrameAllocator, FrozenAddressSpace,
    HostPageTable, LiveSpaceError, LiveUserSpace, Retire, SharedMemory, TlbContext, PAGE_SIZE,
};

/// A recording [`LiveUserSpace`] double: it logs each call and returns a
/// configurable result, so the producer's routing + error fold are
/// exercised without a real page table (the real [`LiveUserSpace`] is
/// covered in `kernel/mem`). `&mut self` methods mean plain fields
/// suffice — no interior mutability — so it stays `Send`.
#[derive(Default)]
pub(crate) struct FakeLive {
    pub(crate) anon_maps: Vec<(u64, u64)>,
    /// Each page a first touch was backed from, and how many it could have been.
    pub(crate) anon_backed: Vec<(u64, u64)>,
    pub(crate) anon_placed: Vec<u64>,
    pub(crate) anon_reserves: Vec<u64>,
    pub(crate) anon_commits: Vec<u64>,
    pub(crate) anon_reserves_at: Vec<(u64, u64)>,
    pub(crate) anon_unmaps: Vec<(u64, u64)>,
    pub(crate) device_maps: Vec<(u64, usize)>,
    pub(crate) writeback_maps: Vec<(u64, usize)>,
    pub(crate) write_combining_maps: Vec<(u64, usize)>,
    pub(crate) window_unmaps: Vec<u64>,
    pub(crate) dma_allocs: Vec<(usize, u64, u32, u64)>,
    pub(crate) dma_frees: Vec<u64>,
    pub(crate) file_reserves: Vec<u64>,
    pub(crate) file_page_maps: Vec<(u64, usize)>,
    pub(crate) file_releases: Vec<(u64, u64)>,
    pub(crate) next: Option<LiveSpaceError>,
    /// The machine what it maps is promised from, refused as the real space's
    /// is; one that names none is never short.
    pub(crate) machine: Option<&'static FrameAllocator>,
    /// Its device windows, held and reset as the real space's are.
    pub(crate) windows: Windows,
}

/// Where a [`FakeLive`]'s device windows stand.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Windows {
    #[default]
    Open,
    /// Held until a reset of their device answers.
    Held,
    /// Their device resets.
    Resetting,
}

impl FakeLive {
    /// Take `pages` for something mapped.
    fn draw(&mut self, pages: u64) -> Result<(), LiveSpaceError> {
        self.next.take().map_or(Ok(()), Err)?;
        self.machine
            .map_or(Ok(()), |frames| frames.commit(pages))
            .map_err(|_| LiveSpaceError::Anon(AnonError::OutOfMemory))
    }

    fn window_result(&mut self, base: u64) -> Result<u64, LiveSpaceError> {
        match self.windows {
            Windows::Open => self.next.take().map_or(Ok(base), Err),
            Windows::Held => Err(LiveSpaceError::Mmio(tairix_kernel_mem::MmioError::Held)),
            Windows::Resetting => Err(LiveSpaceError::Mmio(tairix_kernel_mem::MmioError::Busy)),
        }
    }

    /// Refuse a hold or a reset of its windows while a reset runs, as the
    /// real space does.
    fn windows_idle(&mut self) -> Result<(), LiveSpaceError> {
        self.next.take().map_or(Ok(()), Err)?;
        if self.windows == Windows::Resetting {
            return Err(LiveSpaceError::Mmio(tairix_kernel_mem::MmioError::Busy));
        }
        Ok(())
    }
}

/// A process space over a fresh [`FakeLive`], for a host test that admits a
/// task its process space must go with but never maps through it.
pub(crate) fn fake_process_space() -> Arc<crate::procspace::ProcessSpace> {
    Arc::new(crate::procspace::ProcessSpace::new(
        alloc::boxed::Box::new(FakeLive::default()),
        crate::test_arch::inert_process_resume(),
        &crate::test_arch::NEVER_ENTER_USER,
    ))
}

/// The physical base a DMA carve reports back from the fake, so the
/// producer test can assert the device address flows through unchanged.
pub(crate) const DMA_PHYS: u64 = 0x4001_0000;

/// The base a placed (non-`FIXED`) map reports back from the fake, so the
/// producer test can assert the returned value flows through unchanged.
pub(crate) const PLACED_BASE: u64 = 0xC000_0000;

/// The base a file-region reservation reports back from the fake, so the
/// producer test can assert the returned value flows through unchanged.
pub(crate) const FILE_BASE: u64 = 0xF000_0000;

/// The resident-page count a file-region release reports back from the
/// fake.
pub(crate) const FILE_RESIDENT: u64 = 3;

impl LiveUserSpace for FakeLive {
    fn tlb_context(&self) -> Arc<TlbContext> {
        Arc::new(TlbContext::new(0).expect("an empty set needs no storage"))
    }

    fn map_anonymous(&mut self, base_va: u64, page_count: u64) -> Result<u64, LiveSpaceError> {
        self.anon_maps.push((base_va, page_count));
        self.draw(page_count).map(|()| base_va)
    }

    fn back_anonymous(&mut self, page_va: u64, held: u64) -> Result<u64, LiveSpaceError> {
        self.anon_backed.push((page_va, held));
        self.draw(1).map(|()| 1)
    }

    fn map_anonymous_placed(&mut self, page_count: u64) -> Result<u64, LiveSpaceError> {
        self.anon_placed.push(page_count);
        self.draw(page_count).map(|()| PLACED_BASE)
    }

    fn reserve_anonymous(&mut self, page_count: u64) -> Result<u64, LiveSpaceError> {
        self.anon_reserves.push(page_count);
        self.draw(page_count).map(|()| PLACED_BASE)
    }

    fn reserve_anonymous_growable(&mut self, page_count: u64) -> Result<u64, LiveSpaceError> {
        self.anon_reserves.push(page_count);
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(PLACED_BASE),
        }
    }

    fn commit_anonymous(&mut self, page_count: u64) -> Result<(), LiveSpaceError> {
        self.anon_commits.push(page_count);
        self.draw(page_count)
    }

    fn uncommit_anonymous(&mut self, page_count: u64) {
        if let Some(frames) = self.machine {
            frames.uncommit(page_count);
        }
    }

    fn reserve_anonymous_at(
        &mut self,
        base_va: u64,
        page_count: u64,
    ) -> Result<u64, LiveSpaceError> {
        self.anon_reserves_at.push((base_va, page_count));
        self.draw(page_count).map(|()| base_va)
    }

    fn unmap_anonymous(
        &mut self,
        base_va: u64,
        page_count: u64,
        _retire: &mut dyn Retire,
    ) -> Result<(), LiveSpaceError> {
        self.anon_unmaps.push((base_va, page_count));
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn reserve_file_region(&mut self, page_count: u64) -> Result<u64, LiveSpaceError> {
        self.file_reserves.push(page_count);
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(FILE_BASE),
        }
    }

    fn map_file_page_at(&mut self, va: u64, contents: &[u8]) -> Result<(), LiveSpaceError> {
        self.file_page_maps.push((va, contents.len()));
        self.draw(1)
    }

    fn release_file_region(
        &mut self,
        base_va: u64,
        page_count: u64,
        _retire: &mut dyn Retire,
    ) -> Result<u64, LiveSpaceError> {
        self.file_releases.push((base_va, page_count));
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(FILE_RESIDENT),
        }
    }

    fn map_device_window(&mut self, phys_base: u64, len: usize) -> Result<u64, LiveSpaceError> {
        self.device_maps.push((phys_base, len));
        self.window_result(0x9000_1000)
    }

    fn map_write_combining_window(
        &mut self,
        phys_base: u64,
        len: usize,
    ) -> Result<u64, LiveSpaceError> {
        self.write_combining_maps.push((phys_base, len));
        self.window_result(0x9000_2000)
    }

    fn map_writeback_window(&mut self, phys_base: u64, len: usize) -> Result<u64, LiveSpaceError> {
        self.writeback_maps.push((phys_base, len));
        self.window_result(0x9000_3000)
    }

    fn unmap_device_window(&mut self, base_va: u64) -> Result<u64, LiveSpaceError> {
        self.window_unmaps.push(base_va);
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(1),
        }
    }

    fn retain_device_windows(
        &mut self,
        _keep: &mut dyn FnMut(u64, u64) -> bool,
        _unmapped: &mut dyn FnMut(u64, u64),
    ) -> Result<(), LiveSpaceError> {
        // The routing double models no page table, so it holds no window.
        self.next.take().map_or(Ok(()), Err)
    }

    fn hold_device_windows(&mut self) -> Result<(), LiveSpaceError> {
        self.windows_idle()?;
        self.windows = Windows::Held;
        Ok(())
    }

    fn begin_device_reset(&mut self) -> Result<(), LiveSpaceError> {
        self.windows_idle()?;
        self.windows = Windows::Resetting;
        Ok(())
    }

    fn end_device_reset(&mut self, answered: bool) {
        if self.windows == Windows::Resetting {
            self.windows = if answered {
                Windows::Open
            } else {
                Windows::Held
            };
        }
    }

    fn translate_page(
        &self,
        _page: tairix_kernel_mem::Page,
    ) -> Option<(tairix_kernel_mem::Frame, tairix_kernel_mem::MapFlags)> {
        // The routing double models no page table; fault-resolution
        // translation is covered by the real `LiveSpace` in `kernel/mem`.
        None
    }

    fn alloc_dma(
        &mut self,
        len: usize,
        addr_limit: u64,
        custodian: DmaCustodian,
    ) -> Result<DmaMapping, LiveSpaceError> {
        self.dma_allocs
            .push((len, addr_limit, custodian.node, custodian.generation));
        self.draw(len.div_ceil(PAGE_SIZE).next_power_of_two() as u64)?;
        Ok(DmaMapping {
            cpu_va: 0xD000_2000,
            device_addr: DMA_PHYS,
            len: 2 * PAGE_SIZE,
        })
    }

    fn free_dma(&mut self, cpu_va: u64, _retire: &mut dyn Retire) -> Result<usize, LiveSpaceError> {
        self.dma_frees.push(cpu_va);
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(tairix_kernel_mem::PAGE_SIZE),
        }
    }

    fn map_shared_chunks(
        &mut self,
        _chunks: &[(u64, u64)],
        _memory: SharedMemory,
    ) -> Result<u64, LiveSpaceError> {
        // The shared-memory producer's map/unmap routing is exercised at
        // the syscall-handler level and end-to-end in QEMU; this double
        // only satisfies the trait for the other producers' tests.
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(0x9000_5000),
        }
    }

    fn shared_room(&self, _pages: u64) -> bool {
        true
    }

    fn unmap_shared(&mut self, _base_va: u64, _len: usize) -> Result<(), LiveSpaceError> {
        match self.next.take() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    // Code installation is exercised against the real `LiveSpace` in
    // `kernel/mem` and the syscall handler's host tests; this double only
    // satisfies the trait, refusing as a space with no code window would.
    fn detach_anonymous(
        &mut self,
        _base_va: u64,
        _page_count: u64,
        _retire: &mut dyn Retire,
        _into: &mut Vec<tairix_kernel_mem::Frame>,
    ) -> Result<(), LiveSpaceError> {
        Err(LiveSpaceError::Anon(
            tairix_kernel_mem::AnonError::NotMapped,
        ))
    }

    fn settle_spurious(&mut self, _va: u64, _write: bool) -> bool {
        false
    }

    fn reserve_code(&mut self, _page_count: u64) -> Result<u64, LiveSpaceError> {
        Err(LiveSpaceError::Anon(
            tairix_kernel_mem::AnonError::OutOfMemory,
        ))
    }

    fn map_code(
        &mut self,
        _base: u64,
        _frames: &[tairix_kernel_mem::Frame],
    ) -> Result<(), LiveSpaceError> {
        Err(LiveSpaceError::Anon(
            tairix_kernel_mem::AnonError::NotMapped,
        ))
    }

    fn release_code(
        &mut self,
        _base_va: u64,
        _page_count: u64,
        _retire: &mut dyn Retire,
    ) -> Result<u64, LiveSpaceError> {
        Err(LiveSpaceError::Anon(
            tairix_kernel_mem::AnonError::NotMapped,
        ))
    }

    fn freeze(&self) -> Result<FrozenAddressSpace, tairix_kernel_mem::AllocError> {
        // The producer-routing tests never inspect the snapshot; an empty
        // frozen space satisfies the trait. The re-freeze behaviour is
        // exercised end-to-end against a real `LiveSpace` in `aspace`.
        AddressSpace::new(HostPageTable::new()).freeze()
    }

    fn ramzip_fault_in(
        &mut self,
        _tier: &tairix_sync::SpinLock<tairix_kernel_mem::Ramzip>,
        _va: u64,
        _sink: &dyn tairix_log::Sink,
    ) -> tairix_kernel_mem::RamzipFaultOutcome {
        // The routing double models no page table and holds no tier; the
        // real compressed fault-in is exercised against `LiveSpace` in
        // `kernel/mem`. Fall through (no entry).
        tairix_kernel_mem::RamzipFaultOutcome::NoEntry
    }

    fn ramzip_reclaim(
        &mut self,
        _tier: &tairix_sync::SpinLock<tairix_kernel_mem::Ramzip>,
        _pressure: &tairix_reclaim::MemoryPressure,
        _reclaimable_residue: usize,
        _want: usize,
        _template: tairix_kernel_mem::PageCandidate,
        _sink: &dyn tairix_log::Sink,
        _retire: &mut dyn Retire,
    ) -> tairix_kernel_mem::RamzipReclaimSummary {
        // No candidates in the routing double; reclaim is exercised
        // against the real `LiveSpace`.
        tairix_kernel_mem::RamzipReclaimSummary::default()
    }

    fn ramzip_cluster(
        &mut self,
        _tier: &tairix_sync::SpinLock<tairix_kernel_mem::Ramzip>,
        _pressure: &tairix_reclaim::MemoryPressure,
        _va: u64,
        _sink: &dyn tairix_log::Sink,
    ) -> usize {
        // The routing double holds no tier; clustering is exercised
        // against the real `LiveSpace` in `kernel/mem`.
        0
    }

    fn ramzip_warm(
        &mut self,
        _tier: &tairix_sync::SpinLock<tairix_kernel_mem::Ramzip>,
        _pressure: &tairix_reclaim::MemoryPressure,
        _sink: &dyn tairix_log::Sink,
    ) -> usize {
        // As `ramzip_cluster`: warm-up is exercised against the real
        // `LiveSpace`.
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The double brackets a device reset as the real space does: its windows
    /// refused while the reset runs, open again once it answers, and held
    /// where it did not.
    #[test]
    fn a_reset_holds_the_windows_until_its_device_answers() {
        let mut fake = FakeLive::default();
        let busy = LiveSpaceError::Mmio(tairix_kernel_mem::MmioError::Busy);
        fake.begin_device_reset().expect("a reset begins");
        assert_eq!(fake.map_device_window(0xFE00_0000, 0x1000), Err(busy));
        assert_eq!(fake.begin_device_reset(), Err(busy), "one at a time");
        fake.end_device_reset(false);
        assert_eq!(
            fake.map_device_window(0xFE00_0000, 0x1000),
            Err(LiveSpaceError::Mmio(tairix_kernel_mem::MmioError::Held)),
            "a reset that did not answer leaves them held"
        );
        fake.begin_device_reset().expect("another reset begins");
        fake.end_device_reset(true);
        assert_eq!(fake.map_device_window(0xFE00_0000, 0x1000), Ok(0x9000_1000));
    }
}
