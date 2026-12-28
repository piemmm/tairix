extern crate std;

use core::sync::atomic::{AtomicU64, Ordering};
use std::vec::Vec;

use tairix_kernel_iommu_api::conformance::{self, Fixture, InterruptProbe, TranslationProbe};
use tairix_kernel_iommu_api::hostmem::HostFrames;
use tairix_kernel_iommu_api::{
    Clock, Direction, Domain, Fault, FaultReason, InterruptRemapping, InterruptSource,
    InterruptTarget, IommuError, IommuUnit, TableCoherence, UNBOUNDED_BUS,
};

use super::*;
use crate::model::{self, Model, Quirks};
use tairix_kernel_iommu_api::FrameRun;

/// A clock that moves a millisecond every time it is read, so a wait that
/// never completes runs out of budget in a thousand spins.
struct Ticking(AtomicU64);

impl Clock for Ticking {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(1_000_000, Ordering::Relaxed) + 1_000_000
    }
}

fn clock() -> Ticking {
    Ticking(AtomicU64::new(0))
}

const STREAMS: [u32; 2] = [0x0010, 0x0018];
const PAGES: [u64; 2] = [0x8000_0000, 0x8000_1000];

fn coherent_model(frames: &HostFrames) -> Model<'_> {
    Model::new(frames, model::cap(2, 0), model::ecap(true))
}

#[test]
fn a_coherent_unit_passes_the_conformance_suite() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    conformance::run_all(
        &unit,
        &model,
        &Fixture {
            streams: STREAMS,
            pages: PAGES,
            aperture: u64::MAX,
        },
    );
}

#[test]
fn a_caching_mode_unit_invalidates_every_new_entry_and_passes() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(2, 1 << 7), model::ecap(true));
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    // Cache a miss for the stream and the page before either is mapped: only
    // an invalidation after each new entry lets the access through.
    assert_eq!(model.access(STREAMS[0], 0x4000_0000, true), None);
    conformance::run_all(
        &unit,
        &model,
        &Fixture {
            streams: STREAMS,
            pages: PAGES,
            aperture: u64::MAX,
        },
    );
}

/// A carve of many runs on a caching-mode unit is published as one: one
/// invalidation for all of them, every run reachable after it.
#[test]
fn a_caching_mode_unit_publishes_a_carve_of_many_runs_once() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(2, 1 << 7), model::ecap(true));
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let mut domain = Domain::new(&unit, &[], &[], u64::MAX).unwrap();
    domain.attach(STREAMS[0]).unwrap();
    let runs = [
        FrameRun {
            phys: 0x8000_4000,
            order: 2,
        },
        FrameRun {
            phys: 0x8000_2000,
            order: 1,
        },
        FrameRun {
            phys: 0x8000_0000,
            order: 0,
        },
    ];
    let before = model.processed(0x2);
    let iova = domain.map(&runs, 0, Access::READ_WRITE).unwrap();
    assert_eq!(model.processed(0x2), before + 1, "one IOTLB invalidation");
    assert_eq!(model.access(STREAMS[0], iova, true), Some(0x8000_4000));
    assert_eq!(
        model.access(STREAMS[0], iova + 0x6000, true),
        Some(0x8000_0000)
    );
}

/// A caching-mode unit that names pages flushes only what a map installed, so
/// the translations it caches for the domain's other carves survive.
#[test]
fn a_caching_mode_map_flushes_only_its_own_pages() {
    let frames = HostFrames::new(0x1_0000_0000);
    let page_selective = (1 << 7) | (1 << 39) | (9 << 48);
    let model = Model::new(&frames, model::cap(2, page_selective), model::ecap(true));
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    unit.map(domain, IOVA, PAGES[0], IO_PAGE_SIZE, Access::READ_WRITE)
        .unwrap();
    assert_eq!(model.access(STREAMS[0], IOVA, true), Some(PAGES[0]));
    let id = u16::try_from(domain.0).unwrap();
    assert!(model.caches(id, IOVA));
    assert_eq!(
        model.access(STREAMS[0], IOVA + 0x10_0000, true),
        None,
        "a miss caching mode keeps"
    );
    unit.map(
        domain,
        IOVA + 0x10_0000,
        PAGES[1],
        IO_PAGE_SIZE,
        Access::READ_WRITE,
    )
    .unwrap();
    assert!(
        model.caches(id, IOVA),
        "another carve's translation survives"
    );
    assert_eq!(
        model.access(STREAMS[0], IOVA + 0x10_0000, true),
        Some(PAGES[1])
    );
}

#[test]
fn bring_up_blocks_every_stream_once_translation_is_enabled() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert!(
        !model.translating(),
        "translation waits for the reserved windows"
    );
    assert_eq!(
        regs::low32(model.register(regs::FECTL)) & regs::FECTL_IM,
        regs::FECTL_IM
    );
    unit.enable().unwrap();
    assert!(model.translating());
    for stream in [0, 0x0010, 0xFFFF] {
        assert_eq!(model.access(stream, 0x1000, false), None);
    }
    assert_eq!(unit.profile().reserved, &RESERVED[..]);
    assert_eq!(unit.profile().reach.input_bits, 48);
    assert_eq!(unit.profile().reach.output_bits, 52);
}

