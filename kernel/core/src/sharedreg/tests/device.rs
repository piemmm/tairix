//! Regions mapped into devices beside the processes that map them.

use tairix_kernel_mem::{DeviceTranslation, DmaCustody, DmaError};
use tairix_kernel_sched_api::CpuId;

use super::*;

/// What the machine was asked to do, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Cleaned(u64, usize),
    Mapped {
        context: u32,
        blocks: Vec<(u64, u32)>,
        limit: u64,
        access: DmaAccess,
    },
    Unmapped(u32, u64),
    Freed(u64),
}

/// Frames, a device's translation unit and its custody, logging together.
#[derive(Default)]
pub(crate) struct Machine {
    log: Mutex<Vec<Event>>,
    drawn: AtomicU64,
    /// Domains hand out the same addresses, as each has its own.
    mapped: Mutex<Vec<(u32, u64)>>,
    /// Reservations not yet given back.
    reserved: AtomicU64,
    refuse_clean: AtomicBool,
    refuse_map: Mutex<Option<DmaError>>,
    unconfirmed: AtomicBool,
    /// Allocations are refused from a map on, as on a full heap.
    full_heap: AtomicBool,
    /// Every page is a chunk of its own, as a fragmented machine draws them.
    scattered: AtomicBool,
    /// Run, once each, as the caches are next cleaned, and as the unit next
    /// takes something back, once its address is free.
    in_clean: Mutex<Option<Meanwhile>>,
    in_unmap: Mutex<Option<Meanwhile>>,
    /// The CPU owed to another task by each clean, if any is.
    owed: Mutex<Option<CpuId>>,
}

/// What another thread does in the middle of a call.
pub(crate) type Meanwhile = Box<dyn FnOnce() + Send>;

/// Where the first chunk of the first region drawn lies.
const DRAWN_AT: u64 = 0x4000_0000;
/// How far apart chunks lie.
const APART: u64 = 0x100_0000;
/// Where a domain's first mapping goes.
const FIRST: u64 = 0x10_0000;
const PAGE: u64 = PAGE_SIZE as u64;

impl Machine {
    pub(crate) fn new() -> &'static Self {
        crate::forever(Box::default())
    }

    /// Whether its unit confirms what it is asked to take back.
    pub(crate) fn confirms(&self, confirms: bool) {
        self.unconfirmed.store(!confirms, Ordering::Relaxed);
    }

    /// Run `meanwhile` as its unit next takes something back.
    pub(crate) fn as_it_unmaps(&self, meanwhile: Meanwhile) {
        *self.in_unmap.lock().unwrap() = Some(meanwhile);
    }

    /// The driver of a device of this machine's unit, in `context`.
    pub(crate) fn device(&'static self, context: u32, coherence: DmaCoherence) -> DmaCustodian {
        DmaCustodian::translated(7, 3, context, self, u64::MAX, coherence)
    }

    /// One of a device that snoops no cache.
    fn blind(&'static self) -> DmaCustodian {
        self.device(1, DmaCoherence::Unsnooped)
    }

    fn note(&self, event: Event) {
        self.log.lock().unwrap().push(event);
    }

    fn run(meanwhile: &Mutex<Option<Meanwhile>>) {
        let taken = meanwhile.lock().unwrap().take();
        if let Some(meanwhile) = taken {
            meanwhile();
        }
    }

    fn taken(&self) -> Vec<Event> {
        core::mem::take(&mut *self.log.lock().unwrap())
    }

    fn freed(&self) -> usize {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|event| matches!(event, Event::Freed(_)))
            .count()
    }
}

impl SharedMemFacility for Machine {
    fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
        let draw = || DRAWN_AT + self.drawn.fetch_add(APART, Ordering::Relaxed);
        if !self.scattered.load(Ordering::Relaxed) {
            return Ok(SharedChunk::whole_blocks(pages, |_| draw()));
        }
        Ok((0..pages)
            .map(|start| SharedChunk {
                phys_base: draw(),
                order: 0,
                pages: 1,
                start,
            })
            .collect())
    }
    fn alloc_dma_region(
        &self,
        pages: u64,
        _: DmaBacking,
        _: DmaCoherence,
    ) -> Result<Vec<SharedChunk>, Errno> {
        self.alloc_region(pages)
    }
    fn map_region(&self, chunks: &[SharedChunk], _: SharedMemory) -> Result<u64, Errno> {
        Ok(FakeFacility::va_for(chunks[0].phys_base))
    }
    fn unmap_region(&self, _: u64, _: usize, _: &mut dyn Retire) -> Result<(), Errno> {
        Ok(())
    }
    fn free_region(&self, chunks: &[SharedChunk], _: Option<&DmaCustodian>) {
        for chunk in chunks {
            self.note(Event::Freed(chunk.phys_base));
        }
    }
    fn clean_region(&self, phys: u64, len: usize) -> Result<(), Errno> {
        if self.refuse_clean.load(Ordering::Relaxed) {
            return Err(Errno::BadAddress);
        }
        self.note(Event::Cleaned(phys, len));
        if let Some(cpu) = *self.owed.lock().unwrap() {
            crate::traps::on_reschedule_ipi(cpu);
        }
        Self::run(&self.in_clean);
        Ok(())
    }
}

