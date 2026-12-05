extern crate std;

use core::sync::atomic::{AtomicU64, Ordering};
use std::vec::Vec;

use tairix_kernel_iommu_api::conformance::{self, Fixture, TranslationProbe};
use tairix_kernel_iommu_api::hostmem::HostFrames;

use super::*;
use crate::model::{Event, Model, Phase, Restart};
use crate::table::{BIGPAGE, SUPERPAGE};

/// A clock a microsecond further on at each reading.
struct Ticks(AtomicU64);

impl Clock for Ticks {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(1_000, Ordering::Relaxed)
    }
}

const LINE: ResetLine = ResetLine::new(0);
const PAGES: [u64; 2] = [0x8000_0000, 0x8000_1000];
const FRAMES_AT: u64 = 0x1000_0000;
const PAGE: u64 = IO_PAGE_SIZE;
/// A domain's aperture here: tables kept small enough to interpret.
const DOMAIN: u64 = 8 * MIB;

fn unit<'f>(model: &'f Model<'f>, clock: &'f Ticks) -> V3dUnit<'f, &'f Model<'f>> {
    V3dUnit::new(model, model.frames(), model, clock, model, LINE).expect("take the unit over")
}

fn faults(unit: &dyn IommuUnit) -> Vec<Fault> {
    let mut seen = Vec::new();
    unit.drain_faults(&mut |fault| seen.push(fault));
    seen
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
    model.state().clocked = false;
    assert_eq!(unit.reset_master(), Err(IommuError::Hardware));
    assert_eq!(model.state().phase, Phase::Held);
    model.state().clocked = true;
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
                Event::Hold,
                Event::Hold,
                Event::Release,
                Event::Point,
                Event::Point,
                Event::Point,
                Event::Open
            ],
            "pointed before its traffic is opened"
        );
    }
    assert_eq!(model.access(STREAM, PAGE, false), None);
    let reported = faults(&unit);
    assert_eq!(
        reported.as_slice(),
        [Fault {
            stream: STREAM,
            iova: PAGE,
            write: false,
            reason: FaultReason::Blocked,
        }]
    );
    assert_eq!(
        model.state().redirected,
        [unit.blocked.fault.phys()],
        "an access with no domain current reaches the blocked page"
    );
}

#[test]
fn a_switch_drains_before_it_repoints_and_opens_after() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
    let domain = unit.create_domain(DOMAIN).unwrap();
    model.state().log.clear();
    unit.attach(STREAM, domain).unwrap();
    assert_eq!(
        model.state().log,
        [
            Event::Drain,
            Event::Point,
            Event::Point,
            Event::Point,
            Event::Open
        ]
    );
}