#[test]
fn a_unit_firmware_left_running_is_taken_over() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(2, 1 << 5), model::ecap(true));
    model.firmware_left_running();
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert!(
        !model.translating(),
        "firmware's translation is stopped first"
    );
    unit.enable().unwrap();
    assert_eq!(
        regs::low32(model.register(regs::PMEN)) & regs::PMEN_EPM,
        0,
        "protected memory is retired once translation is on"
    );
    let mut domain = Domain::new(&unit, &[], &[], u64::MAX).unwrap();
    domain.attach(STREAMS[0]).unwrap();
    let iova = domain
        .map(
            &[FrameRun {
                phys: PAGES[0],
                order: 0,
            }],
            0,
            Access::READ_WRITE,
        )
        .unwrap();
    assert_eq!(model.access(STREAMS[0], iova, true), Some(PAGES[0]));
}

#[test]
fn a_unit_this_family_cannot_drive_is_refused() {
    let frames = HostFrames::new(0x1_0000_0000);
    let clock = clock();
    let no_queue = Model::new(&frames, model::cap(2, 0), model::ecap(true) & !(1 << 1));
    assert_eq!(
        VtdUnit::new(
            &no_queue,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS
        )
        .err(),
        Some(IommuError::OutOfRange)
    );
    let no_width = Model::new(&frames, model::cap(2, 0) & !(0x1F << 8), model::ecap(true));
    assert_eq!(
        VtdUnit::new(
            &no_width,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS
        )
        .err(),
        Some(IommuError::OutOfRange)
    );
    let non_snooping = Model::new(&frames, model::cap(2, 0), model::ecap(false));
    assert_eq!(
        VtdUnit::new(
            &non_snooping,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS
        )
        .err(),
        Some(IommuError::OutOfRange),
        "a walker that does not snoop needs a way to write tables back"
    );
    let records_past_window =
        Model::new(&frames, model::cap(2, 0) | (0xFF << 40), model::ecap(true));
    assert_eq!(
        VtdUnit::new(
            &records_past_window,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS
        )
        .err(),
        Some(IommuError::OutOfRange)
    );
}

/// A unit that cannot wait for the requests it translated before an
/// invalidation is refused: a removal it confirmed could still have one on its
/// way, to memory another holds by then. Every invalidation of one that can asks
/// it to. Regression: such a unit was driven, and its confirmations believed.
#[test]
fn a_unit_that_cannot_drain_what_it_translated_is_refused() {
    let frames = HostFrames::new(0x1_0000_0000);
    let clock = clock();
    for undrained in model::CAP_DRAINS {
        let model = Model::new(&frames, model::cap(2, 0) & !undrained, model::ecap(true));
        let unit = VtdUnit::new(
            &model,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS,
        );
        assert_eq!(unit.err(), Some(IommuError::OutOfRange), "{undrained:#x}");
    }
    for [low, _] in [format::iotlb_domain(7), format::iotlb_pages(7, 0x1000, 0)] {
        assert_eq!(low & format::IOTLB_DRAIN, format::IOTLB_DRAIN);
    }
    let taken_over = coherent_model(&frames);
    VtdUnit::new(
        &taken_over,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .expect("it drains");
    let flush = model::IOTLB_OFFSET + regs::IOTLB_REG;
    let flushed = (&taken_over).read64(flush).unwrap();
    assert_eq!(flushed & regs::IOTLB_DRAIN, regs::IOTLB_DRAIN);
}

/// The platform's DMA width bounds what the unit names, as does a bus
/// carrying less: none of its tables lies past either, however much memory
/// there is free, nor past what an entry holds however wide the platform.
#[test]
fn nothing_the_unit_names_lies_past_the_platform_s_width() {
    const WIDTH: u32 = 39;
    const BUS: u64 = 1 << 36;
    let clock = clock();
    for (stated, bus_limit, past) in [
        (WIDTH, UNBOUNDED_BUS, 1 << WIDTH),
        (ENTRY_ADDRESS_BITS, BUS, BUS),
    ] {
        let past = HostFrames::new(past);
        let model = coherent_model(&past);
        assert_eq!(
            VtdUnit::new(&model, &past, None, &clock, stated, bus_limit).err(),
            Some(IommuError::Exhausted)
        );
        assert_eq!(past.live(), 0);
    }
    for (stated, bus_limit, named, limit) in [
        (WIDTH, UNBOUNDED_BUS, WIDTH, 1 << WIDTH),
        (
            u64::BITS,
            UNBOUNDED_BUS,
            ENTRY_ADDRESS_BITS,
            1 << ENTRY_ADDRESS_BITS,
        ),
        (u64::BITS, BUS, ENTRY_ADDRESS_BITS, BUS),
    ] {
        let frames = HostFrames::new(0x1_0000_0000);
        let model = coherent_model(&frames);
        let unit = VtdUnit::new(&model, &frames, None, &clock, stated, bus_limit).unwrap();
        let reach = unit.profile().reach;
        assert_eq!((reach.output_bits, reach.output_limit()), (named, limit));
    }
}

/// What the constructor took is given back when it fails before the unit
/// was pointed at any of it.
#[test]
fn a_constructor_that_fails_gives_back_what_it_took() {
    for budget in [1, 2] {
        let frames = HostFrames::new(0x1_0000_0000);
        frames.limit(budget);
        let model = coherent_model(&frames);
        let clock = clock();
        assert_eq!(
            VtdUnit::new(
                &model,
                &frames,
                None,
                &clock,
                ENTRY_ADDRESS_BITS,
                UNBOUNDED_BUS
            )
            .err(),
            Some(IommuError::Exhausted)
        );
        assert_eq!(frames.live(), 0, "a budget of {budget} frames leaked");
    }
}

#[test]
fn a_non_snooping_walker_gets_every_table_written_back() {
    struct Recorder(SpinLock<Vec<(u64, usize)>>);
    impl TableCoherence for Recorder {
        fn write_back(&self, phys: u64, len: usize) -> Result<(), IommuError> {
            self.0.lock().push((phys, len));
            Ok(())
        }
    }
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(2, 0), model::ecap(false));
    let clock = clock();
    let recorder = Recorder(SpinLock::new(Vec::new()));
    let unit = VtdUnit::new(
        &model,
        &frames,
        Some(&recorder),
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let mut domain = Domain::new(&unit, &[], &[], u64::MAX).unwrap();
    domain.attach(STREAMS[0]).unwrap();
    let before = core::mem::take(&mut *recorder.0.lock()).len();
    assert!(
        before >= 4,
        "the root, the context table, its entry and the domain root"
    );
    let iova = domain
        .map(
            &[FrameRun {
                phys: PAGES[0],
                order: 0,
            }],
            0,
            Access::READ_WRITE,
        )
        .unwrap();
    assert!(
        !core::mem::take(&mut *recorder.0.lock()).is_empty(),
        "the new tables and leaf"
    );
    assert_eq!(model.access(STREAMS[0], iova, false), Some(PAGES[0]));
}

#[test]
fn a_rejected_descriptor_is_reported_and_the_queue_runs_on() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    model.quirk(Quirks {
        reject_next_iotlb: true,
        ..Quirks::default()
    });
    assert_eq!(
        unit.sync(domain),
        Err(IommuError::Unconfirmed),
        "a sync whose invalidation was rejected confirms nothing"
    );
    assert_eq!(
        regs::low32(model.register(regs::FSTS)) & regs::FSTS_IQE,
        0,
        "the error is cleared"
    );
    unit.sync(domain).unwrap();
    unit.destroy_domain(domain).unwrap();
}

