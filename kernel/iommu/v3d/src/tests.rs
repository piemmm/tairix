extern crate std;

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::vec::Vec;

use tairix_arch_api::{ResetError, TableFrame, PAGE_TABLE_ENTRIES};
use tairix_kernel_iommu_api::conformance::{self, Fixture, TranslationProbe};
use tairix_kernel_iommu_api::hostmem::HostFrames;
use tairix_kernel_iommu_api::{Domain, TABLE_BYTES, UNBOUNDED_BUS};

use super::*;
use crate::model::{CapReading, Event, Gmp, Model, Phase, View, NEVER, STRAY};
use crate::table::{BIGPAGE, SUPERPAGE};

/// A clock a microsecond further on at each reading.
struct Ticks(AtomicU64);

impl Clock for Ticks {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(1_000, Ordering::Relaxed)
    }
}

/// A clock standing still until the model has served `at` register reads,
/// then far past any bound: the CPU taken away between one poll and the
/// next.
struct Stall<'m> {
    model: &'m Model<'m>,
    at: AtomicUsize,
}

impl Clock for Stall<'_> {
    fn now_ns(&self) -> u64 {
        if self.model.state().reads >= self.at.load(Ordering::Relaxed) {
            1 << 62
        } else {
            0
        }
    }
}

/// Frames handing out `frames`' blocks, counting each freed block that held
/// anything but zeroes.
struct Inspected<'f> {
    frames: &'f HostFrames,
    dirty: AtomicUsize,
}

impl PageTableFrames for Inspected<'_> {
    fn alloc_table(&self) -> Option<TableFrame> {
        self.frames.alloc_table()
    }

    fn table_at(&self, phys: u64) -> Option<*mut [u64; PAGE_TABLE_ENTRIES]> {
        self.frames.table_at(phys)
    }

    fn alloc_table_under(&self, ceiling: u64) -> Option<TableFrame> {
        self.frames.alloc_table_under(ceiling)
    }

    fn free_table(&self, phys: u64) {
        self.frames.free_table(phys);
    }

    fn alloc_block(&self, order: u32, ceiling: u64) -> Option<u64> {
        self.frames.alloc_block(order, ceiling)
    }

    fn block_at(&self, phys: u64, order: u32) -> Option<*mut u64> {
        self.frames.block_at(phys, order)
    }

    fn free_block(&self, phys: u64, order: u32) {
        let mut held = std::vec![0u8; TABLE_BYTES << order];
        if self.frames.read_bytes(phys, &mut held) && held.iter().any(|&byte| byte != 0) {
            self.dirty.fetch_add(1, Ordering::Relaxed);
        }
        self.frames.free_block(phys, order);
    }
}

/// Frames as a machine with memory past the unit's reach hands them out:
/// from `top` first, from `below` only for what must lie below a ceiling
/// `top`'s frames all pass.
struct TopFirst<'f> {
    top: HostFrames,
    below: &'f HostFrames,
}

impl PageTableFrames for TopFirst<'_> {
    fn alloc_table(&self) -> Option<TableFrame> {
        self.top.alloc_table()
    }

    fn alloc_table_under(&self, ceiling: u64) -> Option<TableFrame> {
        self.top
            .alloc_table_under(ceiling)
            .or_else(|| self.below.alloc_table_under(ceiling))
    }

    fn table_at(&self, phys: u64) -> Option<*mut [u64; PAGE_TABLE_ENTRIES]> {
        self.top
            .table_at(phys)
            .or_else(|| self.below.table_at(phys))
    }

    fn free_table(&self, phys: u64) {
        self.top.free_table(phys);
        self.below.free_table(phys);
    }

    fn alloc_block(&self, order: u32, ceiling: u64) -> Option<u64> {
        self.top
            .alloc_block(order, ceiling)
            .or_else(|| self.below.alloc_block(order, ceiling))
    }

    fn block_at(&self, phys: u64, order: u32) -> Option<*mut u64> {
        self.top
            .block_at(phys, order)
            .or_else(|| self.below.block_at(phys, order))
    }

    fn free_block(&self, phys: u64, order: u32) {
        self.top.free_block(phys, order);
        self.below.free_block(phys, order);
    }
}

const LINE: ResetLine = ResetLine::new(0);
const PAGES: [u64; 2] = [0x8000_0000, 0x8000_1000];
const FRAMES_AT: u64 = 0x1000_0000;
const PAGE: u64 = IO_PAGE_SIZE;
/// A domain's aperture here: tables kept small enough to interpret.
const DOMAIN: u64 = 8 * MIB;

fn unit<'f>(model: &'f Model<'f>, clock: &'f Ticks) -> V3dUnit<'f, View<'f>> {
    V3dUnit::new(
        model.pages(),
        model.frames(),
        model,
        clock,
        model,
        LINE,
        UNBOUNDED_BUS,
    )
    .expect("take the unit over")
}

fn faults(unit: &dyn IommuUnit) -> Vec<Fault> {
    let mut seen = Vec::new();
    unit.drain_faults(&mut |fault| seen.push(fault));
    seen
}

/// The registers a repointing writes, where the cap shrinks or stays, and
/// where it grows.
const SHRINKS: [Event; 3] = [
    Event::Point(MMU_ADDR_CAP),
    Event::Point(MMU_PT_PA_BASE),
    Event::Point(MMU_ILLEGAL_ADDR),
];
const GROWS: [Event; 3] = [
    Event::Point(MMU_PT_PA_BASE),
    Event::Point(MMU_ILLEGAL_ADDR),
    Event::Point(MMU_ADDR_CAP),
];
const CLEAN: [Event; 2] = [Event::Flush, Event::Clear];

/// What the model logged since last asked, cleared.
fn taken(model: &Model<'_>) -> Vec<Event> {
    core::mem::take(&mut model.state().log)
}

fn table_of(unit: &V3dUnit<'_, View<'_>>, domain: DomainId) -> u64 {
    unit.domains
        .with(domain.0, |context| Ok(context.table.phys()))
        .expect("a live domain")
}