impl DmaCustody for Machine {
    fn reserve(&self, _: u32) -> Result<(), DmaError> {
        self.reserved.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn unreserve(&self, _: u32) {
        self.reserved.fetch_sub(1, Ordering::Relaxed);
    }
    fn hold(&self, _: u32, _: u64, _: FrameBlock) {
        panic!("a region mapped into a device is never surrendered");
    }
}

impl DeviceTranslation for Machine {
    fn map(
        &self,
        _: u32,
        _: u64,
        context: u32,
        blocks: &[FrameBlock],
        limit: u64,
        access: DmaAccess,
    ) -> Result<u64, DmaError> {
        if let Some(refused) = *self.refuse_map.lock().unwrap() {
            return Err(refused);
        }
        self.note(Event::Mapped {
            context,
            blocks: blocks
                .iter()
                .map(|block| (block.frame.start().as_u64(), block.order))
                .collect(),
            limit,
            access,
        });
        let mut mapped = self.mapped.lock().unwrap();
        let mut at = FIRST;
        while mapped.contains(&(context, at)) {
            at += APART;
        }
        mapped.push((context, at));
        if self.full_heap.load(Ordering::Relaxed) {
            crate::test_alloc::refuse_allocations_on_current_thread(true);
        }
        Ok(at)
    }

    fn unmap(&self, _: u32, _: u64, context: u32, iova: u64) -> Result<(), DmaError> {
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        self.note(Event::Unmapped(context, iova));
        let confirmed = !self.unconfirmed.load(Ordering::Relaxed);
        if confirmed {
            self.mapped
                .lock()
                .unwrap()
                .retain(|&at| at != (context, iova));
        }
        Self::run(&self.in_unmap);
        confirmed.then_some(()).ok_or(DmaError::Unconfirmed)
    }

