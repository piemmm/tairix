//! Regions another process delegated, mapped into a driver's device.

use tairix_abi::driver::{DmaAccess, DmaReach};
use tairix_abi::{DmaCoherence, HwResource, ShareTerms};
use tairix_kernel_iommu_api::conformance::TranslationProbe;
use tairix_kernel_iommu_api::model::{Behaviour, ModelUnit};

use super::*;
use crate::devres::{SharedChunk, SharedMemFacility};

/// Where every region here lies, its blocks end to end.
const LAID_AT: u64 = 0x2100_0000;
/// The node the driver is loaded for, and one that confers a region.
const NODE: u32 = 0x44;
const CONFERS: u32 = 0x55;
const PAGE: u64 = PAGE_SIZE as u64;
/// What the client's region spans.
const SPAN: u64 = 3 * PAGE;
/// What a driver asks for of it: the pages, not the bytes, are held to it.
const LEN: usize = 3 * PAGE_SIZE - 100;
/// The client's identity, as the kernel attested it when it delegated, and
/// where the driver holds it to name it by.
const GRANTOR: [u8; PROC_ID_LEN] = [0x3C; PROC_ID_LEN];
const NAMED: u64 = 0x1000;
const REACH: DmaReach = DmaReach::of::<32>();

/// Frames recording what is cleaned and freed, on which a node may leave the
/// tree as a region is cleaned.
#[derive(Default)]
struct Regions {
    mapped: core::sync::atomic::AtomicU64,
    cleaned: tairix_sync::SpinLock<alloc::vec::Vec<(u64, usize)>>,
    freed: tairix_sync::SpinLock<alloc::vec::Vec<u64>>,
    removed_in_clean: tairix_sync::SpinLock<Option<&'static RwLock<AddressSpaceRegistry>>>,
}

impl SharedMemFacility for Regions {
    fn alloc_region(&self, pages: u64) -> Result<alloc::vec::Vec<SharedChunk>, Errno> {
        Ok(end_to_end(LAID_AT, pages))
    }
    fn map_region(&self, _: &[SharedChunk], _: SharedMemory) -> Result<u64, Errno> {
        let nth = self
            .mapped
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Ok(0x3_0000_0000 + nth * 0x10_0000)
    }
    fn unmap_region(&self, _: u64, _: usize, _: &mut dyn Retire) -> Result<(), Errno> {
        Ok(())
    }
    fn free_region(&self, chunks: &[SharedChunk], _: Option<&DmaCustodian>) {
        self.freed
            .lock()
            .extend(chunks.iter().map(|chunk| chunk.phys_base));
    }
    fn clean_region(&self, phys: u64, len: usize) -> Result<(), Errno> {
        self.cleaned.lock().push((phys, len));
        if let Some(aspaces) = self.removed_in_clean.lock().take() {
            aspaces.write().revoke_node_grants(&[CONFERS]);
        }
        Ok(())
    }
}

/// A driver whose device a unit inside it translates, snooping no cache, and a
/// client that delegated it a region of three pages.
struct World {
    h: KernelSyscallHandlers<'static, TestArch>,
    aspaces: &'static RwLock<AddressSpaceRegistry>,
    model: &'static ModelUnit<'static>,
    regions: &'static Regions,
    driver: u64,
    caps: &'static TaskCapabilities,
    client: u64,
    client_caps: &'static TaskCapabilities,
    dma: u64,
    context: u64,
    base: u64,
    id: u64,
    region: u64,
    _live: crate::kthread::LiveSpacePublishGuard,
}

impl World {
    fn new() -> Self {
        let mut world = Self::behind(INSIDE);
        world.context = world
            .h
            .dma_context_create(&world.ctx(), world.dma, CONTEXT_REACH, CHARGED_OUT)
            .expect("a context");
        world
    }