#[test]
fn the_unit_passes_the_conformance_suite_on_its_one_stream() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().expect("a clocked GPU resets");
    conformance::run_all(
        &unit,
        &model,
        &Fixture {
            streams: [STREAM, STREAM],
            pages: PAGES,
            aperture: MIB * 4,
        },
    );
    assert_eq!(
        frames.live_blocks(),
        2,
        "only the blocked table and its page remain"
    );
}

#[test]
fn a_held_gpu_has_no_register_touched() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "a held GPU reaches nothing"
    );
    unit.sync(domain).unwrap();
    assert!(faults(&unit).is_empty());
    unit.block(STREAM).unwrap();
    unit.unmap(domain, PAGE, PAGE).unwrap();
    unit.destroy_domain(domain).unwrap();
    assert_eq!(
        model.state().log,
        [Event::Hold],
        "held from take-over, never touched"
    );
}

#[test]
fn a_reset_without_a_clock_refuses_and_leaves_the_gpu_held() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    model.state().faults.unclocked = true;
    assert_eq!(unit.reset_master(), Err(IommuError::Hardware));
    assert_eq!(model.state().phase, Phase::Held);
    model.state().faults.unclocked = false;
    assert_eq!(unit.reset_master(), Ok(()), "a clock restored resets");
}

#[test]
fn a_gpu_reaching_less_than_the_unit_promised_is_held() {
    for widths in [(1, 2), (2, 1)] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        model.state().widths = widths;
        assert_eq!(unit.reset_master(), Err(IommuError::Hardware), "{widths:?}");
        assert_eq!(model.state().phase, Phase::Held);
    }
}

/// A 36-bit MMU's width field.
const NAMES_36_BITS: (u32, u32) = (6, 2);

/// Frames past 4 GiB are mapped once the MMU has said it names them, through a
/// domain made before it did as through one made after.
#[test]
fn frames_past_four_gib_are_mapped_once_the_mmu_says_it_names_them() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    model.state().widths = NAMES_36_BITS;
    let past = 1u64 << 32;
    let run = |phys| [FrameRun { phys, order: 0 }];
    let mut before = Domain::new(&unit, &[], &[], DOMAIN).unwrap();
    assert_eq!(
        before.map(&run(past), 0, Access::READ_WRITE),
        Err(IommuError::OutOfRange),
        "the unit promises no more before its GPU is clocked"
    );
    unit.reset_master().unwrap();
    let mut after = Domain::new(&unit, &[], &[], DOMAIN).unwrap();
    for domain in [&mut before, &mut after] {
        let iova = domain
            .map(&run((1 << 36) - PAGE), 0, Access::READ_WRITE)
            .expect("the last page it names");
        assert_eq!(
            domain.map(&run(1 << 36), 0, Access::READ_WRITE),
            Err(IommuError::OutOfRange)
        );
        domain.attach(STREAM).unwrap();
        assert_eq!(
            model.access(STREAM, iova + 0x123, true),
            Some((1 << 36) - PAGE + 0x123)
        );
        domain.detach(STREAM).unwrap();
    }
}

/// An entry names 36 bits, so an MMU saying it names more is held to those.
#[test]
fn an_mmu_naming_more_than_an_entry_holds_is_held_to_the_entry() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    model.state().widths = (10, 2);
    unit.reset_master().unwrap();
    assert_eq!(unit.profile().reach.output_limit(), 1 << 36);
}

/// Frames may be mapped anywhere the MMU once said it names, so one naming less
/// at a later reset is held.
#[test]
fn an_mmu_naming_less_than_it_did_is_held() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    model.state().widths = NAMES_36_BITS;
    unit.reset_master().unwrap();
    unit.reset_master().expect("as wide as it was");
    model.state().widths = (2, 2);
    assert_eq!(unit.reset_master(), Err(IommuError::Hardware));
    assert_eq!(model.state().phase, Phase::Held);
}

#[test]
fn a_reset_brings_the_gpu_up_translating_through_no_domain() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    {
        let state = model.state();
        assert_eq!(
            state.log,
            [
                [Event::Hold, Event::Hold, Event::Release].as_slice(),
                &SHRINKS,
                &CLEAN,
                &[Event::Open]
            ]
            .concat(),
            "pointed and cleaned before its traffic is opened"
        );
    }
    assert_eq!(model.access(STREAM, PAGE, false), None);
    let reported = faults(&unit);
    assert_eq!(
        reported.as_slice(),
        [Fault {
            stream: STREAM,
            iova: PAGE,
            direction: None,
            reason: FaultReason::Blocked,
        }]
    );
    assert_eq!(
        model.state().redirected,
        [unit.blocked.fault.phys()],
        "an access with no domain current reaches the blocked page"
    );
}

/// A refused write with no domain current lands in the blocked table's page,
/// which a reset scrubs while the GPU is held, so no later owner's GPU reads
/// what it left.
#[test]
fn a_reset_scrubs_what_refused_writes_left_in_the_blocked_page() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let page = unit.blocked.fault.phys();
    assert_eq!(model.access(STREAM, PAGE + 0x40, true), None);
    let mut landed = [0u8; 4];
    assert!(frames.read_bytes(page + 0x40, &mut landed));
    assert_eq!(landed, STRAY, "the refused write landed in the page");
    unit.reset_master().unwrap();
    let mut left = [0xFF_u8; TABLE_BYTES];
    assert!(frames.read_bytes(page, &mut left));
    assert!(left.iter().all(|&byte| byte == 0), "the page was scrubbed");
    assert_eq!(model.seen(page + 0x40), Some(0), "and written back");
}