#[test]
fn a_domain_its_unit_never_confirmed_destroying_is_kept_until_it_does() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let mut domain = Domain::new(&unit, &[], &[], u64::MAX).unwrap();
    domain.attach(STREAMS[0]).unwrap();
    let iova = domain
        .map(
            &[FrameRun {
                phys: PAGES[0],
                order: 0,
            }],
            0,
            Access::READ_WRITE,
        )
        .unwrap();
    model.quirk(Quirks {
        ignore_waits: true,
        ..Quirks::default()
    });
    assert_eq!(domain.unmap(iova), Err(IommuError::Unconfirmed));
    let (domain, err) = domain.destroy().expect_err("kept");
    assert_eq!(err, IommuError::Unconfirmed);
    model.quirk(Quirks::default());
    domain.destroy().unwrap();
}

#[test]
fn a_refused_access_is_decoded_cleared_and_reported_once() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    assert_eq!(model.access(0x00A8, 0x1234_5678, true), None);
    assert_eq!(model.access(0x00B0, 0x9000, false), None);
    let mut faults = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| faults.push(fault)));
    assert_eq!(faults.len(), 2);
    assert_eq!(faults[0].stream, 0x00A8);
    assert_eq!(faults[0].iova, 0x1234_5000);
    assert_eq!(faults[0].direction, Some(Direction::Write));
    assert_eq!(faults[0].reason, FaultReason::Blocked);
    assert_eq!(faults[1].stream, 0x00B0);
    assert_eq!(faults[1].direction, Some(Direction::Read));
    let mut again = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| again.push(fault)));
    assert!(again.is_empty());
    assert_eq!(regs::low32(model.register(regs::FSTS)) & regs::FSTS_PPF, 0);
}

#[test]
fn an_overflow_of_the_fault_records_is_cleared_by_the_drain() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    for page in 0..6u64 {
        assert_eq!(model.access(0x0040, page << 12, false), None);
    }
    let mut faults = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| faults.push(fault)));
    assert_eq!(faults.len(), 4, "the unit holds four records");
    assert_eq!(regs::low32(model.register(regs::FSTS)) & regs::FSTS_PFO, 0);
    assert_eq!(unit.take_lost_faults(), 1, "the overflow counts one lost");
    assert_eq!(unit.take_lost_faults(), 0, "told once");
    assert_eq!(model.access(0x0040, 0x7000, false), None);
    let mut after = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| after.push(fault.iova)));
    assert_eq!(
        after,
        [0x7000],
        "recording resumed once the overflow cleared"
    );
}