#[test]
fn an_access_past_a_domain_s_reach_faults_and_reaches_its_own_page() {
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    unit.reset_master().unwrap();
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
    let past = u64::from(cap) * MIB;
    assert_eq!(model.access(STREAM, past, true), None);
    assert_eq!(model.state().redirected.last(), Some(&own));
    assert!(faults(&unit)
        .iter()
        .any(|fault| fault.iova == past && fault.reason == FaultReason::Unmapped));
    assert_eq!(
        unit.map(small, past, PAGES[0], PAGE, Access::READ_WRITE),
        Err(IommuError::OutOfRange),
        "nothing is mapped past the cap"
    );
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
    assert!(faults(&unit)
        .iter()
        .any(|fault| fault.iova == PAGE && fault.write && fault.reason == FaultReason::Denied));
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
    let table = unit
        .domains
        .with(domain.0, |context| Ok(context.table.phys()))
        .unwrap();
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

fn holds(model: &Model<'_>) -> usize {
    model
        .state()
        .log
        .iter()
        .filter(|&&event| event == Event::Hold)
        .count()
}

/// A GPU whose traffic does not drain stops beginning accesses but is not
/// held, its registers still reachable: a driver's window onto them must not
/// meet a stopped bridge. Its removals wait for a drain that completes.
#[test]
fn a_sync_whose_drain_never_completes_stops_the_gpu_unconfirmed_until_one_does() {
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
    model.state().stalled = true;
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
    model.state().stalled = false;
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
    model.state().stuck = true;
    assert_eq!(unit.attach(STREAM, domain), Err(IommuError::Hardware));
    assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
    assert_eq!(holds(&model), held);
    assert!(faults(&unit).is_empty(), "its registers are still read");
    assert_eq!(unit.sync(domain), Ok(()), "drained, nothing reaches it");
    unit.destroy_domain(domain)
        .expect("a failed attach leaves it unattached");
}

#[test]
fn a_memory_bridge_that_never_restarts_leaves_the_gpu_stopped() {
    for (restart, answer) in [
        (Restart::Refused, IommuError::Hardware),
        (Restart::RefusedUndrained, IommuError::Unconfirmed),
    ] {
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
        let held = holds(&model);
        model.state().restart = restart;
        assert_eq!(unit.switch(STREAM, two), Err(answer), "{restart:?}");
        assert_eq!(model.state().phase, Phase::Released);
        assert_eq!(holds(&model), held, "{restart:?}");
        unit.destroy_domain(one)
            .expect("what it left was drained and cleaned away");
        let walked = unit.destroy_domain(two);
        if answer == IommuError::Unconfirmed {
            assert_eq!(
                walked,
                Err(IommuError::DomainBusy),
                "its restart may have reached the domain arrived in"
            );
        } else {
            assert_eq!(walked, Ok(()), "drained, it reaches nothing");
        }
    }
}

#[test]
fn a_switch_between_domains_drains_once() {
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
    model.state().log.clear();
    unit.switch(STREAM, two).unwrap();
    assert_eq!(
        model.state().log,
        [
            Event::Drain,
            Event::Point,
            Event::Point,
            Event::Point,
            Event::Open
        ]
    );
    assert_eq!(model.access(STREAM, PAGE, false), Some(PAGES[1]));
    assert_eq!(
        unit.attach(STREAM, one),
        Err(IommuError::StreamBusy),
        "an attach takes a stream only from none"
    );
}

#[test]
fn a_sync_of_the_current_domain_drains_and_cleans_without_repointing() {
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
    model.state().log.clear();
    unit.sync(domain).unwrap();
    assert_eq!(model.state().log, [Event::Drain, Event::Open]);
    assert_eq!(
        model.access(STREAM, PAGE, false),
        None,
        "the removal was cleaned from the TLB"
    );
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
    model.state().stuck = true;
    assert_eq!(
        unit.map(domain, PAGE, PAGES[0], PAGE, Access::READ_WRITE),
        Err(IommuError::Hardware)
    );
    let table = unit
        .domains
        .with(domain.0, |context| Ok(context.table.phys()))
        .unwrap();
    assert_eq!(
        model.seen(table + (PAGE / PAGE) * 4),
        Some(0),
        "nothing of it stays"
    );
    assert_eq!(model.state().phase, Phase::Released, "stopped, not held");
    assert_eq!(holds(&model), held);
    assert_eq!(unit.sync(domain), Ok(()));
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

#[test]
fn tables_past_the_unit_s_reach_are_refused() {
    let frames = HostFrames::new(1 << OUTPUT_BITS);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    assert_eq!(
        V3dUnit::new(&model, &frames, &model, &clock, &model, LINE).err(),
        Some(IommuError::Exhausted)
    );
    assert_eq!(frames.live_blocks(), 0, "what was taken went back");
}

#[test]
fn a_domain_s_table_holds_its_reach_and_a_mib_more() {
    assert_eq!(shape(2 * PAGE), Ok((0, 3)));
    assert_eq!(shape(3 * MIB), Ok((0, 3)));
    assert_eq!(shape(3 * MIB + 1), Ok((1, 7)));
    assert_eq!(shape(256 * MIB), Ok((7, 511)));
    assert_eq!(shape(u64::MAX), Ok((10, MAX_CAP_MIB)));
    assert_eq!(shape(PAGE), Err(IommuError::OutOfRange));
    let frames = HostFrames::new(FRAMES_AT);
    let model = Model::new(&frames);
    let clock = Ticks(AtomicU64::new(0));
    let unit = unit(&model, &clock);
    let domain = unit.create_domain(256 * MIB).unwrap();
    let held = unit
        .domains
        .with(domain.0, |context| {
            Ok((PAGE << context.table.order()) + (PAGE << context.fault.order()))
        })
        .unwrap();
    assert_eq!(
        unit.domain_bytes(256 * MIB),
        Ok(held),
        "what a domain holds is what it charges"
    );
    unit.destroy_domain(domain).unwrap();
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
    let memory = TableMemory::new(&frames, None);
    let block = memory.alloc_block32(1).unwrap();
    let entries = memory.entries32(&block).unwrap();
    let last_of_first_page = block.entries() / 2 - 1;
    for (at, value) in [7, 8, 9].into_iter().enumerate() {
        entries.write(last_of_first_page + at, value).unwrap();
    }
    let address = |entry: usize| block.phys() + 4 * u64::try_from(entry).unwrap();
    assert_eq!(model.seen(address(last_of_first_page)), None, "nothing yet");
    model.write_back(address(last_of_first_page), 8);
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