    fn end(&self, _: u32, _: u64) {}
}

const WRITES: (u64, DmaAccess) = (0, DmaAccess::ReadWrite);

/// A client's region of three pages, in two chunks, and the driver of a device
/// it is granted to.
#[derive(Clone, Copy)]
struct Shared {
    client: ProcessId,
    driver: ProcessId,
    base: u64,
    id: u64,
    /// Where its chunks lie.
    at: [u64; 2],
}

fn shared(machine: &'static Machine) -> Shared {
    let (client, driver) = (process(), process());
    let first = DRAWN_AT + machine.drawn.load(Ordering::Relaxed);
    let (base, id) = create(machine, client, 3, &mut Unpublished).expect("created");
    Shared {
        client,
        driver,
        base,
        id,
        at: [first, first + APART],
    }
}

/// A region a device maps keeps its frames past its client's end, until the
/// device is confirmed to have lost it.
#[test]
fn a_region_outlives_its_client_until_the_device_it_is_mapped_into_loses_it() {
    let machine = Machine::new();
    let region = shared(machine);
    let limit = 0x8000_0000;
    let device = map_device(
        machine,
        region.driver,
        (region.id, 3),
        machine.device(2, DmaCoherence::Snooped),
        (limit, DmaAccess::Read),
    )
    .expect("mapped");
    assert_eq!(device.device_addr(), FIRST);
    assert_eq!(
        machine.taken(),
        [Event::Mapped {
            context: 2,
            blocks: std::vec![(region.at[0], 1), (region.at[1], 0)],
            limit,
            access: DmaAccess::Read,
        }],
        "end to end, nothing cleaned for a device that snoops"
    );
    assert_eq!(
        next_device_place(region.driver, region.id, None),
        Some(device)
    );
    assert_eq!(reclaim_process(machine, region.client), 0);
    assert!(machine.taken().is_empty(), "the device may reach it still");
    assert_eq!(unmap_device(machine, region.driver, device), Ok(()));
    assert_eq!(
        machine.taken(),
        [
            Event::Unmapped(2, FIRST),
            Event::Freed(region.at[0]),
            Event::Freed(region.at[1])
        ],
        "freed only once the device has lost it"
    );
    assert!(!exists(region.id));
    assert_eq!(next_device_place(region.driver, region.id, None), None);
    assert_eq!(
        unmap_device(machine, region.driver, device),
        Err(Errno::NotFound)
    );
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

/// Its zeros may lie in the caches alone, and an earlier owner's bytes in
/// memory: a device that snoops no cache is mapped it only once it is clean.
#[test]
fn cached_memory_is_cleaned_before_a_device_that_snoops_none_can_read_it() {
    let machine = Machine::new();
    let region = shared(machine);
    let device = map_device(
        machine,
        region.driver,
        (region.id, 3),
        machine.blind(),
        WRITES,
    )
    .expect("mapped");
    let log = machine.taken();
    assert_eq!(
        log[..2],
        [
            Event::Cleaned(region.at[0], 2 * PAGE_SIZE),
            Event::Cleaned(region.at[1], PAGE_SIZE)
        ]
    );
    assert!(matches!(log[2], Event::Mapped { .. }) && log.len() == 3);
    unmap_device(machine, region.driver, device).expect("unmapped");
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);

    // A carve no CPU caches holds nothing to clean.
    let made = create_dma(
        machine,
        region.client,
        machine.blind(),
        3,
        (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
        &mut Unpublished,
    )
    .expect("carved");
    machine.taken();
    let other = machine.device(4, DmaCoherence::Unsnooped);
    let device = map_device(machine, region.driver, (made.id, 3), other, WRITES).expect("mapped");
    assert!(matches!(machine.taken()[..], [Event::Mapped { .. }]));
    assert_eq!(
        sync(machine, region.client, made.base_va, (0, 3 * PAGE)),
        Ok(3 * PAGE)
    );
    assert!(machine.taken().is_empty(), "nor anything to settle");
    unmap_device(machine, region.driver, device).expect("unmapped");
    drop(unmap(machine, region.client, made.base_va, &mut Unpublished).expect("unmapped"));
}

#[test]
fn a_region_that_cannot_be_cleaned_is_not_mapped_into_a_device_that_needs_it() {
    let machine = Machine::new();
    let region = shared(machine);
    machine.refuse_clean.store(true, Ordering::Relaxed);
    let map_into =
        |custodian| map_device(machine, region.driver, (region.id, 3), custodian, WRITES);
    assert_eq!(map_into(machine.blind()), Err(Errno::BadAddress));
    assert!(machine.taken().is_empty(), "never mapped");
    assert_eq!(
        sync(machine, region.client, region.base, (0, PAGE)),
        Ok(PAGE),
        "no such device reaches it"
    );
    let device = map_into(machine.device(1, DmaCoherence::Snooped)).expect("needs no clean");
    unmap_device(machine, region.driver, device).expect("unmapped");
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2, "no reference left behind");
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

#[test]
fn a_region_no_device_may_be_mapped_is_refused_and_left_as_it_was() {
    let machine = Machine::new();
    let region = shared(machine);
    let map_into =
        |id, pages, custodian| map_device(machine, region.driver, (id, pages), custodian, WRITES);
    assert_eq!(
        map_into(region.id, 3, custodian(leaked_custody())),
        Err(Errno::NotSupported),
        "nothing would take it back from an untranslated device"
    );
    for pages in [2, 4] {
        assert_eq!(
            map_into(region.id, pages, machine.blind()),
            Err(Errno::LengthOutOfRange)
        );
    }
    assert_eq!(map_into(u64::MAX, 3, machine.blind()), Err(Errno::NotFound));
    retire(region.id);
    assert_eq!(
        map_into(region.id, 3, machine.blind()),
        Err(Errno::PermissionDenied)
    );
    assert!(machine.taken().is_empty());
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

/// Frames a refusing unit never mapped go back with the region's last
/// reference; ones it could not confirm it took back never do.
#[test]
fn a_refused_map_keeps_the_frames_only_where_the_device_may_reach_them() {
    for (refusal, answer, freed) in [
        (DmaError::OutOfReach, Errno::OutOfRange, 2),
        (DmaError::Unconfirmed, Errno::DeviceFault, 0),
    ] {
        let machine = Machine::new();
        let region = shared(machine);
        *machine.refuse_map.lock().unwrap() = Some(refusal);
        assert_eq!(
            map_device(
                machine,
                region.driver,
                (region.id, 3),
                machine.blind(),
                WRITES
            ),
            Err(answer)
        );
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
        assert_eq!(machine.freed(), freed, "{refusal:?}");
        assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
    }
}

/// A device that may reach the frames still keeps them, and its mapping, for a
/// later call to confirm; and its driver's end confirms what is left.
#[test]
fn an_unconfirmed_unmap_is_kept_for_a_later_one_to_confirm() {
    for by_end in [false, true] {
        let machine = Machine::new();
        let region = shared(machine);
        let custodian = machine.blind();
        let device =
            map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped");
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
        machine.confirms(false);
        assert_eq!(
            unmap_device(machine, region.driver, device),
            Err(Errno::DeviceFault)
        );
        assert_eq!(machine.freed(), 0);
        machine.confirms(true);
        if by_end {
            assert_eq!(reclaim_process(machine, region.driver), 0);
        } else {
            assert_eq!(unmap_device(machine, region.driver, device), Ok(()));
        }
        assert_eq!(machine.freed(), 2, "by its driver's end: {by_end}");
        assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
    }
}

/// A carve its driver let go of lasts until its unit confirms the device lost it.
#[test]
fn a_carve_let_go_of_lives_until_its_unit_confirms_it_gone() {
    let machine = Machine::new();
    let driver = process();
    let made = create_dma(
        machine,
        driver,
        machine.blind(),
        1,
        (0, DmaAccess::ReadWrite, DmaCaching::Coherent),
        &mut Unpublished,
    )
    .expect("carved");
    machine.confirms(false);
    drop(unmap(machine, driver, made.base_va, &mut Unpublished).expect("unmapped"));
    assert_eq!((lives(driver, made.id), machine.freed()), (true, 0));
    machine.confirms(true);
    retry_unconfirmed(machine, driver);
    assert_eq!((lives(driver, made.id), machine.freed()), (false, 1));
}

/// A driver whose end its unit cannot confirm leaves what its device may reach
/// out of reuse for good.
#[test]
fn a_driver_s_unconfirmed_end_keeps_what_its_device_may_reach() {
    let machine = Machine::new();
    let region = shared(machine);
    map_device(
        machine,
        region.driver,
        (region.id, 3),
        machine.blind(),
        WRITES,
    )
    .expect("mapped");
    machine.confirms(false);
    assert_eq!(reclaim_process(machine, region.driver), 0);
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 0);
    assert_eq!(
        machine.reserved.load(Ordering::Relaxed),
        0,
        "nothing of it will reach custody"
    );
}

/// Each of a device's contexts has addresses of its own, so what is unmapped is
/// named by both.
#[test]
fn a_region_is_unmapped_from_the_context_named_alone() {
    let machine = Machine::new();
    let region = shared(machine);
    let mapped = [1, 2].map(|context| {
        let custodian = machine.device(context, DmaCoherence::Unsnooped);
        map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped")
    });
    let [first, second] = mapped;
    machine.taken();
    let at = |process, context| device_place(process, context, FIRST);
    assert_eq!(at(region.client, 1), None, "no other process's");
    assert_eq!(at(region.driver, 3), None);
    assert_eq!(device_place(region.driver, 1, FIRST + PAGE), None);
    assert_eq!(at(region.driver, 1), Some(first));
    assert_eq!(at(region.driver, 2), Some(second));
    assert_eq!(
        unmap_device(machine, region.client, first),
        Err(Errno::NotFound)
    );
    assert_eq!(unmap_device(machine, region.driver, first), Ok(()));
    assert_eq!(machine.taken(), [Event::Unmapped(1, FIRST)]);
    assert_eq!(
        next_device_place(region.driver, region.id, None),
        Some(second)
    );
    assert_eq!(
        sync(machine, region.client, region.base, (0, PAGE)),
        Ok(PAGE)
    );
    assert_eq!(
        machine.taken(),
        [Event::Cleaned(region.at[0], PAGE_SIZE)],
        "the other context's device writes it still"
    );
    assert_eq!(unmap_device(machine, region.driver, second), Ok(()));
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);
}

#[test]
fn a_device_mapping_that_could_not_be_filed_is_taken_back() {
    let machine = Machine::new();
    let region = shared(machine);
    machine.full_heap.store(true, Ordering::Relaxed);
    // The registry has room for some before it asks for more.
    let refused = (1..100_000).find_map(|context| {
        let custodian = machine.device(context, DmaCoherence::Snooped);
        let mapped = map_device(machine, region.driver, (region.id, 3), custodian, WRITES);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        mapped.err().map(|err| (context, err))
    });
    let (context, err) = refused.expect("a growth refused");
    assert_eq!(err, Errno::OutOfMemory);
    assert!(machine.taken().contains(&Event::Unmapped(context, FIRST)));
    assert_eq!(device_place(region.driver, context, FIRST), None);
    assert_eq!(reclaim_process(machine, region.driver), 0);
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

/// The kernel reads and writes a region it holds through the caches, which a
/// device that snoops none goes past: one never has it while the other does,
/// nor once such a device may have written it.
#[test]
fn the_kernel_and_a_device_that_snoops_none_never_share_a_region() {
    let fac = WindowFacility::new();
    let machine = Machine::new();
    let (owner, driver) = (process(), process());
    let (base, id) = create(fac, owner, 1, &mut Unpublished).expect("created");
    let hold = kernel_hold(fac, id).expect("held");
    let map_into = |custodian| map_device(machine, driver, (id, 1), custodian, WRITES);
    assert_eq!(map_into(machine.blind()), Err(Errno::Busy));
    let snooping = map_into(machine.device(1, DmaCoherence::Snooped)).expect("through the caches");
    unmap_device(fac, driver, snooping).expect("unmapped");
    drop(hold);
    drop(kernel_hold(fac, id).expect("such a device left nothing behind"));
    let blind = map_into(machine.blind()).expect("mapped once let go");
    assert_eq!(kernel_hold(fac, id).err(), Some(Errno::NotImplemented));
    unmap_device(fac, driver, blind).expect("unmapped");
    assert_eq!(kernel_hold(fac, id).err(), Some(Errno::NotImplemented));
    drop(unmap(fac, owner, base, &mut Unpublished).expect("unmapped"));
    assert_eq!(fac.inner.frees.lock().unwrap().len(), 1);
}

/// Bytes are settled only where a device goes past the caches to them, in the
/// chunks they lie in and no others.
#[test]
fn what_a_device_wrote_is_settled_where_it_lies() {
    let machine = Machine::new();
    let region = shared(machine);
    let settle = |span| sync(machine, region.client, region.base, span);
    assert_eq!(settle((0, 3 * PAGE)), Ok(3 * PAGE));
    let custodian = machine.blind();
    map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped");
    machine.taken();
    let near = usize::try_from(PAGE / 2).expect("small");
    for (span, pieces) in [
        (
            (PAGE + PAGE / 2, PAGE),
            std::vec![(region.at[0] + PAGE + PAGE / 2, near), (region.at[1], near)],
        ),
        ((0, 1), std::vec![(region.at[0], 1)]),
        ((2 * PAGE, PAGE), std::vec![(region.at[1], PAGE_SIZE)]),
        ((3 * PAGE, 0), std::vec![]),
    ] {
        assert_eq!(settle(span), Ok(span.1), "{span:?}");
        let cleaned: Vec<Event> = pieces
            .into_iter()
            .map(|(phys, len)| Event::Cleaned(phys, len))
            .collect();
        assert_eq!(machine.taken(), cleaned, "{span:?}");
    }
    for span in [(3 * PAGE, 1), (0, 3 * PAGE + 1), (u64::MAX, 2)] {
        assert_eq!(settle(span), Err(Errno::LengthOutOfRange), "{span:?}");
    }
    assert_eq!(
        sync(machine, region.driver, region.base, (0, PAGE)),
        Err(Errno::NotFound),
        "no other process's mapping"
    );
    machine.refuse_clean.store(true, Ordering::Relaxed);
    assert_eq!(settle((0, PAGE)), Err(Errno::BadAddress));
    assert_eq!(reclaim_process(machine, region.driver), 0);
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2, "each settling gave its hold back");
}

/// A carve its processes cache is settled for the device it was made for by whichever of
/// them drew in it. Where the device snoops, or none of them caches it, there is nothing
/// to settle.
#[test]
fn a_carve_its_processes_cache_is_settled_for_its_own_device() {
    for (coherence, caching, settles) in [
        (DmaCoherence::Unsnooped, DmaCaching::Settled, true),
        (DmaCoherence::Unsnooped, DmaCaching::Coherent, false),
        (DmaCoherence::Snooped, DmaCaching::Settled, false),
    ] {
        let machine = Machine::new();
        let (driver, presenter) = (process(), process());
        let made = create_dma(
            machine,
            driver,
            machine.device(1, coherence),
            2,
            (0, DmaAccess::ReadWrite, caching),
            &mut Unpublished,
        )
        .expect("carved");
        let (base, _) =
            map(machine, presenter, made.id, usize::MAX, &mut Unpublished).expect("mapped");
        machine.taken();
        for (process, base) in [(presenter, base), (driver, made.base_va)] {
            assert_eq!(sync(machine, process, base, (PAGE, PAGE)), Ok(PAGE));
            let cleaned = settles.then_some(Event::Cleaned(DRAWN_AT + PAGE, PAGE_SIZE));
            let wanted: Vec<Event> = cleaned.into_iter().collect();
            assert_eq!(machine.taken(), wanted, "{coherence:?} {caching:?}");
        }
        assert_eq!(reclaim_process(machine, presenter), 0);
        drop(unmap(machine, driver, made.base_va, &mut Unpublished).expect("unmapped"));
        assert_eq!(machine.freed(), 1);
    }
}

/// A device's writes lie past the caches however long it is gone: its driver
/// may let the region go, or end, before the client settles them. Regression:
/// settling was over as soon as the device lost the region, so the client read
/// what the caches had held.
#[test]
fn what_a_device_wrote_is_settled_after_it_is_gone() {
    for by_end in [false, true] {
        let machine = Machine::new();
        let region = shared(machine);
        let custodian = machine.blind();
        let device =
            map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped");
        if by_end {
            assert_eq!(reclaim_process(machine, region.driver), 0);
        } else {
            assert_eq!(unmap_device(machine, region.driver, device), Ok(()));
        }
        machine.taken();
        assert_eq!(
            sync(machine, region.client, region.base, (PAGE, 2 * PAGE)),
            Ok(2 * PAGE)
        );
        assert_eq!(
            machine.taken(),
            [
                Event::Cleaned(region.at[0] + PAGE, PAGE_SIZE),
                Event::Cleaned(region.at[1], PAGE_SIZE)
            ],
            "by its driver's end: {by_end}"
        );
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    }
}

/// One call does a bounded part of a long range, saying how much, however many
/// chunks the region came in.
#[test]
fn a_long_range_is_settled_a_bounded_part_at_a_time() {
    let machine = Machine::new();
    let (owner, driver) = (process(), process());
    let (base, id) = create(machine, owner, LONG, &mut Unpublished).expect("created");
    let pages = LONG;
    map_device(machine, driver, (id, pages), machine.blind(), WRITES).expect("mapped");
    machine.taken();
    let len = pages * PAGE;
    let mut at = 0;
    let mut calls = Vec::new();
    while at < len {
        let done = sync(machine, owner, base, (at, len - at)).expect("settled");
        assert!(done > 0);
        calls.push(done);
        at += done;
    }
    let turn = SYNC_BYTES as u64;
    assert_eq!(calls, [turn, turn, turn / 2]);
    assert_eq!(reclaim_process(machine, driver), 0);
    assert_eq!(reclaim_process(machine, owner), 0);
}

/// Two turns at the caches and half a third, in two chunks.
const LONG: u64 = 5 * SYNC_BYTES as u64 / PAGE / 2;

/// However many pieces the allocator found a region in, a call reaches a
/// bounded number of them, each where its bytes lie.
#[test]
fn a_scattered_range_is_settled_a_bounded_number_of_pieces_at_a_time() {
    let machine = Machine::new();
    machine.scattered.store(true, Ordering::Relaxed);
    let (owner, driver) = (process(), process());
    let pages = 40;
    let (base, id) = create(machine, owner, pages, &mut Unpublished).expect("created");
    map_device(machine, driver, (id, pages), machine.blind(), WRITES).expect("mapped");
    machine.taken();
    let (mut at, end) = (PAGE / 2, pages * PAGE);
    let mut calls = Vec::new();
    while at < end {
        let done = sync(machine, owner, base, (at, end - at)).expect("settled");
        let cleaned = machine.taken();
        calls.push(cleaned.len());
        let to = at + done;
        for event in cleaned {
            let len = usize::try_from(PAGE - at % PAGE).expect("small");
            let phys = DRAWN_AT + at / PAGE * APART + at % PAGE;
            assert_eq!(event, Event::Cleaned(phys, len));
            at += len as u64;
        }
        assert_eq!(at, to, "what it says it did");
    }
    assert_eq!(calls, [SYNC_PIECES, SYNC_PIECES, 40 - 2 * SYNC_PIECES]);
    assert_eq!(reclaim_process(machine, driver), 0);
    assert_eq!(reclaim_process(machine, owner), 0);
}

/// Where each byte of a region lies is found by its chunks' own starts: the
/// same answer a walk over every chunk before it gives.
#[test]
fn a_region_s_bytes_are_found_where_a_walk_from_its_start_finds_them() {
    let mut start = 0;
    let chunks: Vec<SharedChunk> = [4, 1, 1, 2, 3, 1, 8]
        .into_iter()
        .zip(0..)
        .map(|(pages, n)| {
            let chunk = SharedChunk {
                phys_base: DRAWN_AT + n * APART,
                order: 3,
                pages,
                start,
            };
            start += pages;
            chunk
        })
        .collect();
    let walked = |bytes: &Range<u64>| {
        let mut found: Vec<(u64, usize)> = Vec::new();
        let mut before = 0;
        for chunk in &chunks {
            for at in (0..chunk.pages * PAGE).step_by(PAGE_SIZE / 2) {
                if bytes.contains(&(before + at)) {
                    match found.last_mut() {
                        Some((phys, len)) if *phys + *len as u64 == chunk.phys_base + at => {
                            *len += PAGE_SIZE / 2;
                        }
                        _ => found.push((chunk.phys_base + at, PAGE_SIZE / 2)),
                    }
                }
            }
            before += chunk.pages * PAGE;
        }
        found
    };
    let halves = 2 * start;
    for from in 0..=halves {
        for to in from..=halves {
            let bytes = from * PAGE / 2..to * PAGE / 2;
            let found: Vec<(u64, usize)> = pieces(&chunks, bytes.clone()).collect();
            assert_eq!(found, walked(&bytes), "{bytes:?}");
        }
    }
}

/// A region is as long as its client made it, so cleaning one for a device
/// gives the CPU up between turns to whoever is owed it. Regression: a call
/// cleaned a whole region on a CPU no other task could have.
#[test]
fn a_long_region_is_cleaned_for_a_device_in_turns() {
    let machine = Machine::new();
    let region = create(machine, process(), LONG, &mut Unpublished).expect("created");
    let driver = process();
    crate::test_boot::claim_scheduler();
    let cpu = crate::test_boot::claim_cpu();
    crate::test_boot::run_claim_on(cpu);
    *machine.owed.lock().unwrap() = Some(cpu);
    crate::test_boot::with_park_probe(
        cpu,
        |_| {},
        |probe| {
            map_device(machine, driver, (region.1, LONG), machine.blind(), WRITES).expect("mapped");
            assert_eq!(probe.parks(), 3);
        },
    );
    let turns: Vec<Event> = machine
        .taken()
        .into_iter()
        .filter(|event| matches!(event, Event::Cleaned(..)))
        .collect();
    assert_eq!(
        turns,
        [
            Event::Cleaned(DRAWN_AT, SYNC_BYTES),
            Event::Cleaned(DRAWN_AT + SYNC_BYTES as u64, SYNC_BYTES),
            Event::Cleaned(DRAWN_AT + APART, SYNC_BYTES / 2)
        ]
    );
    assert_eq!(reclaim_process(machine, driver), 0);
}

/// Other threads may let a region go as its bytes are settled: the frames stay
/// the region's until that is done.
#[test]
fn a_region_let_go_as_it_is_settled_is_freed_after() {
    let machine = Machine::new();
    let region = shared(machine);
    let device = map_device(
        machine,
        region.driver,
        (region.id, 3),
        machine.blind(),
        WRITES,
    )
    .expect("mapped");
    machine.taken();
    *machine.in_clean.lock().unwrap() = Some(Box::new(move || {
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("the client's"));
        unmap_device(machine, region.driver, device).expect("the driver's");
    }));
    assert_eq!(
        sync(machine, region.client, region.base, (0, 3 * PAGE)),
        Ok(3 * PAGE)
    );
    assert_eq!(
        machine.taken(),
        [
            Event::Cleaned(region.at[0], 2 * PAGE_SIZE),
            Event::Unmapped(1, FIRST),
            Event::Cleaned(region.at[1], PAGE_SIZE),
            Event::Freed(region.at[0]),
            Event::Freed(region.at[1])
        ]
    );
}