#[test]
fn more_faults_than_one_batch_are_all_drained() {
    const RECORDS: u64 = 80;
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(
        &frames,
        model::cap_with_records(2, RECORDS, 0),
        model::ecap(true),
    );
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    for page in 0..RECORDS {
        assert_eq!(model.access(0x0040, page << 12, false), None);
    }
    let mut faults = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| faults.push(fault.iova)));
    assert_eq!(
        faults,
        (0..RECORDS).map(|page| page << 12).collect::<Vec<_>>()
    );
    assert_eq!(regs::low32(model.register(regs::FSTS)) & regs::FSTS_PPF, 0);
}

/// Faults recorded while a drain runs keep the unit's run from ending: a call
/// stops after a ring's worth, says records remain, and the next resumes
/// where it stopped, which `FSTS.FRI` no longer names.
#[test]
fn a_drain_stopping_short_says_so_and_the_next_resumes() {
    const RECORDS: u64 = 80;
    const PROVOKED: u64 = 96;
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(
        &frames,
        model::cap_with_records(2, RECORDS, 0),
        model::ecap(true),
    );
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    for page in 0..RECORDS {
        assert_eq!(model.access(0x0040, page << 12, false), None);
    }
    let mut faults = Vec::new();
    let mut next = RECORDS;
    let mut sink = |fault: Fault| {
        faults.push(fault.iova);
        if next < RECORDS + PROVOKED {
            assert_eq!(model.access(0x0040, next << 12, false), None);
            next += 1;
        }
    };
    assert!(unit.drain_faults(&mut sink), "records remain");
    assert!(!unit.drain_faults(&mut sink), "the rest are drained");
    assert_eq!(
        faults,
        (0..RECORDS + PROVOKED)
            .map(|page| page << 12)
            .collect::<Vec<_>>(),
        "every fault, oldest first"
    );
    assert_eq!(regs::FSTS_PFO & regs::low32(model.register(regs::FSTS)), 0);
}

/// Records firmware left mid-ring, and faults recorded behind them before
/// the first drain, are two runs: both are drained.
#[test]
fn records_firmware_left_are_drained_beside_new_ones() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(
        &frames,
        model::cap_with_records(2, 16, 0),
        model::ecap(true),
    );
    model.firmware_left_faults(5, &[0x00A0, 0x00A8, 0x00B0]);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    assert_eq!(model.access(0x0040, 0x1000, false), None);
    assert_eq!(model.access(0x0048, 0x2000, false), None);
    let mut streams = Vec::new();
    assert!(!unit.drain_faults(&mut |fault| streams.push(fault.stream)));
    assert_eq!(streams, [0x0040, 0x0048, 0x00A0, 0x00A8, 0x00B0]);
    assert_eq!(regs::low32(model.register(regs::FSTS)) & regs::FSTS_PPF, 0);
}

#[test]
fn the_fault_event_is_routed_unmasked_and_masked_again() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.route_faults(FaultRoute::Message {
        address: 0xFEE0_1000,
        data: 0x41,
    })
    .unwrap();
    assert_eq!(
        unit.route_faults(FaultRoute::Wired { place: 0 }),
        Err(IommuError::OutOfRange)
    );
    assert_eq!(model.register(regs::FEDATA), 0x41);
    assert_eq!(model.register(regs::FEADDR), 0xFEE0_1000);
    assert_eq!(model.register(regs::FEUADDR), 0);
    assert_eq!(model.register(regs::FECTL), 0);
    unit.unroute_faults().unwrap();
    assert_eq!(
        regs::low32(model.register(regs::FECTL)),
        regs::FECTL_IM,
        "masked"
    );
    assert_eq!(model.register(regs::FEDATA), 0x41, "the route is kept");
}

#[test]
fn domain_ids_start_above_zero_rotate_and_run_out() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(0, 0), model::ecap(true));
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    let ids: Vec<_> = (0..15)
        .map(|_| unit.create_domain(u64::MAX).unwrap())
        .collect();
    assert_eq!(ids.first(), Some(&DomainId(1)));
    assert_eq!(ids.last(), Some(&DomainId(15)));
    assert_eq!(unit.create_domain(u64::MAX), Err(IommuError::Exhausted));
    unit.destroy_domain(DomainId(4)).unwrap();
    assert_eq!(unit.create_domain(u64::MAX), Ok(DomainId(4)));
    for id in ids {
        unit.destroy_domain(id).unwrap();
    }
}

#[test]
fn a_domain_with_a_stream_attached_is_not_destroyed() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    assert_eq!(unit.destroy_domain(domain), Err(IommuError::DomainBusy));
    let other = unit.create_domain(u64::MAX).unwrap();
    assert_eq!(unit.attach(STREAMS[0], other), Err(IommuError::StreamBusy));
    assert_eq!(unit.attach(0x1_0000, other), Err(IommuError::OutOfRange));
    unit.block(STREAMS[0]).unwrap();
    unit.destroy_domain(domain).unwrap();
    unit.destroy_domain(other).unwrap();
    assert!(
        model.processed(0x1) >= 1,
        "the block invalidated the context cache"
    );
}

#[test]
fn a_frame_past_the_entry_format_s_reach_is_refused() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    assert_eq!(
        unit.map(domain, 0x1000, 1 << 52, 0x1000, Access::READ_WRITE),
        Err(IommuError::OutOfRange)
    );
    unit.destroy_domain(domain).unwrap();
}