/// A domain's own page takes the refused writes of the GPU while it is
/// current, and is scrubbed before it goes back to the frames, which hand
/// out memory that held descriptors only.
#[test]
fn a_domain_s_page_is_scrubbed_before_it_is_freed() {
    let frames = HostFrames::new(FRAMES_AT);
    let inspected = Inspected {
        frames: &frames,
        dirty: AtomicUsize::new(0),
    };
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = V3dUnit::new(
        model.pages(),
        &inspected,
        &model,
        &clock,
        &model,
        LINE,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    unit.block(STREAM).unwrap();
    unit.destroy_domain(domain).unwrap();
    assert_eq!(
        inspected.dirty.load(Ordering::Relaxed),
        0,
        "a freed page held what the GPU wrote"
    );
}

/// A switch repoints the MMU with the GPU's traffic flowing and cleans its
/// cache before the TLB, which refills through it, never cycling the memory
/// bridge: a cap that shrinks or stays is written before the table, one that
/// grows after it.
#[test]
fn a_switch_repoints_and_cleans_without_cycling_the_bridge() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (small, large) = (
        unit.create_domain(2 * PAGE).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.map(large, PAGE, PAGES[1], PAGE, Access::READ_WRITE)
        .unwrap();
    taken(&model);
    unit.attach(STREAM, large).unwrap();
    assert_eq!(
        taken(&model),
        [GROWS.as_slice(), &CLEAN].concat(),
        "from the blocked table's cap"
    );
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[1]));
    assert_eq!(
        unit.attach(STREAM, small),
        Err(IommuError::StreamBusy),
        "an attach takes a stream only from none"
    );
    unit.switch(STREAM, small).unwrap();
    assert_eq!(taken(&model), [SHRINKS.as_slice(), &CLEAN].concat());
    assert_eq!(model.access(STREAM, PAGE, false), None);
    unit.block(STREAM).unwrap();
    assert_eq!(
        taken(&model),
        [SHRINKS.as_slice(), &CLEAN].concat(),
        "an equal cap first too"
    );
    assert_eq!(model.state().phase, Phase::Open, "the bridge never stopped");
}

/// A driver may start its GPU while a switch repoints the MMU: no walk
/// between the writes reads past the table it is in, whichever way the cap
/// moves, and a GPU still busy after the clean is stopped there.
#[test]
fn a_switch_its_gpu_races_walks_no_table_past_its_end() {
    for grows in [false, true] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        unit.reset_master().unwrap();
        let (small, large) = (
            unit.create_domain(2 * PAGE).unwrap(),
            unit.create_domain(DOMAIN).unwrap(),
        );
        let (from, to) = if grows {
            (small, large)
        } else {
            (large, small)
        };
        unit.attach(STREAM, from).unwrap();
        // Past the small domain's table, inside the large one's cap.
        model.state().race = Some(8 * MIB);
        assert_eq!(
            unit.switch(STREAM, to),
            Err(IommuError::Hardware),
            "busy past the clean, it is stopped and drained"
        );
        assert_eq!(model.state().phase, Phase::Released);
        unit.destroy_domain(from)
            .expect("drained, nothing reaches it");
        unit.destroy_domain(to).expect("nor this");
        assert_eq!(unit.reset_master(), Ok(()));
    }
}

/// Stopping the bridge once the GPU has worked corrupts its counts until a
/// reset, so neither a removal nor a switch cycles it: each after the GPU
/// has worked still finds its counts sound and the GPU idle.
#[test]
fn removals_and_switches_after_work_leave_the_gpu_s_counts_sound() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (one, two) = (
        unit.create_domain(DOMAIN).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.map(two, PAGE, PAGES[1], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, one).unwrap();
    taken(&model);
    for round in 0..3 {
        unit.map(one, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
            .unwrap();
        assert_eq!(model.access(STREAM, PAGE, true), Some(PAGES[0]));
        unit.unmap(one, PAGE, PAGE).unwrap();
        assert_eq!(unit.sync(one), Ok(()), "round {round}");
        assert_eq!(model.access(STREAM, PAGE, false), None, "round {round}");
        unit.switch(STREAM, two).unwrap();
        assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[1]));
        unit.switch(STREAM, one).unwrap();
    }
    let state = model.state();
    assert_eq!(state.gmp, Gmp::Sound(0));
    assert_eq!(state.phase, Phase::Open);
    assert!(
        !state
            .log
            .iter()
            .any(|event| matches!(event, Event::Drain | Event::Open)),
        "the bridge was never cycled"
    );
}

/// The TLB refills through the MMU's cache, so a map into the current domain
/// under live traffic is reached once it returns only where the MMU's cache
/// is clean before the TLB is cleared, each waited for: an access between
/// them would refill the TLB with the entry as it was, absent.
#[test]
fn a_map_under_live_traffic_is_reached_once_it_returns() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "absent, and cached so"
    );
    model.state().traffic = Some(PAGE);
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    model.state().traffic = None;
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
}

/// A wait for the caches reads the clock before each poll, so one whose CPU
/// was taken away past its bound polls once more, and finds them clean.
#[test]
fn a_clean_that_lost_the_cpu_past_its_bound_polls_once_more() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Stall {
        model: &model,
        at: AtomicUsize::new(usize::MAX),
    };
    let unit = V3dUnit::new(
        model.pages(),
        &frames,
        &model,
        &clock,
        &model,
        LINE,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    // The CPU is taken away just after the read that sees the flush finish.
    let reads = model.state().reads;
    clock.at.store(reads + 2, Ordering::Relaxed);
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .expect("the caches were clean before the bound was looked at");
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
}

