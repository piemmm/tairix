//! What a sibling thread does to the copy path's view of their space while a
//! call is between two steps of its own.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::driver::{DmaAccess, DmaCaching, DmaReach};

use crate::devres::{DmaAllocFacility, DmaBacking, DmaCarve, MmioMapFacility};

use super::*;

/// A sibling thread of `process`, which runs the moment a call lets their
/// space go. After an unmap, where it `reuses` what was let go, it maps
/// [`Self::THEIRS`] at the same base and publishes it. After a map, where it
/// `crowds` the call, its re-freeze shows the copy path what was mapped, and the
/// heap has no room left to record that.
struct Sibling {
    aspaces: &'static RwLock<AddressSpaceRegistry>,
    process: ProcessId,
    reuses: AtomicBool,
    crowds: AtomicBool,
    mapped: AtomicU64,
}

impl Sibling {
    const BASE: u64 = 0x2_0000_1000;
    const THEIRS: Frame = Frame(0x777);

    fn of(process: ProcessId, aspaces: &'static RwLock<AddressSpaceRegistry>) -> &'static Self {
        crate::forever(Box::new(Self {
            aspaces,
            process,
            reuses: false.into(),
            crowds: false.into(),
            mapped: 0.into(),
        }))
    }

    fn publish(&self, base: u64, frame: Frame) {
        let page = Page::from_addr(VirtAddr::new(base)).expect("aligned");
        let flags = MapFlags::READ | MapFlags::WRITE | MapFlags::USER;
        let mut aspaces = self.aspaces.write();
        assert!(aspaces.note_faulted_page(self.process, page, Some((frame, flags))));
    }

    fn published(&self, base: u64) -> Option<Frame> {
        let page = Page::from_addr(VirtAddr::new(base)).expect("aligned");
        let aspaces = self.aspaces.read();
        let (space, _) = aspaces.resolve(self.process).expect("registered");
        space.translate(page).map(|(frame, _)| frame)
    }

    /// The base of the last page mapped, each the page past the one before.
    fn last(&self) -> u64 {
        Self::BASE + (self.mapped.load(Ordering::Relaxed) - 1) * PAGE_SIZE as u64
    }

    fn map(&self) -> u64 {
        self.mapped.fetch_add(1, Ordering::Relaxed);
        if self.crowds.load(Ordering::Relaxed) {
            self.publish(self.last(), Frame(9));
            crate::test_alloc::refuse_allocations_on_current_thread(true);
        }
        self.last()
    }

    fn unmap(&self, base: u64, retire: &mut dyn Retire) {
        assert_eq!(base, self.last());
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        retire.retire(base, 1);
        if self.reuses.load(Ordering::Relaxed) {
            self.publish(base, Self::THEIRS);
        }
    }
}

impl MmioMapFacility for Sibling {
    fn map_window(&self, _: u64, _: usize, _: MmioMemoryKind) -> Result<u64, Errno> {
        Ok(self.map())
    }
    fn unmap_window(&self, base: u64, retire: &mut dyn Retire) -> Result<u64, Errno> {
        self.unmap(base, retire);
        Ok(1)
    }
}

impl DmaAllocFacility for Sibling {
    fn alloc(&self, _: usize, _: u64, _: DmaCustodian) -> Result<DmaCarve, Errno> {
        Ok(DmaCarve {
            cpu_va: self.map(),
            // Where `legacy_dma_window` ends, so it names none of it.
            device_addr: 0x4000_0000,
            len: PAGE_SIZE as u64,
        })
    }
    fn free(&self, cpu_va: u64, retire: &mut dyn Retire) -> Result<usize, Errno> {
        self.unmap(cpu_va, retire);
        Ok(PAGE_SIZE)
    }
}

impl SharedMemFacility for Sibling {
    fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
        Ok(end_to_end(0xAB00_0000, pages))
    }
    fn alloc_dma_region(
        &self,
        pages: u64,
        _: DmaBacking,
        _: tairix_abi::DmaCoherence,
    ) -> Result<Vec<SharedChunk>, Errno> {
        self.alloc_region(pages)
    }
    fn map_region(&self, _: &[SharedChunk], _: SharedMemory) -> Result<u64, Errno> {
        Ok(self.map())
    }
    fn unmap_region(&self, base: u64, _: usize, retire: &mut dyn Retire) -> Result<(), Errno> {
        self.unmap(base, retire);
        Ok(())
    }
    fn free_region(&self, _: &[SharedChunk], _: Option<&DmaCustodian>) {}
}