#[test]
fn fault_records_decode_their_stream_address_access_and_reason() {
    let write_blocked = decode_fault(0x1234_5678, (1 << 63) | (0x2 << 32) | 0x00A8);
    assert_eq!(write_blocked.stream, 0x00A8);
    assert_eq!(write_blocked.iova, 0x1234_5000);
    assert_eq!(write_blocked.direction, Some(Direction::Write));
    assert_eq!(write_blocked.reason, FaultReason::Blocked);
    let read_unmapped = decode_fault(0, (1 << 63) | FAULT_T1 | (0x6 << 32));
    assert_eq!(read_unmapped.direction, Some(Direction::Read));
    assert_eq!(read_unmapped.reason, FaultReason::Unmapped);
    assert_eq!(decode_fault(0, 0x9 << 32).reason, FaultReason::Malformed);
    assert_eq!(decode_fault(0, 0xD << 32).reason, FaultReason::Translated);
    for code in 0x20..=0x27u64 {
        let refused = decode_fault(0x0123 << 48, code << 32);
        assert_eq!(refused.reason, FaultReason::Interrupt, "reason {code:#x}");
        assert_eq!(refused.iova, 0x0123, "the entry the request named");
    }
    assert_eq!(decode_fault(0, 0x30 << 32).reason, FaultReason::Other(0x30));
    assert_eq!(decode_fault(0, FAULT_T2).direction, Some(Direction::Read));
}

/// A range is flushed by page where the unit selects pages and one mask
/// covers it, so a translation the domain still holds stays cached; else
/// the domain goes whole.
#[test]
fn a_range_sync_keeps_the_domain_s_other_translations_where_the_unit_selects_pages() {
    const PAGE_SELECTIVE: u64 = 1 << 39;
    let frames = HostFrames::new(0x1_0000_0000);
    let clock = clock();
    for (extra, kept) in [(PAGE_SELECTIVE | (9 << 48), true), (0, false)] {
        let model = Model::new(&frames, model::cap(2, extra), model::ecap(true));
        let unit = VtdUnit::new(
            &model,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS,
        )
        .unwrap();
        unit.enable().unwrap();
        let domain = unit.create_domain(u64::MAX).unwrap();
        unit.attach(STREAMS[0], domain).unwrap();
        let tag = domain.sixteen_bits().unwrap();
        for (iova, phys) in [(IOVA, PAGES[0]), (IOVA + 0x10_0000, PAGES[1])] {
            unit.map(domain, iova, phys, 0x1000, Access::READ_WRITE)
                .unwrap();
            assert_eq!(model.access(STREAMS[0], iova, false), Some(phys));
        }
        unit.unmap(domain, IOVA, 0x1000).unwrap();
        unit.sync_range(domain, IOVA, 0x1000).unwrap();
        assert!(!model.caches(tag, IOVA));
        assert_eq!(model.access(STREAMS[0], IOVA, false), None);
        assert_eq!(model.caches(tag, IOVA + 0x10_0000), kept);
        unit.block(STREAMS[0]).unwrap();
        unit.destroy_domain(domain).unwrap();
    }
}

/// A range straddling an alignment boundary is flushed by the one aligned
/// block covering it, which hardware reads from the address and mask alone;
/// where that block is wider than the unit's mask allows, the domain goes
/// whole instead.
#[test]
fn a_straddling_range_is_flushed_by_the_block_that_covers_it() {
    const PAGE_SELECTIVE: u64 = 1 << 39;
    const BOUNDARY: u64 = IOVA + 0x40_0000;
    let frames = HostFrames::new(0x1_0000_0000);
    let clock = clock();
    for (mamv, kept) in [(20, true), (9, false)] {
        let model = Model::new(
            &frames,
            model::cap(2, PAGE_SELECTIVE | (mamv << 48)),
            model::ecap(true),
        );
        let unit = VtdUnit::new(
            &model,
            &frames,
            None,
            &clock,
            ENTRY_ADDRESS_BITS,
            UNBOUNDED_BUS,
        )
        .unwrap();
        unit.enable().unwrap();
        let domain = unit.create_domain(u64::MAX).unwrap();
        unit.attach(STREAMS[0], domain).unwrap();
        let tag = domain.sixteen_bits().unwrap();
        let far = BOUNDARY + 0x80_0000;
        for (iova, phys) in [
            (BOUNDARY - 0x1000, PAGES[0]),
            (BOUNDARY, PAGES[1]),
            (far, 0x8000_2000),
        ] {
            unit.map(domain, iova, phys, 0x1000, Access::READ_WRITE)
                .unwrap();
            assert_eq!(model.access(STREAMS[0], iova, false), Some(phys));
        }
        unit.unmap(domain, BOUNDARY - 0x1000, 0x2000).unwrap();
        unit.sync_range(domain, BOUNDARY - 0x1000, 0x2000)
            .expect("no mask past what the unit takes");
        for page in [BOUNDARY - 0x1000, BOUNDARY] {
            assert!(!model.caches(tag, page), "{page:#x} {mamv}");
            assert_eq!(model.access(STREAMS[0], page, false), None);
        }
        assert_eq!(model.caches(tag, far), kept, "{mamv}");
        unit.block(STREAMS[0]).unwrap();
        unit.destroy_domain(domain).unwrap();
    }
}