/// While its unit takes a mapping back the device may reach the region still:
/// it is found there, no second call takes it, and one the unit cannot confirm
/// stays. Regression: it was taken off the books first, so a revocation landing
/// then found nothing and let the driver live on with it.
#[test]
fn a_mapping_being_taken_back_is_found_there_until_it_is_gone() {
    for confirmed in [true, false] {
        let machine = Machine::new();
        let region = shared(machine);
        let custodian = machine.blind();
        let device =
            map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped");
        machine.confirms(confirmed);
        let seen: &'static Mutex<Vec<Result<(), Errno>>> = crate::forever(Box::default());
        machine.as_it_unmaps(Box::new(move || {
            let found = next_device_place(region.driver, region.id, None);
            assert_eq!(found, Some(device));
            let again = unmap_device(machine, region.driver, device);
            seen.lock().unwrap().push(again);
        }));
        let gone = unmap_device(machine, region.driver, device);
        assert_eq!(*seen.lock().unwrap(), [Err(Errno::Busy)]);
        if !confirmed {
            assert_eq!(gone, Err(Errno::DeviceFault));
            machine.confirms(true);
            assert_eq!(unmap_device(machine, region.driver, device), Ok(()));
        }
        assert_eq!(next_device_place(region.driver, region.id, None), None);
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
        assert_eq!(machine.freed(), 2, "confirmed at once: {confirmed}");
        assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
    }
}