#[test]
fn an_access_past_a_domain_s_reach_faults_and_reaches_its_own_page() {
    for reading in [CapReading::Exclusive, CapReading::Inclusive] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        unit.reset_master().unwrap();
        model.state().cap_reading = reading;
        let small = unit.create_domain(2 * MIB).unwrap();
        let other = unit.create_domain(2 * MIB).unwrap();
        let cap = unit
            .domains
            .with(small.0, |context| Ok(context.cap_mib))
            .unwrap();
        assert_eq!(cap, 3, "the cap fills the table short of a MiB");
        let (own, theirs) = (
            unit.domains
                .with(small.0, |context| Ok(context.fault.phys()))
                .unwrap(),
            unit.domains
                .with(other.0, |context| Ok(context.fault.phys()))
                .unwrap(),
        );
        assert_ne!(own, theirs, "each domain has a page of its own");
        unit.attach(STREAM, small).unwrap();
        // Read either way, the cap leaves the walker inside the table.
        for past in [u64::from(cap) * MIB, u64::from(cap + 1) * MIB] {
            assert_eq!(model.access(STREAM, past, true), None, "{reading:?}");
            assert_eq!(model.state().redirected.last(), Some(&own));
            assert!(faults(&unit)
                .iter()
                .any(|fault| fault.iova == past && fault.reason == FaultReason::Unmapped));
        }
        assert_eq!(
            unit.map(
                small,
                u64::from(cap) * MIB,
                PAGES[0],
                PAGE,
                Access::READ_WRITE
            ),
            Err(IommuError::OutOfRange),
            "nothing is mapped past the cap"
        );
    }
}

#[test]
fn a_write_to_a_read_only_page_is_refused_and_reported_as_one() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
    assert_eq!(model.access(STREAM, PAGE, true), None);
    assert!(faults(&unit).iter().any(|fault| fault.iova == PAGE
        && fault.direction == Some(Direction::Write)
        && fault.reason == FaultReason::Denied));
}

/// Only a write violation says which way the access went: an entry found
/// invalid, or an address past the cap, is reported with no direction, not
/// as a read.
#[test]
fn only_a_write_violation_says_which_way_it_went() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(2 * MIB).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    for (iova, direction) in [
        (PAGE, Some(Direction::Write)),
        (2 * PAGE, None),
        (3 * MIB, None),
    ] {
        assert_eq!(model.access(STREAM, iova, true), None);
        let reported = faults(&unit);
        assert_eq!(
            reported
                .iter()
                .map(|fault| fault.direction)
                .collect::<Vec<_>>(),
            [direction],
            "{iova:#x}"
        );
    }
}

#[test]
fn an_aligned_run_is_marked_whole_and_removed_whole() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let domain = unit.create_domain(DOMAIN).unwrap();
    let (iova, phys) = (4 * MIB, 0x8010_0000);
    unit.map(
        domain,
        iova,
        phys,
        MIB + 64 * 1024 + PAGE,
        Access::READ_WRITE,
    )
    .unwrap();
    let table = table_of(&unit, domain);
    let entry = |page: u64| {
        model
            .seen(table + (iova / PAGE + page) * 4)
            .expect("written back")
    };
    assert_eq!(
        entry(0) & SUPERPAGE,
        SUPERPAGE,
        "a MiB aligned in both spaces"
    );
    assert_eq!(entry(255) & SUPERPAGE, SUPERPAGE);
    assert_eq!(
        entry(255) & FRAME_MASK,
        u32::try_from(phys / PAGE + 255).expect("a frame the entry names"),
        "each names its own page"
    );
    assert_eq!(entry(256) & BIGPAGE, BIGPAGE, "then 64 KiB aligned in both");
    assert_eq!(entry(272) & (SUPERPAGE | BIGPAGE), 0, "then a page alone");
    assert_eq!(
        unit.unmap(domain, iova + PAGE, PAGE),
        Err(IommuError::Split)
    );
    assert_eq!(unit.unmap(domain, iova, MIB - PAGE), Err(IommuError::Split));
    assert_eq!(
        unit.unmap(domain, iova, MIB + 64 * 1024 + PAGE),
        Ok(()),
        "the whole mapping goes"
    );
    assert_eq!(entry(0), 0);
}

const FRAME_MASK: u32 = crate::table::FRAME;

#[test]
fn a_map_into_the_current_domain_cleans_what_the_mmu_cached_of_it_absent() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "absent, and cached so"
    );
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
}

/// A carve's runs are installed under one hold of the domain's table and
/// cleaned from the caches once, however many runs it has.
#[test]
fn a_carve_of_many_runs_into_the_current_domain_cleans_once() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    model.state().log.clear();
    let runs = [
        FrameRun {
            phys: 0x8040_0000,
            order: 2,
        },
        FrameRun {
            phys: 0x8000_2000,
            order: 1,
        },
        FrameRun {
            phys: 0x8000_1000,
            order: 0,
        },
    ];
    unit.map_runs(domain, 4 * MIB, &runs, Access::READ_WRITE)
        .unwrap();
    assert_eq!(model.state().log, [Event::Flush, Event::Clear], "one clean");
    for (at, phys) in [
        (4 * MIB, 0x8040_0000),
        (4 * MIB + 4 * PAGE, 0x8000_2000),
        (4 * MIB + 6 * PAGE, 0x8000_1000),
    ] {
        assert_eq!(model.access(STREAM, at, false), Some(phys));
    }
}

/// A carve whose last run finds its place taken is refused whole: nothing of
/// the runs before it stays.
#[test]
fn a_carve_refused_part_way_leaves_none_of_its_runs() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(
        domain,
        4 * MIB + 2 * PAGE,
        PAGES[0],
        PAGE,
        Access::READ_WRITE,
    )
    .unwrap();
    let runs = [
        FrameRun {
            phys: 0x8000_2000,
            order: 1,
        },
        FrameRun {
            phys: 0x8000_1000,
            order: 0,
        },
    ];
    assert_eq!(
        unit.map_runs(domain, 4 * MIB, &runs, Access::READ_WRITE),
        Err(IommuError::AlreadyMapped)
    );
    let table = table_of(&unit, domain);
    let entry = |page: u64| model.seen(table + (4 * MIB / PAGE + page) * 4);
    assert_eq!(
        [entry(0), entry(1)],
        [Some(0), Some(0)],
        "none of the first run"
    );
    assert_ne!(entry(2), Some(0), "what was mapped there before stays");
}