/// The descriptor names an IOVA's bits 63:12, past the 52 an entry holds, so
/// a five-level unit's sync reaches the top of its space.
#[test]
fn a_range_sync_names_every_iova_bit_on_a_five_level_unit() {
    const PAGE_SELECTIVE: u64 = 1 << 39;
    const HIGH: u64 = 0x01F0_0000_0000_0000;
    let frames = HostFrames::new(0x1_0000_0000);
    let clock = clock();
    let four_levels_48_bits = (0b0100 << 8) | (47 << 16);
    let five_levels_57_bits = (0b1000 << 8) | (56 << 16);
    let cap = model::cap(2, PAGE_SELECTIVE | (9 << 48)) & !four_levels_48_bits;
    let model = Model::new(&frames, cap | five_levels_57_bits, model::ecap(true));
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert_eq!(unit.profile().reach.input_bits, 57);
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    let tag = domain.sixteen_bits().unwrap();
    unit.map(domain, HIGH, PAGES[0], 0x1000, Access::READ_WRITE)
        .unwrap();
    assert_eq!(model.access(STREAMS[0], HIGH, false), Some(PAGES[0]));
    unit.unmap(domain, HIGH, 0x1000).unwrap();
    unit.sync_range(domain, HIGH, 0x1000).unwrap();
    assert!(!model.caches(tag, HIGH));
    assert_eq!(model.access(STREAMS[0], HIGH, false), None);
    unit.block(STREAMS[0]).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// Page-selective invalidation keeps the walk caches' hint clear, so the
/// paging-structure entries above a freed table go with its leaves.
#[test]
fn a_page_selective_descriptor_reaches_the_walk_caches() {
    const HIGH: u64 = 0x01F0_0000_0040_0000;
    let [low, high] = format::iotlb_pages(7, HIGH, 10);
    assert_eq!(low & (0b11 << 4), 0b11 << 4, "page-selective granularity");
    assert_eq!((low >> 16) & 0xFFFF, 7);
    assert_eq!(high & !0xFFF, HIGH);
    assert_eq!(high & 0x3F, 10);
    assert_eq!(high & (1 << 6), 0, "no invalidation hint");
}

fn caching_model(frames: &HostFrames) -> Model<'_> {
    Model::new(frames, model::cap(2, 1 << 7), model::ecap(true))
}

const IOVA: u64 = 0x4000_0000;

/// An error firmware left standing halts the queue, so a unit that kept it
/// would refuse the first batch and replace the descriptor at the head.
#[test]
fn errors_firmware_left_are_cleared_before_the_first_batch() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    model.firmware_left_errors();
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert_eq!(
        regs::low32(model.register(regs::FSTS)) & regs::FSTS_ERRORS,
        0
    );
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.sync(domain).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// The caller frees the frames of a map the unit refused, so no leaf may stay
/// behind to reach them.
#[test]
fn a_map_whose_flush_is_refused_leaves_no_leaf_behind() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = caching_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    model.quirk(Quirks {
        reject_next_iotlb: true,
        ..Quirks::default()
    });
    assert_eq!(
        unit.map(domain, IOVA, PAGES[0], IO_PAGE_SIZE, Access::READ_WRITE),
        Err(IommuError::Hardware)
    );
    unit.sync(domain).unwrap();
    assert_eq!(model.access(STREAMS[0], IOVA, true), None);
    unit.block(STREAMS[0]).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// An attach whose flush is refused takes its entry back, so the stream
/// translates nothing and its domain is not held.
#[test]
fn an_attach_whose_flush_is_refused_takes_its_entry_back() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = caching_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.map(domain, IOVA, PAGES[0], IO_PAGE_SIZE, Access::READ_WRITE)
        .unwrap();
    model.quirk(Quirks {
        reject_next_iotlb: true,
        ..Quirks::default()
    });
    assert_eq!(unit.attach(STREAMS[0], domain), Err(IommuError::Hardware));
    assert_eq!(model.access(STREAMS[0], IOVA, true), None);
    unit.unmap(domain, IOVA, IO_PAGE_SIZE).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// A detach the unit cannot confirm keeps its stream counted, so the domain's
/// tables outlive any walk the unit may still hold, and a later block
/// confirms it.
#[test]
fn an_unconfirmed_detach_keeps_the_domain_until_a_later_block_confirms_it() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    model.quirk(Quirks {
        ignore_waits: true,
        ..Quirks::default()
    });
    assert_eq!(unit.block(STREAMS[0]), Err(IommuError::Unconfirmed));
    model.quirk(Quirks::default());
    assert_eq!(unit.destroy_domain(domain), Err(IommuError::DomainBusy));
    assert_eq!(
        unit.attach(STREAMS[0], unit.create_domain(u64::MAX).unwrap()),
        Err(IommuError::StreamBusy),
        "an unconfirmed stream takes no other domain"
    );
    unit.block(STREAMS[0]).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// An attach whose flush and whose undo are both unconfirmed answers so, and