    /// One whose driver's device reaches memory by `path`, with no context but
    /// its first.
    fn behind(path: crate::iommu::DmaPath) -> Self {
        let sink = make_sink();
        let cpu = crate::test_boot::claim_cpu();
        let (driver, client) = (
            crate::test_boot::claim_task(),
            crate::test_boot::claim_peer_task(),
        );
        let arch: &'static Arc<TestArch> =
            crate::forever(Box::new(Arc::new(TestArch::on_cpu(cpu))));
        let sched: &'static _ = crate::forever(Box::new(make_sched(arch.clone())));
        let aspaces: &'static RwLock<AddressSpaceRegistry> = crate::forever(Box::new(RwLock::new(
            AddressSpaceRegistry::over_test_memory(),
        )));
        let grantor = ProcId::from_raw(GRANTOR);
        let space = Arc::new(crate::procspace::ProcessSpace::for_test(
            crate::procspace::host_test_space!(),
        ));
        {
            let (frozen, physmap) = frozen_call_aspace(grantor.as_bytes());
            let mut aspaces = aspaces.write();
            aspaces
                .register(ProcessId(driver), frozen, physmap)
                .expect("registered");
            aspaces.set_live_space(ProcessId(driver), &space).unwrap();
        }
        let (translation, model, tree) = translation_over(&[NODE], Behaviour::Inside);
        let regions: &'static Regions = crate::forever(Box::default());
        let h = KernelSyscallHandlers::new(
            sched,
            crate::forever(Box::new(RwLock::new(CapTable::new()))),
            arch,
            sink,
            crate::forever(Box::new(IrqTable::new(31))),
            crate::forever(Box::new(UnsupportedController)),
            crate::forever(Box::new(RwLock::new(PortRegistry::new()))),
            aspaces,
            crate::forever(Box::new(unseeded_rng())),
        )
        .with_hw_tree(tree)
        .with_dma_translation(translation)
        .with_mmio_map_facility(reset_gate(Ok(())))
        .with_shared_mem_facility(regions);
        let dma = {
            let mut aspaces = aspaces.write();
            aspaces
                .admit_driver(ProcessId(driver), NODE, path)
                .expect("the node has no live driver");
            aspaces
                .mint_grant(
                    ProcessId(driver),
                    HwResource::dma(0, 0, DmaCoherence::Unsnooped),
                )
                .unwrap()
        };
        let (base, id) = crate::sharedreg::create(regions, ProcessId(client), 3, &mut Unpublished)
            .expect("a region");
        let shared = HwResource::shared(id);
        let region = {
            let mut aspaces = aspaces.write();
            aspaces
                .mint_node_grant(ProcessId(client), shared, CONFERS)
                .unwrap();
            aspaces
                .delegate_grant(ProcessId(client), grantor, ProcessId(driver), shared)
                .expect("delegated")
        };
        let caps = |task| -> &'static TaskCapabilities {
            crate::forever(Box::new(make_caps_record(task, &[CapabilityId::SHM], sink)))
        };
        Self {
            h,
            aspaces,
            model,
            regions,
            driver,
            caps: caps(driver),
            client,
            client_caps: caps(client),
            dma,
            context: dma,
            base,
            id,
            region,
            _live: crate::kthread::publish_live_space_for_test(cpu, space),
        }
    }

    fn ctx(&self) -> CallerContext<'static> {
        CallerContext {
            task_id: SecTaskId(self.driver),
            caps: self.caps,
        }
    }

    /// The client's region mapped into the driver's context for its device to
    /// use as `access` says.
    fn map(&self, access: DmaAccess) -> SyscallResult {
        self.h.dma_region_map(
            &self.ctx(),
            self.context,
            self.region,
            NAMED,
            LEN,
            REACH,
            access,
        )
    }

    /// What the device reaches at `iova` with the context current.
    fn reaches(&self, iova: u64, write: bool) -> Option<u64> {
        self.h
            .dma_context_select(&self.ctx(), self.context)
            .expect("current");
        let reached = self.model.access(FIRST_TRANSLATED_STREAM, iova, write);
        self.h
            .dma_context_select(&self.ctx(), self.dma)
            .expect("left");
        reached
    }

    fn freed(&self) -> bool {
        !self.regions.freed.lock().is_empty()
    }

    /// Where the driver's device reaches the client's region.
    fn mapped(&self) -> Option<crate::sharedreg::DevicePlace> {
        crate::sharedreg::next_device_place(ProcessId(self.driver), self.id, None)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // The registry is every test's.
        let _ = crate::sharedreg::reclaim_process(self.regions, ProcessId(self.driver));
        let _ = crate::sharedreg::reclaim_process(self.regions, ProcessId(self.client));
    }
}