/// What a thread unmaps leaves the copy path's view, and does so while the
/// space is still its own, so a sibling that maps at the same base the moment it
/// is let go keeps its pages there. Regression: a sibling's were taken out
/// afterwards, and the kernel refused every copy into its memory.
#[test]
fn an_unmap_takes_from_the_snapshot_its_own_pages_and_no_sibling_s() {
    let sink = make_sink();
    let (arch, table, ipc, aspaces, rng, irq) = mmio_scaffold();
    let aspaces: &'static RwLock<AddressSpaceRegistry> = crate::forever(Box::new(aspaces));
    let sched = make_sched(arch.clone());
    let ctl = UnsupportedController;
    let task = crate::test_boot::claim_task();
    let caps = make_caps_record(task, &[], sink);
    let ctx = CallerContext {
        task_id: SecTaskId(task),
        caps: &caps,
    };
    let process = ProcessId(task);
    let (space, physmap) = frozen_call_aspace(b"");
    let window = {
        let mut aspaces = aspaces.write();
        aspaces
            .register(process, space, physmap)
            .expect("registered");
        aspaces
            .mint_grant(process, legacy_dma_window())
            .expect("minted")
    };
    let sibling = Sibling::of(process, aspaces);
    let h =
        KernelSyscallHandlers::new(&sched, &table, &arch, sink, &irq, &ctl, &ipc, aspaces, &rng)
            .with_shared_mem_facility(sibling)
            .with_mmio_map_facility(sibling)
            .with_dma_alloc_facility(sibling);

    let unmaps: [(&str, &dyn Fn(u64) -> SyscallResult); 3] = [
        ("shm_unmap", &|base| h.shm_unmap(&ctx, base)),
        ("mmio_unmap", &|base| h.mmio_unmap(&ctx, base)),
        ("dma_free", &|base| h.dma_free(&ctx, window, base)),
    ];
    for (what, unmap) in unmaps {
        for (reuses, left) in [(false, None), (true, Some(Sibling::THEIRS))] {
            let made = crate::sharedreg::create(sibling, process, 1, &mut Unpublished);
            let (base, _) = made.expect("created");
            sibling.publish(base, Frame(9));
            sibling.reuses.store(reuses, Ordering::Relaxed);
            assert_eq!(unmap(base), Ok(0), "{what}");
            assert_eq!(sibling.published(base), left, "{what}");
        }
    }
    assert_eq!(crate::sharedreg::reclaim_process(sibling, process), 0);
}

/// A mapping undone before its call returns leaves the copy path's view as
/// an unmap does: a sibling's re-freeze may have put it there. Regression: it
/// was taken as seen by no one, and the kernel's copies went on reaching its
/// frames once they were another process's.
#[test]
fn a_mapping_undone_leaves_nothing_a_sibling_put_in_the_snapshot() {
    static QUARANTINE: RecordingQuarantine = RecordingQuarantine::new();
    let sink = make_sink();
    let (arch, table, ipc, aspaces, rng, irq) = mmio_scaffold();
    let aspaces: &'static RwLock<AddressSpaceRegistry> = crate::forever(Box::new(aspaces));
    let sched = make_sched(arch.clone());
    let ctl = UnsupportedController;
    let task = crate::test_boot::claim_task();
    let caps = make_caps_record(task, &[CapabilityId::SHM], sink);
    let ctx = CallerContext {
        task_id: SecTaskId(task),
        caps: &caps,
    };
    let process = ProcessId(task);
    let sibling = Sibling::of(process, aspaces);
    let owner = ProcessId(crate::test_boot::claim_peer_task());
    let (_, id) = crate::sharedreg::create(sibling, owner, 1, &mut Unpublished).expect("created");
    let (space, physmap) = frozen_call_aspace(b"");
    let (region, window) = {
        let mut aspaces = aspaces.write();
        aspaces
            .register(process, space, physmap)
            .expect("registered");
        aspaces
            .admit_driver(process, 0x44, crate::iommu::DmaPath::Untranslated)
            .expect("the node has no live driver");
        let mut grant = |resource| aspaces.mint_grant(process, resource).expect("minted");
        (grant(HwResource::shared(id)), grant(legacy_dma_window()))
    };
    let h =
        KernelSyscallHandlers::new(&sched, &table, &arch, sink, &irq, &ctl, &ipc, aspaces, &rng)
            .with_shared_mem_facility(sibling)
            .with_dma_alloc_facility(sibling)
            .with_dma_quarantine(&QUARANTINE);

    let full = DmaReach::FULL;
    let how = (DmaAccess::ReadWrite, DmaCaching::Coherent);
    let calls: [(&str, &dyn Fn() -> SyscallResult); 4] = [
        ("shm_create", &|| h.shm_create(&ctx, 1, 0x2000)),
        ("shm_map", &|| h.shm_map(&ctx, region, 0x2000)),
        ("shm_create_dma", &|| {
            h.shm_create_dma(&ctx, window, 1, full, how, 0x2000)
        }),
        ("dma_alloc", &|| h.dma_alloc(&ctx, window, 1, full, 0x2000)),
    ];
    sibling.crowds.store(true, Ordering::Relaxed);
    for (what, call) in calls {
        // The registry has room for some before it asks for more.
        let refused = (0..100_000).find_map(|_| {
            let answer = call();
            crate::test_alloc::refuse_allocations_on_current_thread(false);
            answer.err()
        });
        assert!(refused.is_some(), "{what}");
        assert_eq!(sibling.published(sibling.last()), None, "{what}");
    }
    for process in [process, owner] {
        assert_eq!(crate::sharedreg::reclaim_process(sibling, process), 0);
    }
}