/// keeps its stream counted against the domain.
#[test]
fn an_attach_that_cannot_be_confirmed_either_way_holds_its_domain() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = caching_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    model.quirk(Quirks {
        ignore_waits: true,
        ..Quirks::default()
    });
    assert_eq!(
        unit.attach(STREAMS[0], domain),
        Err(IommuError::Unconfirmed)
    );
    model.quirk(Quirks::default());
    assert_eq!(unit.destroy_domain(domain), Err(IommuError::DomainBusy));
    unit.block(STREAMS[0]).unwrap();
    unit.destroy_domain(domain).unwrap();
}

/// Caching mode reserves domain id 0, so the silent table carries an id of its
/// own, and every stream silenced shares it.
#[test]
fn silenced_streams_carry_an_id_of_their_own_never_zero() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = caching_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.attach(STREAMS[0], domain).unwrap();
    unit.silence(STREAMS[0]).unwrap();
    unit.silence(STREAMS[1]).unwrap();
    let silent = model.context_domain(0x0010);
    assert!(silent.is_some_and(|id| id != 0));
    assert_eq!(model.context_domain(0x0018), silent);
    assert_ne!(silent, Some(u16::try_from(domain.0).unwrap()));
    assert_eq!(model.access(STREAMS[0], IOVA, true), None);
    unit.destroy_domain(domain).unwrap();
}

/// A fresh id is handed out before a freed one, and freed ones in the order
/// they were freed.
#[test]
fn freed_domain_ids_are_reused_last_and_in_order() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = Model::new(&frames, model::cap(0, 0), model::ecap(true));
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    let first = unit.create_domain(u64::MAX).unwrap();
    let second = unit.create_domain(u64::MAX).unwrap();
    unit.destroy_domain(second).unwrap();
    unit.destroy_domain(first).unwrap();
    assert_eq!(unit.create_domain(u64::MAX), Ok(DomainId(3)), "fresh first");
    let rest: Vec<_> = (0..12)
        .map(|_| unit.create_domain(u64::MAX).unwrap())
        .collect();
    assert_eq!(rest.last(), Some(&DomainId(15)));
    assert_eq!(
        unit.create_domain(u64::MAX),
        Ok(second),
        "then the oldest freed"
    );
    assert_eq!(unit.create_domain(u64::MAX), Ok(first));
    assert_eq!(unit.create_domain(u64::MAX), Err(IommuError::Exhausted));
}

fn remapping_model(frames: &HostFrames, extra: u64) -> Model<'_> {
    Model::new(
        frames,
        model::cap(2, 0),
        model::ecap(true) | model::ECAP_IR | extra,
    )
}

#[test]
fn a_remapping_unit_passes_the_interrupt_suite() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    conformance::run_interrupts(&unit, &model, [0x0010, 0x0208]);
}

#[test]
fn a_unit_without_remapping_offers_none() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert!(unit.interrupt_remapping().is_none());
    assert_eq!(
        InterruptRemapping::prepare_remapping(&unit, false, 16),
        Err(IommuError::OutOfRange)
    );
}

/// The table holds at least the entries asked for, a power of two of them,
/// no fewer than one frame's; 32-bit destinations need the unit to say it
/// takes them.
#[test]
fn the_table_is_sized_to_the_machine_and_its_destinations_to_the_unit() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert!(!InterruptRemapping::supports_extended(&unit));
    assert_eq!(
        InterruptRemapping::prepare_remapping(&unit, true, 16),
        Err(IommuError::OutOfRange),
        "no extended interrupt mode"
    );
    InterruptRemapping::prepare_remapping(&unit, false, 1000).unwrap();
    assert_eq!(
        model.register(regs::IRTA) & 0xF,
        9,
        "1024 entries: two to the size field plus one"
    );
    assert_eq!(model.register(regs::IRTA) & regs::IRTA_EIME, 0);

    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, model::ECAP_EIM);
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert!(InterruptRemapping::supports_extended(&unit));
    InterruptRemapping::prepare_remapping(&unit, true, 1).unwrap();
    assert_eq!(
        model.register(regs::IRTA) & 0xF,
        7,
        "one frame's 256 entries"
    );
    InterruptRemapping::enable_remapping(&unit).unwrap();
    let far = InterruptTarget {
        vector: 0x70,
        destination: 0x0001_0203,
        level: false,
    };
    let entry =
        InterruptRemapping::remap_interrupt(&unit, InterruptSource::Requester(0x10), far).unwrap();
    assert_eq!(model.interrupt(0x10, entry.address, entry.data), Some(far));
}

/// A machine asking for more entries than a table holds gets the largest
/// table the unit can point at.
#[test]
fn a_table_never_outgrows_what_the_unit_can_point_at() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    InterruptRemapping::prepare_remapping(&unit, false, u32::MAX).unwrap();
    assert_eq!(
        model.register(regs::IRTA) & 0xF,
        15,
        "2^16 entries, the most S names"
    );
}

#[test]
fn remapping_firmware_left_on_is_turned_off_at_take_over() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    model.firmware_left_running();
    let clock = clock();
    let _unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    assert_eq!(
        regs::low32(model.register(regs::GSTS)) & regs::GSTS_IRES,
        0,
        "firmware's table delivers nothing once the unit is taken over"
    );
}