#[test]
fn a_delegated_region_is_mapped_into_the_driver_s_context_and_none_of_its_memory() {
    let world = World::new();
    let device = world.map(DmaAccess::ReadWrite).expect("mapped");
    assert_eq!(
        *world.regions.cleaned.lock(),
        [(LAID_AT, 2 * PAGE_SIZE), (LAID_AT + 2 * PAGE, PAGE_SIZE)],
        "cleaned for a device that snoops no cache"
    );
    assert_eq!(
        crate::sharedreg::mapping_of(ProcessId(world.driver), world.id),
        None,
        "the driver reads none of it"
    );
    assert_eq!(
        world.reaches(device + PAGE + 0x40, true),
        Some(LAID_AT + PAGE + 0x40)
    );
    assert_eq!(world.reaches(device + SPAN, false), None, "nor past it");

    // Its client ends: the device may be writing it still.
    assert_eq!(
        crate::sharedreg::reclaim_process(world.regions, ProcessId(world.client)),
        0
    );
    assert!(!world.freed());
    assert_eq!(
        world.h.dma_context_end(&world.ctx(), world.context),
        Err(Errno::Busy),
        "a context ends holding nothing"
    );
    assert_eq!(
        world
            .h
            .dma_region_unmap(&world.ctx(), world.context, device),
        Ok(0)
    );
    assert!(world.freed());
    assert_eq!(world.reaches(device, false), None);
    assert_eq!(
        world
            .h
            .dma_region_unmap(&world.ctx(), world.context, device),
        Err(Errno::NotFound)
    );
    assert_eq!(world.h.dma_context_end(&world.ctx(), world.context), Ok(0));
}

/// A device is held to the access its driver asked for.
#[test]
fn a_region_mapped_for_reading_is_not_written() {
    let world = World::new();
    let device = world.map(DmaAccess::Read).expect("mapped");
    assert_eq!(world.reaches(device, false), Some(LAID_AT));
    assert_eq!(world.reaches(device, true), None);
}

/// A driver reaches a region only by its grantor's delegation of it.
#[test]
fn a_region_is_mapped_into_a_device_only_as_its_grantor_delegated_it() {
    let world = World::new();
    let ctx = world.ctx();
    let (context, region) = (world.context, world.region);
    let map = |ctx: &CallerContext<'_>, context, region, named| {
        world
            .h
            .dma_region_map(ctx, context, region, named, LEN, REACH, DmaAccess::Read)
    };
    let delegated = |grantor, what| {
        let (client, driver) = (ProcessId(world.client), ProcessId(world.driver));
        let mut aspaces = world.aspaces.write();
        aspaces
            .delegate_grant(client, ProcId::from_raw(grantor), driver, what)
            .expect("delegated")
    };
    let from_stranger = delegated([0x4D; PROC_ID_LEN], HwResource::shared(world.id));
    let other = HwResource::endpoint(9);
    world
        .aspaces
        .write()
        .mint_grant(ProcessId(world.client), other)
        .unwrap();
    let endpoint = delegated(GRANTOR, other);
    let unprivileged = make_caps_record(world.driver, &[], make_sink());
    let without = CallerContext {
        task_id: SecTaskId(world.driver),
        caps: &unprivileged,
    };
    for (what, answer, refusal) in [
        (
            "no right to shared memory",
            map(&without, context, region, NAMED),
            Errno::PermissionDenied,
        ),
        (
            "another grantor's delegation",
            map(&ctx, context, from_stranger, NAMED),
            Errno::NotFound,
        ),
        (
            "a forged region",
            map(&ctx, context, region + 99, NAMED),
            Errno::NotFound,
        ),
        (
            "a forged context",
            map(&ctx, context + 99, region, NAMED),
            Errno::NotFound,
        ),
        (
            "an identity it cannot read",
            map(&ctx, context, region, UNWRITABLE),
            Errno::BadAddress,
        ),
        (
            "a grant for something else",
            map(&ctx, context, endpoint, NAMED),
            Errno::OutOfRange,
        ),
    ] {
        assert_eq!(answer, Err(refusal), "{what}");
    }
    assert_eq!(world.mapped(), None);
}