/// A map, of one run or many, naming memory past the unit's 32 bits of bus
/// address is refused, and writes nothing.
#[test]
fn a_map_reaching_past_the_unit_s_reach_is_refused() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let domain = unit.create_domain(DOMAIN).unwrap();
    let top = 1u64 << OUTPUT_BITS;
    assert_eq!(
        unit.map(domain, PAGE, top - PAGE, 2 * PAGE, Access::READ_WRITE),
        Err(IommuError::OutOfRange)
    );
    assert_eq!(
        unit.map_runs(
            domain,
            PAGE,
            &[FrameRun {
                phys: top,
                order: 0
            }],
            Access::READ_WRITE
        ),
        Err(IommuError::OutOfRange)
    );
    let table = table_of(&unit, domain);
    assert_eq!(
        model.seen(table + 4),
        Some(0),
        "nothing of either was written"
    );
    unit.map(domain, PAGE, top - PAGE, PAGE, Access::READ_WRITE)
        .expect("the last page it names");
}

/// A map whose entries cannot be written back for the walker is refused and
/// takes them back; one whose take-back cannot be written back either is
/// unconfirmed, since the walker may still find what it wrote.
#[test]
fn a_map_whose_entries_cannot_be_written_back_is_refused() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    model.state().refused_write_backs = 1;
    assert_eq!(
        unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE),
        Err(IommuError::Hardware)
    );
    let table = table_of(&unit, domain);
    assert_eq!(model.seen(table + 4), Some(0), "nothing of it stays");
    assert_eq!(model.access(STREAM, PAGE, false), None);
    model.state().refused_write_backs = u32::MAX;
    assert_eq!(
        unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE),
        Err(IommuError::Unconfirmed),
        "its take-back was not written back either"
    );
    model.state().refused_write_backs = 0;
}

fn holds(model: &Model<'_>) -> usize {
    model
        .state()
        .log
        .iter()
        .filter(|&&event| event == Event::Hold)
        .count()
}

/// A GPU still busy after a removal's clean, whose traffic does not drain
/// either, stops beginning accesses but is not held, its registers still
/// reachable: a driver's window onto them must not meet a stopped bridge.
/// Its removals wait for a drain that completes.
#[test]
fn a_sync_whose_gpu_neither_falls_idle_nor_drains_is_unconfirmed_until_it_drains() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    let other = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
    unit.unmap(domain, PAGE, PAGE).unwrap();
    let held = holds(&model);
    {
        let mut state = model.state();
        state.gmp = Gmp::Sound(NEVER);
        state.faults.stalled = true;
    }
    assert_eq!(unit.sync(domain), Err(IommuError::Unconfirmed));
    assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
    assert_eq!(holds(&model), held);
    assert_eq!(model.access(STREAM, PAGE, false), None, "begins no access");
    assert!(faults(&unit).is_empty(), "its registers are still read");
    assert_eq!(
        unit.destroy_domain(domain),
        Err(IommuError::DomainBusy),
        "what it began may still walk it"
    );
    assert_eq!(unit.block(STREAM), Err(IommuError::Unconfirmed));
    assert_eq!(
        unit.switch(STREAM, other),
        Err(IommuError::Hardware),
        "a stopped GPU moves nowhere until reset"
    );
    assert_eq!(
        unit.switch(STREAM, domain),
        Err(IommuError::Hardware),
        "nor stays where it was, as though its traffic ran"
    );
    model.state().faults.stalled = false;
    assert_eq!(unit.sync(domain), Ok(()), "a later drain confirms it");
    unit.destroy_domain(domain)
        .expect("drained, nothing reaches it");
    assert_eq!(unit.reset_master(), Ok(()), "and a reset brings it back");
    assert_eq!(model.state().phase, Phase::Open);
}

#[test]
fn a_cache_that_never_cleans_stops_the_gpu_drained_at_its_switch() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    let held = holds(&model);
    model.state().faults.stuck = true;
    assert_eq!(unit.attach(STREAM, domain), Err(IommuError::Hardware));
    assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
    assert_eq!(holds(&model), held);
    assert!(faults(&unit).is_empty(), "its registers are still read");
    assert_eq!(unit.sync(domain), Ok(()), "drained, nothing reaches it");
    unit.destroy_domain(domain)
        .expect("a failed attach leaves it unattached");
}

/// A switch that falls short once it has begun repointing, its traffic not
/// draining either, may still reach both domains: neither is freed, nor a
/// removal from either confirmed, until a drain completes.
#[test]
fn a_switch_short_of_a_drain_once_repointing_keeps_both_domains() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (one, two) = (
        unit.create_domain(DOMAIN).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.attach(STREAM, one).unwrap();
    {
        let mut state = model.state();
        state.faults.stuck = true;
        state.faults.stalled = true;
    }
    assert_eq!(unit.switch(STREAM, two), Err(IommuError::Unconfirmed));
    for domain in [one, two] {
        assert_eq!(
            unit.destroy_domain(domain),
            Err(IommuError::DomainBusy),
            "{domain:?} may still be walked"
        );
        assert_eq!(unit.sync(domain), Err(IommuError::Unconfirmed));
    }
    assert_eq!(unit.block(STREAM), Err(IommuError::Unconfirmed));
    model.state().faults.stalled = false;
    assert_eq!(unit.sync(one), Ok(()), "a later drain confirms it");
    unit.destroy_domain(one)
        .expect("drained, nothing reaches it");
    unit.destroy_domain(two).expect("nor this");
    model.state().faults.stuck = false;
    assert_eq!(unit.reset_master(), Ok(()));
}

/// The memory bridge is opened only by a reset, once the MMU is set up: one
/// that never restarts refuses the reset and leaves the GPU held.
#[test]
fn a_memory_bridge_that_never_restarts_leaves_a_reset_gpu_held() {
    for restart in [ResetError::NoAnswer, ResetError::Undrained] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        model.state().faults.restart = Err(restart);
        assert_eq!(
            unit.reset_master(),
            Err(IommuError::Hardware),
            "{restart:?}"
        );
        assert_eq!(model.state().phase, Phase::Held, "{restart:?}");
        model.state().faults.restart = Ok(());
        assert_eq!(unit.reset_master(), Ok(()), "{restart:?}");
    }
}

