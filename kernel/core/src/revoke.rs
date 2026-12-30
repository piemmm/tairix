//! Revoking a removed device's authority from every task that holds it
//! (`plans/OPEN-DEFECTS.md` D230).
//!
//! A node's grants are minted to the driver admitted for it and carried into
//! whatever it delegates, each naming the node as its origin. When the node
//! leaves the tree they are all revoked at once, so nothing new is reached
//! through them, and each holder's standing reach into the device is torn
//! down: its bindings of the node's interrupt lines (a parked wait wakes
//! `NotFound`) and its windows onto the node's registers, shot down on every
//! CPU, so its next access to one faults.
//!
//! Shared RAM is not the device. A region the node conferred stays mapped
//! wherever it is mapped, so no holder is killed, or handed fabricated
//! contents in place of a reply that already landed, for a device going
//! away; the region is retired instead, so it can never carry another
//! device's data. Only a region a node still in the tree also confers (a
//! transport a parent republished) outlives the removed session: a holder's
//! mappings of it, and its device's, are withdrawn and the holder killed,
//! since its pointers into them could otherwise alias whatever is mapped there
//! next.
//!
//! Tree removal precedes revocation, and admission checks the tree after it
//! mints, so a driver admitted during a removal is revoked here or refused
//! there. A holder that maps or binds between the revocation and its
//! teardown re-checks its grant after the operation and undoes its own.

use alloc::sync::Arc;

use tairix_abi::hwtree::{HwResourceKind, ShareTerms};
use tairix_abi::{Errno, IrqHandle, Signal};
use tairix_kernel_irq::{IrqController, IrqTable, ReleaseOutcome};
use tairix_kernel_sec::ProcessId;
use tairix_sync::RwLock;

use crate::aspace::pages_spanning;
use crate::aspace::AddressSpaceRegistry;
use crate::devres::SharedMemFacility;
use crate::iommu::Mastering;
use crate::live_producer::live_errno;
use crate::procsignal::ProcessSignal;
use crate::procspace::ProcessSpace;

/// What one revocation withdrew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Revoked {
    /// Grants revoked, across every holder.
    pub grants: usize,
    /// Tasks that held any.
    pub holders: usize,
    /// Holders killed because their access could not be withdrawn in place.
    pub killed: usize,
}

/// Release every interrupt binding of `process`, first stopping each wired
/// source it was taking: a shared line it was holding masked is re-armed for
/// the other sharers, so a device still raising it would otherwise storm it.
pub(crate) fn release_interrupts(
    irq: &IrqTable,
    controller: &dyn IrqController,
    aspaces: &RwLock<AddressSpaceRegistry>,
    mastering: Option<Mastering>,
    process: ProcessId,
) -> ReleaseOutcome {
    if let Some(mastering) = mastering {
        let mut after = None;
        while let Some(binding) = irq.next_binding_of(process, after) {
            after = Some(binding.line);
            let origin = aspaces.read().wired_irq_origin(process, binding.line);
            if let Some(node) = origin {
                mastering.set_wired_interrupt(node, false);
            }
        }
    }
    irq.release_for(process, controller)
}

/// The kernel state a revocation reaches.
pub struct Revoker<'a> {
    /// Where the grants, the live spaces and the snapshots are.
    pub aspaces: &'a RwLock<AddressSpaceRegistry>,
    /// The interrupt bindings.
    pub irq: &'a IrqTable,
    /// What a released binding's shared line is re-armed through.
    pub irq_controller: &'a dyn IrqController,
    /// The port's control over removed devices' wired interrupts, where the
    /// kernel owns their configuration space.
    pub mastering: Option<Mastering>,
    /// What frees a shared region's frames at its last reference.
    pub shared: &'a dyn SharedMemFacility,
    /// What kills a holder whose access cannot be withdrawn in place.
    pub signal: &'a dyn ProcessSignal,
}