/// An enabled table refuses compatibility interrupts even where firmware had
/// allowed them, and a refused request is reported against its source with
/// the entry it named.
#[test]
fn a_refused_interrupt_is_reported_with_its_source_and_entry() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    model.firmware_left_running();
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    InterruptRemapping::prepare_remapping(&unit, false, 16).unwrap();
    let target = InterruptTarget {
        vector: 0x44,
        destination: 0,
        level: false,
    };
    let entry =
        InterruptRemapping::remap_interrupt(&unit, InterruptSource::Requester(0x18), target)
            .unwrap();
    InterruptRemapping::enable_remapping(&unit).unwrap();
    assert_eq!(model.gcmd_overloaded(), 0, "one command per write");
    assert_eq!(
        model.interrupt(0x18, 0xFEE0_0000, 0x44),
        None,
        "compatibility blocked"
    );
    assert_eq!(model.interrupt(0x20, entry.address, entry.data), None);
    let mut faults = Vec::new();
    while unit.drain_faults(&mut |fault| faults.push(fault)) {}
    assert_eq!(
        faults,
        [
            Fault {
                stream: 0x18,
                iova: 0,
                direction: Some(Direction::Write),
                reason: FaultReason::Interrupt,
            },
            Fault {
                stream: 0x20,
                iova: u64::from(entry.entry),
                direction: Some(Direction::Write),
                reason: FaultReason::Interrupt,
            },
        ]
    );
}

/// An entry the unit could not confirm written is taken back and never
/// handed out again, so no source is ever programmed with it.
#[test]
fn an_entry_the_unit_cannot_confirm_is_never_handed_out() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = remapping_model(&frames, 0);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    InterruptRemapping::prepare_remapping(&unit, false, 16).unwrap();
    let target = InterruptTarget {
        vector: 0x44,
        destination: 0,
        level: false,
    };
    model.quirk(Quirks {
        ignore_waits: true,
        ..Quirks::default()
    });
    assert_eq!(
        InterruptRemapping::remap_interrupt(&unit, InterruptSource::Requester(1), target),
        Err(IommuError::Unconfirmed)
    );
    model.quirk(Quirks::default());
    let next =
        InterruptRemapping::remap_interrupt(&unit, InterruptSource::Requester(1), target).unwrap();
    assert_ne!(next.entry, 0, "the unconfirmed entry is not reused");
}

/// A silenced stream whose attach failed after its context was cleared is
/// blocked, not silent, so silencing it again silences it.
/// A context change the unit never confirmed may leave it caching the entry
/// it replaced, under a domain id the next context does not name, so the next
/// context published flushes every cached one rather than trusting it gone.
#[test]
fn a_context_change_left_unconfirmed_is_flushed_before_the_next_is_trusted() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = coherent_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let first = unit.create_domain(u64::MAX).unwrap();
    let second = unit.create_domain(u64::MAX).unwrap();
    unit.map(second, IOVA, PAGES[0], IO_PAGE_SIZE, Access::READ_WRITE)
        .unwrap();
    unit.silence(STREAMS[0]).unwrap();
    assert_eq!(model.access(STREAMS[0], IOVA, true), None);
    model.quirk(Quirks {
        ignore_waits: true,
        lose_context_invalidations: true,
        ..Quirks::default()
    });
    assert_eq!(unit.attach(STREAMS[0], first), Err(IommuError::Unconfirmed));
    model.quirk(Quirks::default());
    unit.attach(STREAMS[0], second).unwrap();
    assert_eq!(model.access(STREAMS[0], IOVA, true), Some(PAGES[0]));
}

#[test]
fn a_silenced_stream_whose_attach_failed_can_be_silenced_again() {
    let frames = HostFrames::new(0x1_0000_0000);
    let model = caching_model(&frames);
    let clock = clock();
    let unit = VtdUnit::new(
        &model,
        &frames,
        None,
        &clock,
        ENTRY_ADDRESS_BITS,
        UNBOUNDED_BUS,
    )
    .unwrap();
    unit.enable().unwrap();
    let domain = unit.create_domain(u64::MAX).unwrap();
    unit.silence(STREAMS[0]).unwrap();
    model.quirk(Quirks {
        ignore_waits: true,
        ..Quirks::default()
    });
    assert_eq!(
        unit.attach(STREAMS[0], domain),
        Err(IommuError::Unconfirmed)
    );
    model.quirk(Quirks::default());
    unit.silence(STREAMS[0]).unwrap();
    assert_eq!(model.access(STREAMS[0], 0x1000, true), None);
    let mut faults = Vec::new();
    unit.drain_faults(&mut |fault| faults.push(fault));
    assert!(faults.is_empty(), "{faults:?}");
}

/// A reserved domain-count encoding names no more ids than the 16-bit domain
/// field holds.
#[test]
fn a_unit_s_domain_ids_fit_the_domain_field() {
    assert_eq!(regs::Cap(model::cap(2, 0)).domains(), 256);
    assert_eq!(regs::Cap(model::cap(6, 0)).domains(), 1 << 16);
    assert_eq!(regs::Cap(model::cap(7, 0)).domains(), 1 << 16);
}