#[test]
fn a_sync_of_the_current_domain_cleans_without_repointing() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
    unit.unmap(domain, PAGE, PAGE).unwrap();
    taken(&model);
    unit.sync(domain).unwrap();
    assert_eq!(taken(&model), CLEAN);
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "the removal was cleaned from the TLB"
    );
}

/// A job's last accesses may be outstanding when its driver releases what it
/// used: the removal is confirmed once they complete, its bridge never
/// stopped under them.
#[test]
fn a_sync_waits_for_the_gpu_s_last_accesses_to_complete() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));
    unit.unmap(domain, PAGE, PAGE).unwrap();
    {
        let mut state = model.state();
        state.gmp = Gmp::Sound(3);
        state.log.clear();
    }
    unit.sync(domain).unwrap();
    {
        let state = model.state();
        assert_eq!(state.gmp, Gmp::Sound(0), "waited out, not stopped under");
        assert_eq!(state.phase, Phase::Open);
        assert_eq!(state.log, CLEAN);
    }
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "the removal was cleaned"
    );
}

#[test]
fn a_switch_waits_for_the_gpu_s_core_and_tfu_to_fall_idle() {
    for (outstanding, tfu_busy) in [(3, 0), (0, 3), (2, 2)] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        unit.reset_master().unwrap();
        let (one, two) = (
            unit.create_domain(DOMAIN).unwrap(),
            unit.create_domain(DOMAIN).unwrap(),
        );
        unit.attach(STREAM, one).unwrap();
        {
            let mut state = model.state();
            state.gmp = Gmp::Sound(outstanding);
            state.tfu_busy = tfu_busy;
            state.log.clear();
        }
        unit.switch(STREAM, two).unwrap();
        let state = model.state();
        assert_eq!(
            (state.gmp, state.tfu_busy),
            (Gmp::Sound(0), 0),
            "waited out, not stopped under: {outstanding} {tfu_busy}"
        );
        assert_eq!(state.log, [SHRINKS.as_slice(), &CLEAN].concat());
    }
}

/// A GPU whose traffic does not fall idle after a removal's clean runs work
/// its driver should have waited for: it is stopped where it is until its
/// owner resets it, which also undoes what the stop did to its counts.
#[test]
fn a_gpu_that_does_not_fall_idle_is_stopped_until_its_owner_resets_it() {
    for (outstanding, tfu_busy) in [(NEVER, 0), (0, NEVER)] {
        let frames = HostFrames::new(FRAMES_AT);
        let model = Model::new(&frames);
        let clock = Ticks(AtomicU64::new(0));
        let unit = unit(&model, &clock);
        unit.reset_master().unwrap();
        let (one, two) = (
            unit.create_domain(DOMAIN).unwrap(),
            unit.create_domain(DOMAIN).unwrap(),
        );
        unit.map(one, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
            .unwrap();
        unit.attach(STREAM, one).unwrap();
        unit.unmap(one, PAGE, PAGE).unwrap();
        let held = holds(&model);
        {
            let mut state = model.state();
            state.gmp = Gmp::Sound(outstanding);
            state.tfu_busy = tfu_busy;
        }
        assert_eq!(
            unit.sync(one),
            Ok(()),
            "drained, nothing it began reaches what was removed"
        );
        assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
        assert_eq!(holds(&model), held);
        assert_eq!(model.access(STREAM, PAGE, false), None, "begins no access");
        assert_eq!(
            unit.switch(STREAM, two),
            Err(IommuError::Hardware),
            "a stopped GPU moves nowhere until reset"
        );
        unit.destroy_domain(one)
            .expect("drained, nothing reaches it");
        assert_eq!(unit.reset_master(), Ok(()));
        let state = model.state();
        assert_eq!(state.gmp, Gmp::Sound(0), "the reset restores its counts");
        assert_eq!(state.phase, Phase::Open);
    }
}

#[test]
fn a_switch_whose_gpu_neither_falls_idle_nor_drains_is_unconfirmed() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (one, two) = (
        unit.create_domain(DOMAIN).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.attach(STREAM, one).unwrap();
    {
        let mut state = model.state();
        state.gmp = Gmp::Sound(NEVER);
        state.faults.stalled = true;
    }
    assert_eq!(unit.switch(STREAM, two), Err(IommuError::Unconfirmed));
    assert_eq!(
        unit.destroy_domain(one),
        Err(IommuError::DomainBusy),
        "what it began may still walk it"
    );
    model.state().faults.stalled = false;
    assert_eq!(unit.block(STREAM), Ok(()), "a later drain confirms it");
    unit.destroy_domain(one)
        .expect("drained, nothing reaches it");
}

/// Corrupted counts never read idle again, so the GPU is stopped where it is,
/// never repointed, until its owner resets it.
#[test]
fn a_gpu_whose_counts_are_corrupted_is_stopped_not_repointed() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (one, two) = (
        unit.create_domain(DOMAIN).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.attach(STREAM, one).unwrap();
    {
        let mut state = model.state();
        state.gmp = Gmp::Corrupted;
        state.log.clear();
    }
    assert_eq!(unit.switch(STREAM, two), Err(IommuError::Hardware));
    assert_eq!(model.state().log, [Event::Drain], "never opened again");
    assert_eq!(unit.reset_master(), Ok(()));
    assert_eq!(model.state().gmp, Gmp::Sound(0));
}

/// The model fails a write to the pages the unit only reads, so a unit that
/// drives a register the GPU's driver drives fails its tests.
#[test]
#[should_panic(expected = "the unit wrote a register the GPU's driver drives")]
fn the_model_fails_a_write_to_a_register_the_driver_drives() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let _ = model.pages().core.write32(GMP_STATUS, 0);
}