impl Revoker<'_> {
    /// Revoke every grant whose origin is one of `nodes` (sorted ascending)
    /// and tear down what its holders still reach.
    ///
    /// The caller serialises revocations, so every revoked grant a walk finds
    /// is its own, and none is left behind when it returns.
    pub fn revoke(&self, nodes: &[u32]) -> Revoked {
        let grants = self.aspaces.write().revoke_node_grants(nodes);
        let mut revoked = Revoked {
            grants,
            ..Revoked::default()
        };
        if grants == 0 {
            return revoked;
        }
        // A device gone from the tree must not hold a line it shared raised
        // once its holders' bindings go and the line is re-armed for the rest.
        if let Some(mastering) = self.mastering {
            for &node in nodes {
                mastering.set_wired_interrupt(node, false);
            }
        }
        let mut after = None;
        loop {
            let next = self.aspaces.read().next_revoked_holder(after);
            let Some(holder) = next else {
                return revoked;
            };
            after = Some(holder);
            revoked.holders += 1;
            let space = self.aspaces.read().live_space(holder);
            let withdrawn = self.tear_down(holder, space.as_deref());
            if withdrawn != Ok(true) && self.kill(holder, space.as_ref()) {
                revoked.killed += 1;
            }
            self.aspaces.write().retire_revoked(holder);
        }
    }

    /// Tear down `holder`'s standing access through its revoked grants,
    /// carrying on past a failure so as much as possible is withdrawn.
    /// `Ok(false)` when a mapping had to be withdrawn from under it.
    fn tear_down(&self, holder: ProcessId, space: Option<&ProcessSpace>) -> Result<bool, Errno> {
        let mut outcome = Ok(true);
        let (mut lines, mut windows) = (false, false);
        let mut after = None;
        loop {
            let next = self.aspaces.read().next_revoked_grant(holder, after);
            let Some((handle, resource)) = next else {
                break;
            };
            after = Some(handle);
            match resource.kind() {
                Some(HwResourceKind::Irq) => lines = true,
                Some(HwResourceKind::Shared) => {
                    let kept = self.withdraw_region(holder, space, resource.base());
                    outcome = outcome.and_then(|all| kept.map(|kept| all && kept));
                }
                Some(kind) if kind.is_window() => windows = true,
                _ => {}
            }
        }
        if lines {
            self.release_lines(holder);
        }
        if let Some(space) = space.filter(|_| windows) {
            outcome = self.sweep_windows(holder, space).and(outcome);
        }
        outcome
    }

    /// Settle `holder`'s revoked grant for shared region `region`, returning
    /// whether its mappings were left in place, as each is whose kind a grant
    /// it still holds allows. One that cannot be withdrawn stops none of the
    /// others being.
    fn withdraw_region(
        &self,
        holder: ProcessId,
        space: Option<&ProcessSpace>,
        region: u64,
    ) -> Result<bool, Errno> {
        let (live, maps, maps_into_device) = {
            let aspaces = self.aspaces.read();
            let holds = |allow: fn(ShareTerms) -> bool| aspaces.holds_region(holder, region, allow);
            (
                aspaces.region_conferred_live(region),
                holds(ShareTerms::maps),
                holds(ShareTerms::maps_into_device),
            )
        };
        if !live {
            crate::sharedreg::retire(region);
            return Ok(true);
        }
        let mut outcome = Ok(true);
        let mut withdrawn = |by: Result<(), Errno>| match by {
            Ok(()) => outcome = outcome.map(|_| false),
            Err(Errno::NotFound) => {}
            Err(err) => outcome = outcome.and(Err(err)),
        };
        // Its device goes on reading and writing the region where it is mapped
        // one, whatever becomes of the holder's own memory.
        if !maps_into_device {
            let mut after = None;
            while let Some(place) = crate::sharedreg::next_device_place(holder, region, after) {
                withdrawn(self.unmap_device(holder, place));
                after = Some(place);
            }
        }
        if let Some(space) = space.filter(|_| !maps) {
            while let Some(base) = crate::sharedreg::mapping_of(holder, region) {
                withdrawn(self.unmap_mapping(holder, space, base, region));
            }
        }
        outcome
    }

    /// Keep `process`'s binding `handle` of `line` only while a grant still
    /// names the line: one revoked while it was being bound may have been
    /// passed by the revocation's walk, so it is undone here.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] once the binding is released.
    pub(crate) fn keep_binding(
        &self,
        process: ProcessId,
        line: u32,
        handle: IrqHandle,
    ) -> Result<IrqHandle, Errno> {
        if self.aspaces.read().holds_irq_line(process, line) {
            return Ok(handle);
        }
        self.irq
            .release_binding(handle, process, self.irq_controller);
        Err(Errno::PermissionDenied)
    }

    /// Release every binding of `holder` whose line no grant it still holds
    /// names, and wake its parked waits to find them gone. `irq_bind` binds
    /// only under a live grant, so these are exactly the revoked ones.
    fn release_lines(&self, holder: ProcessId) {
        let mut released = false;
        let mut after = None;
        while let Some(binding) = self.irq.next_binding_of(holder, after) {
            after = Some(binding.line);
            if !self.aspaces.read().holds_irq_line(holder, binding.line) {
                released |= self
                    .irq
                    .release_binding(binding.handle, holder, self.irq_controller);
            }
        }
        if released {
            crate::waitq::irq_wake_all();
        }
    }

    /// Withdraw `holder`'s mapping of shared region `region` at `base` from
    /// `space`: its entries — and with them every CPU's cached translation —
    /// and its snapshot pages under the space's lock, and only then the
    /// reference that may free the frames.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] if `base` no longer maps `region`, or the unmap
    /// that failed, which leaves the region allocated.
    pub(crate) fn unmap_mapping(
        &self,
        holder: ProcessId,
        space: &ProcessSpace,
        base: u64,
        region: u64,
    ) -> Result<(), Errno> {
        let mut absorbed = true;
        let unmapped =
            crate::sharedreg::unmap_with(self.shared, holder, base, Some(region), |base, len| {
                space.with(|live| {
                    live.unmap_shared(base, len).map_err(live_errno)?;
                    absorbed = self.forget_snapshot(holder, base, pages_spanning(len as u64));
                    Ok(())
                })
            })?;
        if !absorbed {
            self.refreeze(holder, space);
        }
        drop(unmapped);
        Ok(())
    }

    /// Withdraw the region mapped at `place` of `holder`'s device from the
    /// device.
    ///
    /// # Errors
    ///
    /// As [`crate::sharedreg::unmap_device`].
    pub(crate) fn unmap_device(
        &self,
        holder: ProcessId,
        place: crate::sharedreg::DevicePlace,
    ) -> Result<(), Errno> {
        crate::sharedreg::unmap_device(self.shared, holder, place)
    }

    /// Unmap every device window of `holder` that no grant it still holds
    /// authorises.
    ///
    /// # Errors
    ///
    /// The unmap that failed; the windows before it are gone.
    pub(crate) fn sweep_windows(
        &self,
        holder: ProcessId,
        space: &ProcessSpace,
    ) -> Result<bool, Errno> {
        let mut absorbed = true;
        let swept = space.with(|live| {
            live.retain_device_windows(
                &mut |phys, len| self.aspaces.read().maps_window(holder, phys, len),
                &mut |base, pages| absorbed &= self.forget_snapshot(holder, base, pages),
            )
        });
        if !absorbed {
            self.refreeze(holder, space);
        }
        swept.map(|()| true).map_err(live_errno)
    }

    /// Kill `holder` if `space` is still its live space, returning whether it
    /// was signalled. A holder whose space is gone reaches nothing, and its id
    /// may already name another task.
    fn kill(&self, holder: ProcessId, space: Option<&Arc<ProcessSpace>>) -> bool {
        let current = self.aspaces.read().live_space(holder);
        let same = matches!((space, current), (Some(space), Some(current)) if Arc::ptr_eq(space, &current));
        same && self.signal.signal_task(holder, Signal::Kill).is_ok()
    }

    /// Retire the unmapped pages `[base, base + pages)` from `holder`'s
    /// snapshot, returning whether it took the removal as a delta; one it
    /// could not take is suspended, so a re-freeze the heap refuses leaves no
    /// view of the revoked pages.
    fn forget_snapshot(&self, holder: ProcessId, base: u64, pages: u64) -> bool {
        self.aspaces
            .write()
            .retire_region_pages(holder, base, pages)
    }

    /// Rebuild `holder`'s snapshot from its own live space, never the
    /// caller's.
    fn refreeze(&self, holder: ProcessId, space: &ProcessSpace) {
        let replaced =
            space.with(|live| AddressSpaceRegistry::refreeze_held(self.aspaces, holder, live));
        drop(replaced);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::cell::RefCell;
    use core::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    use tairix_abi::hwtree::HwResource;
    use tairix_kernel_irq::WaitStep;
    use tairix_kernel_mem::{
        DmaCustodian, LiveSpaceError, LiveUserSpace, MmioError, Page, PhysAddr, PhysMap,
        RecordedRemote, Retire, SharedMemory, SimPhysMap, Unpublished, VirtAddr, PAGE_SIZE,
    };

    use crate::devres::SharedChunk;
    use crate::sharedreg::tests::device::Machine;

    /// What the kernel did, in the order it did it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        Shootdown(u64, usize),
        Freed(u64),
    }

    std::thread_local! {
        static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    }

    /// The events of the test on this thread. Thread-local because the
    /// shootdown reach a space holds is `'static`, as the port's is.
    fn events() -> Vec<Event> {
        EVENTS.with(|events| events.borrow().clone())
    }

    fn record(event: Event) {
        EVENTS.with(|events| events.borrow_mut().push(event));
    }

    fn record_shootdown(start_vaddr: u64, page_count: usize) {
        record(Event::Shootdown(start_vaddr, page_count));
    }

    /// The reach every test space shoots other CPUs down through.
    static REMOTE: RecordedRemote = RecordedRemote(record_shootdown);

    /// A CPU other than the one each test runs on.
    const OTHER_CPU: u32 = 1;

    /// A shared-memory facility that maps every region into one space, as
    /// the production one maps into the caller's, and logs each free.
    struct IntoSpace {
        space: Arc<ProcessSpace>,
        next_phys: AtomicU64,
    }

    impl IntoSpace {
        fn new(space: &Arc<ProcessSpace>) -> Self {
            Self {
                space: Arc::clone(space),
                next_phys: AtomicU64::new(0x2000_0000),
            }
        }
    }

    impl SharedMemFacility for IntoSpace {
        fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
            Ok(SharedChunk::whole_blocks(pages, |order| {
                self.next_phys
                    .fetch_add((PAGE_SIZE as u64) << order, Ordering::Relaxed)
            }))
        }
        fn map_region(&self, chunks: &[SharedChunk], memory: SharedMemory) -> Result<u64, Errno> {
            let chunks: Vec<(u64, u64)> = chunks.iter().map(|c| (c.phys_base, c.pages)).collect();
            self.space
                .with(|live| live.map_shared_chunks(&chunks, memory))
                .map_err(live_errno)
        }
        fn unmap_region(&self, base: u64, len: usize, _: &mut dyn Retire) -> Result<(), Errno> {
            self.space
                .with(|live| live.unmap_shared(base, len))
                .map_err(live_errno)
        }
        fn free_region(&self, chunks: &[SharedChunk], _device: Option<&DmaCustodian>) {
            for chunk in chunks {
                record(Event::Freed(chunk.phys_base));
            }
        }
    }

    #[derive(Default)]
    struct Kills(Mutex<Vec<ProcessId>>);

    impl ProcessSignal for Kills {
        fn resolve_child(&self, _sender: ProcessId, _pid: i64) -> Result<ProcessId, Errno> {
            Err(Errno::NotFound)
        }
        fn signal_task(&self, target: ProcessId, signal: Signal) -> Result<(), Errno> {
            assert_eq!(signal, Signal::Kill);
            self.0.lock().unwrap().push(target);
            Ok(())
        }
    }

    struct Fixture {
        aspaces: RwLock<AddressSpaceRegistry>,
        irq: IrqTable,
        kills: Kills,
    }

    impl Fixture {
        fn new() -> Self {
            EVENTS.with(|events| events.borrow_mut().clear());
            Self {
                aspaces: RwLock::new(AddressSpaceRegistry::over_test_memory()),
                irq: IrqTable::new(63),
                kills: Kills::default(),
            }
        }

        fn revoker<'a>(&'a self, shared: &'a dyn SharedMemFacility) -> Revoker<'a> {
            Revoker {
                aspaces: &self.aspaces,
                irq: &self.irq,
                irq_controller: &tairix_kernel_irq::UNSUPPORTED_CONTROLLER,
                mastering: None,
                shared,
                signal: &self.kills,
            }
        }

        /// Give `task` a live space, recorded for revocation and with a
        /// registered snapshot frozen from it.
        fn with_space(
            &self,
            task: ProcessId,
            live: Box<dyn LiveUserSpace + Send>,
        ) -> Arc<ProcessSpace> {
            let space = Arc::new(ProcessSpace::for_test(live));
            self.register(task, &space);
            space
        }

        fn register(&self, task: ProcessId, space: &Arc<ProcessSpace>) {
            let physmap: Box<dyn PhysMap + Send + Sync> =
                Box::new(SimPhysMap::new(PhysAddr::new(0), PAGE_SIZE));
            let frozen = Box::new(space.with(|live| live.freeze()).expect("frozen"));
            let mut aspaces = self.aspaces.write();
            aspaces.register(task, frozen, physmap).expect("registers");
            aspaces.set_live_space(task, space).expect("recorded");
        }

        fn refreeze(&self, task: ProcessId, space: &ProcessSpace) {
            let frozen = Box::new(space.with(|live| live.freeze()).expect("frozen"));
            self.aspaces.write().reregister_space(task, frozen);
        }

        fn snapshot_maps(&self, task: ProcessId, va: u64) -> bool {
            let page = Page::from_addr(VirtAddr::new(va & !(PAGE_SIZE as u64 - 1))).unwrap();
            let aspaces = self.aspaces.read();
            let (space, _) = aspaces.resolve(task).expect("registered");
            space.translate(page).is_some()
        }
    }

    fn translates(space: &ProcessSpace, va: u64) -> bool {
        let page = Page::from_addr(VirtAddr::new(va & !(PAGE_SIZE as u64 - 1))).unwrap();
        space.with(|live| live.translate_page(page)).is_some()
    }

    fn task(id: u64) -> ProcessId {
        ProcessId(id)
    }

    #[test]
    fn every_grant_a_removed_node_conferred_is_revoked_and_no_other() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let (driver, delegate, other) = (task(0x7_0001), task(0x7_0002), task(0x7_0003));
        let _delegate_space =
            fx.with_space(delegate, crate::procspace::host_test_space!(Some(&REMOTE)));
        let kinds = [
            HwResource::mmio(0xFE00_0000, 0x1000),
            HwResource::irq(40, 1),
            HwResource::port(0x70, 2),
            HwResource::dma(0x3FFF_FFFF, 0x1000, tairix_abi::DmaCoherence::Snooped),
            HwResource::endpoint(0xCA11_0007),
            HwResource::shared(0x77),
        ];
        let unrelated = HwResource::mmio(0xFE10_0000, 0x1000);
        {
            let mut aspaces = fx.aspaces.write();
            for resource in kinds {
                aspaces
                    .mint_node_grant(driver, resource, 7)
                    .expect("recorded");
            }
            aspaces
                .delegate_grant(
                    driver,
                    tairix_abi::ProcId::from_raw([0x77; tairix_abi::PROC_ID_LEN]),
                    delegate,
                    HwResource::shared(0x77),
                )
                .expect("delegates");
            aspaces
                .mint_node_grant(other, unrelated, 8)
                .expect("recorded");
        }

        let revoked = fx.revoker(&shared).revoke(&[7]);
        assert_eq!(
            revoked,
            Revoked {
                grants: 7,
                holders: 2,
                killed: 0
            }
        );
        let aspaces = fx.aspaces.read();
        for resource in kinds {
            assert!(!aspaces.grant_covers(driver, &resource), "{resource:?}");
        }
        assert!(!aspaces.grant_covers(delegate, &HwResource::shared(0x77)));
        assert!(
            aspaces.grant_covers(other, &unrelated),
            "another node's driver keeps its grant"
        );
        assert_eq!(
            aspaces.next_revoked_holder(None),
            None,
            "nothing is left flagged"
        );
        assert!(fx.kills.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_revocation_that_revokes_nothing_visits_no_holder() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        fx.aspaces
            .write()
            .mint_node_grant(task(0x7_0010), HwResource::irq(3, 1), 8)
            .expect("recorded");
        assert_eq!(fx.revoker(&shared).revoke(&[7]), Revoked::default());
        assert!(events().is_empty());
    }

    #[test]
    fn a_revoked_window_is_unmapped_dropped_from_the_snapshot_and_shot_down() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let driver = task(0x7_0020);
        let space = fx.with_space(driver, crate::procspace::host_test_space!(Some(&REMOTE)));
        space.tlb_context().enter(OTHER_CPU);
        let (revoked_window, kept_window) = (
            HwResource::mmio(0xFE00_0040, 0x40),
            HwResource::mmio(0xFE20_0000, 0x1000),
        );
        {
            let mut aspaces = fx.aspaces.write();
            aspaces
                .mint_node_grant(driver, revoked_window, 7)
                .expect("recorded");
            aspaces
                .mint_node_grant(driver, kept_window, 8)
                .expect("recorded");
        }
        let revoked_va = space
            .with(|live| live.map_device_window(0xFE00_0040, 0x40))
            .expect("maps");
        let kept_va = space
            .with(|live| live.map_device_window(0xFE20_0000, 0x1000))
            .expect("maps");
        fx.refreeze(driver, &space);
        assert!(fx.snapshot_maps(driver, revoked_va));

        let revoked = fx.revoker(&shared).revoke(&[7]);
        assert_eq!((revoked.holders, revoked.killed), (1, 0));
        let page = revoked_va & !(PAGE_SIZE as u64 - 1);
        assert!(!translates(&space, revoked_va), "its next access faults");
        assert!(
            !fx.snapshot_maps(driver, revoked_va),
            "no kernel copy reaches it"
        );
        assert_eq!(events(), [Event::Shootdown(page, 1)]);
        assert!(translates(&space, kept_va), "another node's window stays");
        assert!(fx.snapshot_maps(driver, kept_va));
    }

    /// An owner's region `holder` maps under a grant from node 7.
    struct Mapped {
        owner: ProcessId,
        holder: ProcessId,
        holder_space: Arc<ProcessSpace>,
        owner_fac: IntoSpace,
        holder_fac: IntoSpace,
        owner_va: u64,
        holder_va: u64,
        region: u64,
    }

    fn map_through_node_7(fx: &Fixture) -> Mapped {
        let owner = task(crate::test_boot::claim_task());
        let holder = task(crate::test_boot::claim_peer_task());
        let owner_space = fx.with_space(owner, crate::procspace::host_test_space!(Some(&REMOTE)));
        let holder_space = fx.with_space(holder, crate::procspace::host_test_space!(Some(&REMOTE)));
        let (owner_fac, holder_fac) = (IntoSpace::new(&owner_space), IntoSpace::new(&holder_space));
        let (owner_va, region) =
            crate::sharedreg::create(&owner_fac, owner, 1, &mut Unpublished).expect("created");
        let (holder_va, _) =
            crate::sharedreg::map(&holder_fac, holder, region, usize::MAX, &mut Unpublished)
                .expect("mapped");
        fx.aspaces
            .write()
            .mint_node_grant(holder, HwResource::shared(region), 7)
            .expect("recorded");
        fx.refreeze(holder, &holder_space);
        Mapped {
            owner,
            holder,
            holder_space,
            owner_fac,
            holder_fac,
            owner_va,
            holder_va,
            region,
        }
    }

    #[test]
    fn a_region_whose_conferring_node_is_gone_stays_mapped_and_is_retired() {
        let fx = Fixture::new();
        let m = map_through_node_7(&fx);

        let revoked = fx.revoker(&m.holder_fac).revoke(&[7]);
        assert_eq!(
            revoked,
            Revoked {
                grants: 1,
                holders: 1,
                killed: 0
            }
        );
        assert!(
            translates(&m.holder_space, m.holder_va),
            "the holder keeps what it mapped"
        );
        assert!(fx.snapshot_maps(m.holder, m.holder_va));
        assert!(crate::sharedreg::is_retired(m.region));
        assert_eq!(
            crate::sharedreg::map(
                &m.holder_fac,
                m.holder,
                m.region,
                usize::MAX,
                &mut Unpublished
            )
            .err(),
            Some(Errno::PermissionDenied),
            "nothing new reaches it"
        );
        assert!(events().is_empty());
        assert!(fx.kills.0.lock().unwrap().is_empty());

        drop(
            crate::sharedreg::unmap(&m.holder_fac, m.holder, m.holder_va, &mut Unpublished)
                .expect("holder lets go"),
        );
        drop(
            crate::sharedreg::unmap(&m.owner_fac, m.owner, m.owner_va, &mut Unpublished)
                .expect("owner lets go"),
        );
        assert_eq!(events(), [Event::Freed(0x2000_0000)]);
    }

    #[test]
    fn a_region_a_live_node_still_confers_is_withdrawn_before_its_frames_are_freed() {
        let fx = Fixture::new();
        let m = map_through_node_7(&fx);
        m.holder_space.tlb_context().enter(OTHER_CPU);
        let parent_driver = task(0x7_0030);
        fx.aspaces
            .write()
            .mint_node_grant(parent_driver, HwResource::shared(m.region), 8)
            .expect("recorded");
        drop(
            crate::sharedreg::unmap(&m.owner_fac, m.owner, m.owner_va, &mut Unpublished)
                .expect("owner lets go"),
        );
        assert!(events().is_empty(), "the holder's reference keeps it");

        let revoked = fx.revoker(&m.holder_fac).revoke(&[7]);
        assert_eq!(
            revoked,
            Revoked {
                grants: 1,
                holders: 1,
                killed: 1
            }
        );
        assert_eq!(crate::sharedreg::mapping_of(m.holder, m.region), None);
        assert!(!translates(&m.holder_space, m.holder_va));
        assert!(!fx.snapshot_maps(m.holder, m.holder_va));
        assert_eq!(
            events(),
            [Event::Shootdown(m.holder_va, 1), Event::Freed(0x2000_0000)],
            "every CPU stops translating the page before its frame is freed"
        );
        assert_eq!(
            *fx.kills.0.lock().unwrap(),
            [m.holder],
            "its pointers into the window could alias whatever is mapped there next"
        );
        assert!(
            !crate::sharedreg::is_retired(m.region),
            "the live node's session goes on"
        );
    }

    /// `m`'s region mapped into its holder's device of `machine` too, and
    /// conferred by a node that stays.
    fn give_to_device(
        fx: &Fixture,
        m: &Mapped,
        machine: &'static Machine,
    ) -> crate::sharedreg::DevicePlace {
        fx.aspaces
            .write()
            .mint_node_grant(
                task(crate::test_boot::claim_peer_task()),
                HwResource::shared(m.region),
                8,
            )
            .expect("recorded");
        crate::sharedreg::map_device(
            &m.holder_fac,
            m.holder,
            (m.region, 1),
            machine.device(1, tairix_abi::DmaCoherence::Snooped),
            (0, tairix_abi::driver::DmaAccess::ReadWrite),
        )
        .expect("mapped")
    }

    /// Let everything of `m` go, the holder's device's reach confirmed gone.
    fn let_go(m: &Mapped, machine: &Machine) {
        machine.confirms(true);
        assert_eq!(
            crate::sharedreg::reclaim_process(&m.holder_fac, m.holder),
            0
        );
        assert_eq!(crate::sharedreg::reclaim_process(&m.owner_fac, m.owner), 0);
        assert!(events().contains(&Event::Freed(0x2000_0000)));
    }

    /// A region a device's unit cannot confirm it lost ends its holder, whose
    /// own mapping of it goes all the same. Regression: the withdrawal stopped
    /// there and left the holder reading the region until its end.
    #[test]
    fn a_device_that_may_keep_a_region_stops_nothing_else_being_withdrawn() {
        let fx = Fixture::new();
        let m = map_through_node_7(&fx);
        let machine = Machine::new();
        let place = give_to_device(&fx, &m, machine);
        machine.confirms(false);

        assert_eq!(fx.revoker(&m.holder_fac).revoke(&[7]).killed, 1);
        assert_eq!(crate::sharedreg::mapping_of(m.holder, m.region), None);
        assert!(!translates(&m.holder_space, m.holder_va));
        assert_eq!(
            crate::sharedreg::next_device_place(m.holder, m.region, None),
            Some(place),
            "the device may reach it still"
        );
        assert_eq!(*fx.kills.0.lock().unwrap(), [m.holder]);
        let_go(&m, machine);
    }

    /// A driver may be taking the region back from its device as its grant for
    /// it is revoked: the device may keep it, so the driver ends though it maps
    /// none of it itself. Regression: the revocation found no mapping there and
    /// let it live.
    #[test]
    fn a_region_its_device_is_losing_as_it_is_revoked_ends_its_holder() {
        let fx: &'static Fixture = crate::forever(Box::new(Fixture::new()));
        let m: &'static Mapped = crate::forever(Box::new(map_through_node_7(fx)));
        drop(
            crate::sharedreg::unmap(&m.holder_fac, m.holder, m.holder_va, &mut Unpublished)
                .expect("its own"),
        );
        let machine = Machine::new();
        let place = give_to_device(fx, m, machine);
        machine.confirms(false);
        machine.as_it_unmaps(Box::new(move || {
            assert_eq!(fx.revoker(&m.holder_fac).revoke(&[7]).killed, 1);
        }));

        let unmapped = crate::sharedreg::unmap_device(&m.holder_fac, m.holder, place);
        assert_eq!(unmapped, Err(Errno::DeviceFault));
        assert_eq!(*fx.kills.0.lock().unwrap(), [m.holder]);
        let_go(m, machine);
    }

    /// A grant for a device alone keeps what its holder's device was mapped,
    /// and the region its node confers from being retired, while the holder's
    /// own mapping goes with the grant that allowed it.
    #[test]
    fn a_region_still_held_for_a_device_is_withdrawn_from_its_holder_alone() {
        let fx = Fixture::new();
        let m = map_through_node_7(&fx);
        let machine = Machine::new();
        let place = crate::sharedreg::map_device(
            &m.holder_fac,
            m.holder,
            (m.region, 1),
            machine.device(1, tairix_abi::DmaCoherence::Snooped),
            (0, tairix_abi::driver::DmaAccess::ReadWrite),
        )
        .expect("mapped");
        let for_a_device = HwResource::shared_on(m.region, ShareTerms::Device);
        fx.aspaces
            .write()
            .mint_node_grant(m.holder, for_a_device, 8)
            .expect("recorded");

        assert_eq!(fx.revoker(&m.holder_fac).revoke(&[7]).killed, 1);
        assert_eq!(crate::sharedreg::mapping_of(m.holder, m.region), None);
        assert!(!translates(&m.holder_space, m.holder_va));
        assert_eq!(
            crate::sharedreg::next_device_place(m.holder, m.region, None),
            Some(place)
        );
        assert!(!crate::sharedreg::is_retired(m.region));

        assert_eq!(fx.revoker(&m.holder_fac).revoke(&[8]).killed, 0);
        assert!(crate::sharedreg::is_retired(m.region), "nothing confers it");
        let_go(&m, machine);
    }

    #[test]
    fn a_region_a_lasting_grant_still_covers_stays_mapped() {
        let fx = Fixture::new();
        let m = map_through_node_7(&fx);
        {
            let mut aspaces = fx.aspaces.write();
            aspaces
                .mint_node_grant(task(0x7_0031), HwResource::shared(m.region), 8)
                .expect("recorded");
            aspaces.revoke_node_grants(&[7]);
            aspaces
                .mint_grant(m.holder, HwResource::shared(m.region))
                .expect("recorded");
        }

        assert_eq!(
            fx.revoker(&m.holder_fac)
                .tear_down(m.holder, Some(&m.holder_space)),
            Ok(true)
        );
        assert_eq!(
            crate::sharedreg::mapping_of(m.holder, m.region),
            Some(m.holder_va)
        );
        assert!(translates(&m.holder_space, m.holder_va));
        assert!(events().is_empty());

        drop(
            crate::sharedreg::unmap(&m.holder_fac, m.holder, m.holder_va, &mut Unpublished)
                .expect("holder lets go"),
        );
        drop(
            crate::sharedreg::unmap(&m.owner_fac, m.owner, m.owner_va, &mut Unpublished)
                .expect("owner lets go"),
        );
    }

    #[test]
    fn a_holder_whose_space_is_gone_or_replaced_is_never_signalled() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let holder = task(0x7_0032);
        let torn_down = fx.with_space(holder, crate::procspace::host_test_space!(Some(&REMOTE)));
        let revoker = fx.revoker(&shared);
        assert!(!revoker.kill(holder, None), "no space, nothing reachable");
        drop(fx.aspaces.write().withdraw(holder));
        let _successor = fx.with_space(holder, crate::procspace::host_test_space!(Some(&REMOTE)));
        assert!(
            !revoker.kill(holder, Some(&torn_down)),
            "its id now names another task"
        );
        assert!(fx.kills.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_revoked_line_is_released_and_a_parked_wait_finds_it_gone() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let driver = task(0x7_0040);
        {
            let mut aspaces = fx.aspaces.write();
            aspaces
                .mint_node_grant(driver, HwResource::irq(40, 1), 7)
                .expect("recorded");
            aspaces
                .mint_node_grant(driver, HwResource::irq(41, 1), 8)
                .expect("recorded");
        }
        let revoked_line = fx.irq.bind(40, driver).expect("binds").handle;
        let kept_line = fx.irq.bind(41, driver).expect("binds").handle;

        assert_eq!(fx.revoker(&shared).revoke(&[7]).holders, 1);
        assert_eq!(
            fx.irq.try_wait_step(revoked_line, driver, 0, 1_000),
            WaitStep::NotFound,
            "what a waiter woken by the release reads"
        );
        assert_eq!(
            fx.irq.try_wait_step(kept_line, driver, 0, 1_000),
            WaitStep::Continue,
            "another node's line stays bound"
        );
        assert!(fx.irq.bind(40, task(0x7_0041)).is_ok(), "the line is free");
    }

    #[test]
    fn a_binding_made_as_its_grant_is_revoked_is_undone() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let driver = task(0x7_0042);
        fx.aspaces
            .write()
            .mint_node_grant(driver, HwResource::irq(42, 1), 7)
            .expect("recorded");
        let kept = fx.irq.bind(42, driver).expect("binds").handle;
        assert_eq!(fx.revoker(&shared).keep_binding(driver, 42, kept), Ok(kept));

        fx.aspaces.write().revoke_node_grants(&[7]);
        assert_eq!(
            fx.revoker(&shared).keep_binding(driver, 42, kept),
            Err(Errno::PermissionDenied)
        );
        assert!(fx.irq.bind(42, task(0x7_0043)).is_ok(), "the line is free");
    }

    #[test]
    fn a_holder_whose_windows_cannot_be_torn_down_is_killed() {
        let fx = Fixture::new();
        let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
        let driver = task(0x7_0050);
        // Page tables that no longer agree with the space's window record.
        let wedged = crate::test_live::FakeLive {
            next: Some(LiveSpaceError::Mmio(MmioError::InvalidRegion)),
            ..crate::test_live::FakeLive::default()
        };
        let _space = fx.with_space(driver, Box::new(wedged));
        fx.aspaces
            .write()
            .mint_node_grant(driver, HwResource::mmio(0xFE00_0000, 0x1000), 7)
            .expect("recorded");

        let revoked = fx.revoker(&shared).revoke(&[7]);
        assert_eq!(
            revoked,
            Revoked {
                grants: 1,
                holders: 1,
                killed: 1
            }
        );
        assert_eq!(*fx.kills.0.lock().unwrap(), [driver]);
        assert_eq!(
            fx.aspaces.read().next_revoked_holder(None),
            None,
            "its revoked grants are retired all the same"
        );
    }

    /// A re-freeze publishes its snapshot before it lets the live space go:
    /// one that published after would undo a sibling's unmap that took the
    /// space in between, leaving a freed frame mapped in the copy path's view.
    #[test]
    fn a_refreeze_publishes_before_it_releases_the_live_space() {
        let fx = Fixture::new();
        let holder = task(0x7_0041);
        let space = fx.with_space(holder, crate::procspace::host_test_space!(Some(&REMOTE)));
        let registry = fx.aspaces.read();
        std::thread::scope(|scope| {
            let refreezing = scope.spawn(|| {
                let shared = crate::devres::NULL_SHARED_MEM_FACILITY;
                fx.revoker(&shared).refreeze(holder, &space);
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !space.is_held() && !refreezing.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the re-freeze never began"
                );
                std::thread::yield_now();
            }
            // The freeze of a near-empty space takes microseconds: by now the
            // re-freeze waits on the registry this thread holds.
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(
                space.is_held(),
                "the re-freeze let the live space go before publishing"
            );
            drop(registry);
            refreezing.join().expect("the re-freeze finishes");
        });
        assert!(!space.is_held());
    }
}