/// A driver may end while another task takes a region back from its device:
/// what the mapping held is given back once, by whichever took it off the
/// books.
#[test]
fn a_driver_s_end_amid_an_unmap_gives_the_mapping_back_once() {
    let machine = Machine::new();
    let region = shared(machine);
    let custodian = machine.blind();
    let device =
        map_device(machine, region.driver, (region.id, 3), custodian, WRITES).expect("mapped");
    machine.as_it_unmaps(Box::new(move || {
        assert_eq!(reclaim_process(machine, region.driver), 0);
    }));
    assert_eq!(unmap_device(machine, region.driver, device), Ok(()));
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
    assert_eq!(machine.freed(), 0, "its client maps it still");
    drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);
}

/// A unit gives an address out again before the call that freed it is done:
/// what is mapped there next is no part of what that call, or anyone who found
/// the old mapping, takes.
#[test]
fn an_address_given_out_again_is_another_mapping_s() {
    let machine = Machine::new();
    let (old, new) = (shared(machine), shared(machine));
    let driver = old.driver;
    let give = move |region: Shared| {
        map_device(machine, driver, (region.id, 3), machine.blind(), WRITES).expect("mapped")
    };
    let first = give(old);
    machine.as_it_unmaps(Box::new(move || {
        give(new);
    }));
    assert_eq!(unmap_device(machine, driver, first), Ok(()));
    let second = next_device_place(driver, new.id, None).expect("mapped still");
    assert_eq!(second.device_addr(), first.device_addr());
    assert_eq!(device_place(driver, 1, FIRST), Some(second));
    assert_eq!(
        unmap_device(machine, driver, first),
        Err(Errno::NotFound),
        "what was there is gone"
    );
    assert_eq!(next_device_place(driver, new.id, None), Some(second));
    assert_eq!(unmap_device(machine, driver, second), Ok(()));
    for region in [old, new] {
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    }
    assert_eq!(machine.freed(), 4);
}