#[test]
fn a_map_whose_clean_fails_is_refused_whole_and_stops_the_gpu() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    let held = holds(&model);
    model.state().faults.stuck = true;
    assert_eq!(
        unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE),
        Err(IommuError::Hardware)
    );
    let table = table_of(&unit, domain);
    assert_eq!(
        model.seen(table + (PAGE / PAGE) * 4),
        Some(0),
        "nothing of it stays"
    );
    assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
    assert_eq!(holds(&model), held);
    assert_eq!(unit.sync(domain), Ok(()));
}

/// What the kernel does about a storm is silence the stream from the drain's
/// sink, so the sink runs with the unit's lock released: a spin lock is not
/// reentrant, and the silence would otherwise spin on it for ever.
#[test]
fn a_fault_sink_may_silence_the_gpu_from_inside_the_drain() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(model.access(STREAM, 2 * PAGE, false), None);
    let mut silenced = None;
    unit.drain_faults(&mut |_| {
        assert!(
            !unit.life.is_locked(),
            "a fault was handed over under the unit's lock"
        );
        if silenced.is_none() {
            silenced = Some(unit.silence(STREAM));
        }
    });
    assert_eq!(silenced, Some(Ok(())));
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "silenced, it reaches nothing"
    );
}

/// A stream the kernel silenced is not its owner's to move: no domain is made
/// current, and none of its faults recorded, until the GPU is held at a reset
/// or its owner's end, and a fault it raised meanwhile is never recorded. A
/// GPU held already reaches nothing, so silencing one latches nothing.
#[test]
fn a_silenced_gpu_stays_silenced_until_it_is_held() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let (one, two) = (
        unit.create_domain(DOMAIN).unwrap(),
        unit.create_domain(DOMAIN).unwrap(),
    );
    unit.map(one, PAGE, PAGES[0], PAGE, Access::READ_WRITE)
        .unwrap();
    unit.attach(STREAM, one).unwrap();
    unit.silence(STREAM).unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    assert_eq!(unit.attach(STREAM, one), Err(IommuError::Hardware));
    assert_eq!(unit.switch(STREAM, two), Err(IommuError::Hardware));
    assert!(faults(&unit).is_empty(), "nothing recorded while silenced");
    assert_eq!(model.access(STREAM, PAGE, false), None);
    unit.reset_master().unwrap();
    assert!(
        faults(&unit).is_empty(),
        "what it raised while silenced is dropped, not recorded later"
    );
    assert_eq!(model.access(STREAM, PAGE, false), None);
    assert_eq!(faults(&unit).len(), 1, "a reset GPU's faults are recorded");
    unit.attach(STREAM, one).unwrap();
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[0]));

    unit.silence(STREAM).unwrap();
    unit.hold_master();
    assert_eq!(
        unit.attach(STREAM, one),
        Ok(()),
        "its owner's end lifts it for the next owner"
    );
    unit.block(STREAM).unwrap();
    unit.silence(STREAM).unwrap();
    assert_eq!(
        unit.attach(STREAM, two),
        Ok(()),
        "silencing a held GPU latches nothing"
    );
}

/// A fault is read into a queue of its own at each boundary; one that finds
/// it full is counted lost, never dropped unseen.
#[test]
fn a_fault_the_queue_has_no_room_for_is_counted_lost() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    for _ in 0..PENDING + 3 {
        assert_eq!(model.access(STREAM, PAGE, false), None);
        unit.sync(domain).unwrap();
    }
    assert_eq!(faults(&unit).len(), PENDING, "the oldest are kept");
    assert_eq!(unit.take_lost_faults(), 3);
    assert_eq!(unit.take_lost_faults(), 0, "taken once");
}

#[test]
fn the_current_domain_is_not_destroyed() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(unit.destroy_domain(domain), Err(IommuError::DomainBusy));
    unit.hold_master();
    assert_eq!(
        unit.destroy_domain(domain),
        Ok(()),
        "held, nothing is current"
    );
}

/// The model fails a walk of a table its frames no longer hold, so a unit
/// that frees what the MMU still names fails its tests.
#[test]
#[should_panic(expected = "the walker read outside the table the MMU names")]
fn the_model_fails_a_walk_of_a_freed_table() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    unit.attach(STREAM, domain).unwrap();
    let context = unit.domains.remove(domain.0).expect("the domain");
    unit.memory.free_block32(context.table);
    let _ = model.access(STREAM, PAGE, false);
}

#[test]
fn tables_past_the_unit_s_reach_are_refused() {
    let frames = HostFrames::new(1 << OUTPUT_BITS);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    assert_eq!(
        V3dUnit::new(
            model.pages(),
            &frames,
            &model,
            &clock,
            &model,
            LINE,
            UNBOUNDED_BUS
        )
        .err(),
        Some(IommuError::Exhausted)
    );
    assert_eq!(frames.live_blocks(), 0, "nothing was taken past the reach");
}

/// On a machine whose memory past the unit's reach is handed out first, the
/// unit is still taken over, its tables, and its domains', from below.
#[test]
fn tables_come_from_below_the_reach_where_memory_past_it_is_handed_out_first() {
    let below = HostFrames::new(FRAMES_AT);
    let frames = TopFirst {
        top: HostFrames::new(1 << OUTPUT_BITS),
        below: &below,
    };
    let model = Model::new(&below);
    let clock = Ticks(AtomicU64::new(0));
    let unit = V3dUnit::new(
        model.pages(),
        &frames,
        &model,
        &clock,
        &model,
        LINE,
        UNBOUNDED_BUS,
    )
    .unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    assert!(table_of(&unit, domain) < 1 << OUTPUT_BITS);
    assert_eq!(frames.top.live_blocks(), 0, "nothing past the reach");
    assert_eq!(
        below.live_blocks(),
        4,
        "the blocked context and the domain's"
    );
}