/// A region passed for a device maps into one, and one lent into none: its
/// holder passes it on.
#[test]
fn a_region_is_mapped_into_a_device_only_on_terms_that_allow_it() {
    let world = World::new();
    let on = |terms| {
        let (client, driver) = (ProcessId(world.client), ProcessId(world.driver));
        let wanted = HwResource::shared_on(world.id, terms);
        let region = {
            let mut aspaces = world.aspaces.write();
            let grantor = ProcId::from_raw(GRANTOR);
            aspaces.delegate_grant(client, grantor, driver, wanted)
        }
        .expect("delegated");
        let (ctx, context) = (world.ctx(), world.context);
        world.h.dma_region_map(
            &ctx,
            context,
            region,
            NAMED,
            LEN,
            REACH,
            DmaAccess::ReadWrite,
        )
    };
    assert_eq!(on(ShareTerms::Lent), Err(Errno::PermissionDenied));
    assert_eq!(world.mapped(), None);
    let device = on(ShareTerms::Device).expect("mapped");
    assert_eq!(world.reaches(device, true), Some(LAID_AT));
}

/// A region is mapped whole or not at all, at the length its grantor says it
/// is and where the device drives its addresses.
#[test]
fn a_region_is_mapped_into_a_device_only_whole_and_within_its_reach() {
    let world = World::new();
    let map = |len, reach| {
        let (context, region) = (world.context, world.region);
        world.h.dma_region_map(
            &world.ctx(),
            context,
            region,
            NAMED,
            len,
            reach,
            DmaAccess::Read,
        )
    };
    for len in [0, PAGE_SIZE, 4 * PAGE_SIZE] {
        assert_eq!(map(len, REACH), Err(Errno::LengthOutOfRange), "{len}");
    }
    assert_eq!(map(LEN, DmaReach::of::<12>()), Err(Errno::OutOfMemory));
    assert_eq!(world.mapped(), None);
}

/// A device no unit translates is never mapped another process's region, which
/// nothing would take back from it.
#[test]
fn an_untranslated_device_is_mapped_no_region() {
    let world = World::behind(crate::iommu::DmaPath::Untranslated);
    assert_eq!(world.map(DmaAccess::ReadWrite), Err(Errno::NotSupported));
    assert!(world.regions.cleaned.lock().is_empty());
}

/// A node leaving the tree takes with it what it conferred: a driver that maps
/// a region as that lands has it taken back, though the revocation passed it
/// before there was a mapping to find.
#[test]
fn a_region_mapped_as_its_grant_is_revoked_is_taken_back() {
    let world = World::new();
    *world.regions.removed_in_clean.lock() = Some(world.aspaces);
    assert_eq!(world.map(DmaAccess::ReadWrite), Err(Errno::NotFound));
    assert!(!world.regions.cleaned.lock().is_empty(), "it was mapped");
    assert_eq!(world.mapped(), None);
    assert_eq!(world.h.dma_context_end(&world.ctx(), world.context), Ok(0));
}

/// A region another node still confers may carry that node's data next: a
/// driver whose grant for it was revoked has it taken from its device.
#[test]
fn a_revoked_grant_takes_the_region_from_the_device_too() {
    let world = World::new();
    let device = world.map(DmaAccess::ReadWrite).expect("mapped");
    let other = ProcessId(crate::test_boot::claim_peer_task());
    world
        .aspaces
        .write()
        .mint_node_grant(other, HwResource::shared(world.id), CONFERS + 1)
        .unwrap();
    let revoked = world.h.revoker().revoke(&[CONFERS]);
    assert!(revoked.holders >= 1);
    assert_eq!(world.mapped(), None);
    assert_eq!(world.reaches(device, false), None);
    assert!(!world.freed(), "its client maps it still");
}