/// Each mapping of one region in one device is found in turn, so a walk takes
/// them all whatever becomes of any.
#[test]
fn every_mapping_of_a_region_is_found_in_turn() {
    let machine = Machine::new();
    let (wanted, other) = (shared(machine), shared(machine));
    let driver = wanted.driver;
    let give = |region: Shared, context| {
        let custodian = machine.device(context, DmaCoherence::Snooped);
        map_device(machine, driver, (region.id, 3), custodian, WRITES).expect("mapped")
    };
    let mut mine: Vec<DevicePlace> = Vec::new();
    for context in [2, 1, 3] {
        mine.push(give(wanted, context));
        give(other, context);
    }
    mine.sort_unstable();
    let mut found: Vec<DevicePlace> = Vec::new();
    while let Some(place) = next_device_place(driver, wanted.id, found.last().copied()) {
        found.push(place);
    }
    assert_eq!(found, mine);
    assert_eq!(reclaim_process(machine, driver), 0);
    assert_eq!(next_device_place(driver, other.id, None), None);
    for region in [wanted, other] {
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    }
    assert_eq!(machine.freed(), 4);
}

/// What a device's unit could not confirm it lost is asked again once it may:
/// each is freed then, one still unconfirmed waits for the next, and one never
/// taken back stays the device's, as another driver's does. Regression: nothing
/// asked again until its driver ended, though its reset had stopped everything
/// the device began.
#[test]
fn what_a_unit_could_not_confirm_gone_is_asked_again() {
    let machine = Machine::new();
    let [kept, first, second, theirs] = [(); 4].map(|()| shared(machine));
    let driver = kept.driver;
    let give = |driver, region: Shared| {
        map_device(machine, driver, (region.id, 3), machine.blind(), WRITES).expect("mapped")
    };
    let places = [kept, first, second].map(|region| give(driver, region));
    let left = give(theirs.driver, theirs);
    machine.confirms(false);
    for (driver, place) in [
        (driver, places[1]),
        (driver, places[2]),
        (theirs.driver, left),
    ] {
        let taken = unmap_device(machine, driver, place);
        assert_eq!(taken, Err(Errno::DeviceFault));
    }
    for region in [first, second] {
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    }
    assert_eq!(machine.freed(), 0);

    machine.as_it_unmaps(Box::new(|| machine.confirms(true)));
    machine.taken();
    retry_unconfirmed(machine, driver);
    let asked = places[1..].iter().map(|place| place.device_addr());
    let asked: Vec<Event> = asked.map(|at| Event::Unmapped(1, at)).collect();
    let log = machine.taken();
    assert_eq!(log[..2], asked, "the first unconfirmed again");
    assert_eq!(log[2..], second.at.map(Event::Freed), "the second is gone");
    retry_unconfirmed(machine, driver);
    let mut rest = std::vec![asked[0].clone()];
    rest.extend(first.at.map(Event::Freed));
    assert_eq!(machine.taken(), rest);
    retry_unconfirmed(machine, driver);
    assert!(machine.taken().is_empty(), "nothing is left to ask");
    let held = next_device_place(driver, kept.id, None);
    assert_eq!(held, Some(places[0]), "nobody asked for it");
    for region in [kept, theirs] {
        assert_eq!(reclaim_process(machine, region.driver), 0);
        drop(unmap(machine, region.client, region.base, &mut Unpublished).expect("unmapped"));
    }
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

/// A region a driver carved for its device and let go of is freed once its unit
/// confirms the device lost it, and by its driver's end at the latest; till then
/// nobody maps it again. Regression: its frames were kept for good.
#[test]
fn a_carve_its_unit_could_not_confirm_gone_is_freed_once_it_can() {
    for by_end in [false, true] {
        let machine = Machine::new();
        let driver = process();
        let access = DmaAccess::ReadWrite;
        let made = create_dma(
            machine,
            driver,
            machine.blind(),
            3,
            (0, access, DmaCaching::Coherent),
            &mut Unpublished,
        )
        .expect("carved");
        machine.confirms(false);
        drop(unmap(machine, driver, made.base_va, &mut Unpublished).expect("unmapped"));
        assert_eq!(machine.freed(), 0);
        assert_eq!(
            map(machine, process(), made.id, usize::MAX, &mut Unpublished),
            Err(Errno::PermissionDenied)
        );
        machine.confirms(true);
        if by_end {
            assert_eq!(reclaim_process(machine, driver), 0);
        } else {
            retry_unconfirmed(machine, driver);
        }
        assert_eq!(machine.freed(), 2, "by its driver's end: {by_end}");
        assert!(!exists(made.id));
        assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
    }
}

/// A driver may end while its unit is still being asked for a carve the last
/// process to map it let go: that end finds it, and has it freed. Regression: it
/// was filed only once the unit had answered, after the end had looked, and its
/// frames were kept for good.
#[test]
fn a_driver_s_end_finds_the_carve_its_unit_is_being_asked_for() {
    let machine = Machine::new();
    let (driver, client) = (process(), process());
    let access = DmaAccess::ReadWrite;
    let made = create_dma(
        machine,
        driver,
        machine.blind(),
        3,
        (0, access, DmaCaching::Coherent),
        &mut Unpublished,
    )
    .expect("carved");
    let (base, _) = map(machine, client, made.id, usize::MAX, &mut Unpublished).expect("mapped");
    drop(unmap(machine, driver, made.base_va, &mut Unpublished).expect("unmapped"));
    machine.confirms(false);
    machine.as_it_unmaps(Box::new(move || {
        machine.confirms(true);
        assert_eq!(reclaim_process(machine, driver), 0);
    }));
    drop(unmap(machine, client, base, &mut Unpublished).expect("unmapped"));
    assert_eq!(machine.freed(), 2);
    assert!(!exists(made.id));
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}

/// A carve there is no room to file is taken back and freed all the same.
#[test]
fn a_carve_let_go_on_a_full_heap_is_freed() {
    let machine = Machine::new();
    let driver = process();
    let access = DmaAccess::ReadWrite;
    let made = create_dma(
        machine,
        driver,
        machine.blind(),
        3,
        (0, access, DmaCaching::Coherent),
        &mut Unpublished,
    )
    .expect("carved");
    let unmapped = unmap(machine, driver, made.base_va, &mut Unpublished).expect("unmapped");
    crate::test_alloc::refuse_allocations_on_current_thread(true);
    drop(unmapped);
    assert_eq!(machine.freed(), 2);
    assert!(!exists(made.id));
    assert_eq!(machine.reserved.load(Ordering::Relaxed), 0);
}