/// A bus carrying less than the unit names bounds it as its own width does:
/// its tables come from below the bus's limit, and a map past it is refused.
#[test]
fn a_bus_carrying_less_than_the_unit_names_bounds_its_tables_and_maps() {
    let carried = 0x4000_0000;
    let below = HostFrames::new(FRAMES_AT);
    let frames = TopFirst {
        top: HostFrames::new(carried),
        below: &below,
    };
    let model = Model::new(&below);
    let clock = Ticks(AtomicU64::new(0));
    let unit = V3dUnit::new(
        model.pages(),
        &frames,
        &model,
        &clock,
        &model,
        LINE,
        carried,
    )
    .unwrap();
    assert_eq!(unit.profile().reach.output_limit(), carried);
    let domain = unit.create_domain(DOMAIN).unwrap();
    assert!(table_of(&unit, domain) < carried);
    assert_eq!(frames.top.live_blocks(), 0, "nothing past the bus");
    assert_eq!(
        unit.map(domain, PAGE, carried - PAGE, 2 * PAGE, Access::READ_WRITE),
        Err(IommuError::OutOfRange)
    );
    unit.map(domain, PAGE, carried - PAGE, PAGE, Access::READ_WRITE)
        .expect("the last page the bus carries");
}

/// A domain whose page cannot be had is refused whole, its table given back.
#[test]
fn a_domain_whose_page_cannot_be_had_is_refused_whole() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let (order, _) = shape(DOMAIN).unwrap();
    frames.limit(1 << order);
    assert_eq!(unit.create_domain(DOMAIN), Err(IommuError::Exhausted));
    assert_eq!(
        frames.live_blocks(),
        2,
        "only the blocked table and its page remain"
    );
    frames.limit(usize::MAX);
    let domain = unit
        .create_domain(DOMAIN)
        .expect("made once the frames allow");
    unit.destroy_domain(domain).unwrap();
}

#[test]
fn a_domain_s_table_holds_its_reach_and_a_mib_more() {
    assert_eq!(shape(2 * PAGE), Ok((0, 3)));
    assert_eq!(shape(3 * MIB), Ok((0, 3)));
    assert_eq!(shape(3 * MIB + 1), Ok((1, 7)));
    assert_eq!(shape(256 * MIB), Ok((7, 511)));
    assert_eq!(shape(u64::MAX), Ok((10, MAX_CAP_MIB)));
    assert_eq!(shape(PAGE), Err(IommuError::OutOfRange));
}

/// What a domain charges is what it holds, for the aperture its making asks
/// of the unit: a reach is rounded down to a page before the unit sees it.
#[test]
fn what_a_domain_charges_is_what_it_holds() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    for reach in [
        2 * PAGE,
        3 * MIB,
        3 * MIB + 1,
        3 * MIB + PAGE,
        7 * MIB,
        256 * MIB + 1,
        u64::MAX,
    ] {
        let domain = Domain::new(&unit, &[], &[], reach).expect("a domain");
        let held = unit
            .domains
            .with(domain.id().0, |context| {
                Ok((PAGE << context.table.order()) + (PAGE << context.fault.order()))
            })
            .unwrap();
        let shape = unit.domain_shape(Domain::unit_aperture(&unit, reach));
        assert_eq!(shape.map(|shape| shape.bytes), Ok(held), "{reach:#x}");
        domain.destroy().unwrap();
    }
}

/// A domain's shape reaches every MiB under its cap: at least its aperture
/// short of the space's last MiB, and asked for again, the same shape.
#[test]
fn a_domain_s_shape_reaches_all_its_table_holds() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    // A prime stride of pages, so the sweep meets every offset into a MiB.
    let stride = 997 * PAGE;
    let swept = (1..=(1 << 32) / stride).map(|step| step * stride);
    let edges = [2 * PAGE, 3 * MIB, 3 * MIB + PAGE, 4095 * MIB, 1 << 32];
    for aperture in swept.chain(edges) {
        let made = unit.domain_shape(aperture).expect("a shape");
        let (order, cap) = shape(aperture).unwrap();
        assert_eq!(made.reach, u64::from(cap) * MIB, "{aperture:#x}");
        assert_eq!(made.bytes, (PAGE << order) + PAGE, "{aperture:#x}");
        assert!(made.reach >= aperture.min(4095 * MIB), "{aperture:#x}");
        assert_eq!(unit.domain_shape(made.reach), Ok(made), "{aperture:#x}");
    }
    assert_eq!(
        unit.domain_shape(3 * MIB + PAGE).map(|made| made.reach),
        Ok(7 * MIB)
    );
    assert_eq!(
        unit.domain_shape(3 << 30).map(|made| made.reach),
        Ok(4095 * MIB)
    );
    assert_eq!(unit.domain_shape(PAGE), Err(IommuError::OutOfRange));
}

#[test]
fn the_unit_raises_no_interrupt_and_offers_its_master_s_reset() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    assert_eq!(
        unit.route_faults(FaultRoute::Wired { place: 0 }),
        Err(IommuError::OutOfRange)
    );
    assert!(unit.integrated().is_some());
}

#[test]
fn the_model_s_walker_sees_only_what_was_written_back() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let memory = TableMemory::new(&frames, None, reach(UNBOUNDED_BUS));
    let block = memory.alloc_block32(1).unwrap();
    let entries = memory.entries32(&block).unwrap();
    let last_of_first_page = block.entries() / 2 - 1;
    for (at, value) in [7, 8, 9].into_iter().enumerate() {
        entries.write(last_of_first_page + at, value).unwrap();
    }
    let address = |entry: usize| block.phys() + 4 * u64::try_from(entry).unwrap();
    assert_eq!(model.seen(address(last_of_first_page)), None, "nothing yet");
    model.write_back(address(last_of_first_page), 8).unwrap();
    assert_eq!(model.seen(address(last_of_first_page)), Some(7));
    assert_eq!(
        model.seen(address(last_of_first_page + 1)),
        Some(8),
        "a write-back across a page's end reaches the next"
    );
    assert_eq!(
        model.seen(address(last_of_first_page + 2)),
        None,
        "written but never written back"
    );
    assert_eq!(model.seen(address(last_of_first_page - 1)), None);
    memory.free_block32(block);
}