/// The client settles what the device wrote through its own mapping, for no
/// capability, whether or not the device's driver lives still.
#[test]
fn a_client_settles_its_region_once_a_device_went_past_the_caches_to_it() {
    let world = World::new();
    let client = CallerContext {
        task_id: SecTaskId(world.client),
        caps: world.client_caps,
    };
    let len = usize::try_from(SPAN).unwrap();
    let settle = |offset, len| world.h.shm_sync(&client, world.base, offset, len);
    assert_eq!(settle(0, len), Ok(SPAN));
    assert!(world.regions.cleaned.lock().is_empty(), "no device has it");
    world.map(DmaAccess::ReadWrite).expect("mapped");
    world.regions.cleaned.lock().clear();
    assert_eq!(settle(PAGE, PAGE_SIZE), Ok(PAGE));
    assert_eq!(*world.regions.cleaned.lock(), [(LAID_AT + PAGE, PAGE_SIZE)]);
    assert_eq!(settle(PAGE, len), Err(Errno::LengthOutOfRange));
    assert_eq!(
        world.h.shm_sync(&world.ctx(), world.base, 0, len),
        Err(Errno::NotFound),
        "another process's mapping"
    );
    let _ = world
        .h
        .reclaim_process_resources(ProcessId(world.driver), DriverEnding::Clean);
    world.regions.cleaned.lock().clear();
    assert_eq!(settle(PAGE, PAGE_SIZE), Ok(PAGE));
    assert_eq!(*world.regions.cleaned.lock(), [(LAID_AT + PAGE, PAGE_SIZE)]);
}

/// A driver's end ends its device's domains before the regions mapped into them
/// are let go, so each is confirmed gone and freed with its last mapping.
#[test]
fn a_driver_s_end_takes_its_device_s_regions_back() {
    let world = World::new();
    world.map(DmaAccess::ReadWrite).expect("mapped");
    let _ = world
        .h
        .reclaim_process_resources(ProcessId(world.driver), DriverEnding::Clean);
    assert_eq!(world.mapped(), None);
    assert!(!world.freed(), "its client maps it still");
    drop(
        crate::sharedreg::unmap(
            world.regions,
            ProcessId(world.client),
            world.base,
            &mut Unpublished,
        )
        .expect("the last mapping"),
    );
    assert!(world.freed());
}

/// A region a hung device may use still stays its driver's to answer for, and
/// is taken back as its context ends or its device is reset: the client's
/// frames never wait for the driver's own end.
#[test]
fn a_region_a_hung_device_kept_is_taken_back_once_it_is_let_go() {
    for by_reset in [false, true] {
        let world = World::new();
        let device = world.map(DmaAccess::ReadWrite).expect("mapped");
        world.model.behave(Behaviour::InsideUnconfirmedSync);
        let ctx = world.ctx();
        assert_eq!(
            world.h.dma_region_unmap(&ctx, world.context, device),
            Err(Errno::DeviceFault)
        );
        let end = || world.h.dma_context_end(&ctx, world.context);
        assert_eq!(end(), Err(Errno::Busy), "the device may use it still");
        assert!(world.mapped().is_some());

        world.model.behave(Behaviour::Inside);
        if by_reset {
            assert_eq!(world.h.device_reset(&ctx), Ok(0));
            assert_eq!(world.mapped(), None, "by the reset");
        }
        assert_eq!(end(), Ok(0));
        assert_eq!(world.mapped(), None);
        let base = world.base;
        let client = ProcessId(world.client);
        drop(
            crate::sharedreg::unmap(world.regions, client, base, &mut Unpublished)
                .expect("the last mapping"),
        );
        assert!(world.freed(), "by a reset: {by_reset}");
    }
}
