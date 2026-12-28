//! Unit tests for the Resources report builder: that the rail's length is
//! discovered rather than declared, that every reading derives from the
//! sample it claims, and that an absent one names the reason the sample
//! itself resolved.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::blkio::{
    BlkDeviceClass, BlkDeviceName, BlkHealthCounters, BlkIoCounters, BlkQueueCounters,
};
use tairix_abi::cpufeatures::{CpuFeature, CpuFeatureSet};
use tairix_abi::display_ipc::DisplayStats;
use tairix_abi::driver::clock::ClockRate;
use tairix_abi::driver::display::{AccelCaps, DisplayDeviceReport, DisplayFormat, DisplayMode};
use tairix_abi::driver::filesystem::{MountFlags, VolumeStats};
use tairix_abi::gpu::{GpuDeviceStats, GpuUsage};
use tairix_abi::hwtree::{HwDeviceClass, HwNode, HW_NODE_ROOT};
use tairix_abi::net_ipc::{
    NetAddrFamily, NetAddrState, NetCounters, NetIfAddr, NetInterfaceCountersRecord,
    NetInterfaceRatesRecord, NetInterfaceStateRecord, NET_IF_MAX_ADDRS,
};
use tairix_abi::switchboard_ipc::FrameReport;
use tairix_abi::sysinfo::{
    CpuCoreClass, CpuInfoRecord, KernelMemoryStats, MountAvailability, MountRecord,
    MountVolumeState, VolumeHealth, VolumeIoHealthRecord, VolumeIoQueueRecord, VolumeIoStatsRecord,
    VOLUME_ID_LEN,
};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::{CapabilityId, CapabilityQuery, MemoryClass, MEMORY_CLASS_COUNT};
use tairix_controls::{CompositionBar, CompositionError, CompositionSegment, PressureKind};
use tairix_theme::SignalRole;

/// One trace's series lengths: the first series' count, and the second's for
/// a trace that draws two.
fn series_lengths(trace: &Trace) -> (usize, Option<usize>) {
    match trace {
        Trace::Absent => (0, None),
        Trace::Single { samples, .. } => (samples.len(), None),
        Trace::Duplex { into, out, .. } => (into.len(), Some(out.len())),
        Trace::Within { totals, parts, .. } => (totals.len(), Some(parts.len())),
    }
}

/// The roles a trace tints with: the first series' role, and the second's for
/// a trace that draws two.
fn series_roles(trace: &Trace) -> (Option<SignalRole>, Option<SignalRole>) {
    match trace {
        Trace::Absent => (None, None),
        Trace::Single { role, .. } => (Some(*role), None),
        Trace::Duplex {
            inbound, outbound, ..
        } => (Some(*inbound), Some(*outbound)),
        Trace::Within { whole, part, .. } => (Some(*whole), Some(*part)),
    }
}

use super::build_resource_report;
use crate::derive::{derive_summary, Hysteresis};
use crate::model::{OwnerBundles, RollingMeters, SessionReport, VolumeService};
use crate::sample::{CoreBusy, MemoryPressureSample, Sample, ScopeVerdicts};
use crate::test_host::{if_name, iface, mount_of, with_availability};
use crate::view::resources::{
    BlockBody, CompositionPart, DeviceId, HeroInstrument, RailGroup, StorageId, Trace,
};
use crate::view::{Reading, ReadingFact, ResourceDevice, ResourceReport, Unmeasured};

/// A caller holding nothing, so a refusal is a refusal of authority.
struct NoAuthority;

impl CapabilityQuery for NoAuthority {
    fn holds(&self, _capability: CapabilityId) -> bool {
        false
    }
}

/// Every optional reading scope granted, so a test about a *missing*
/// reading is about a failure to answer rather than a refusal.
const PERMITTED: ScopeVerdicts = ScopeVerdicts {
    global_process_scope: true,
    memory_pressure: true,
    hardware_scope: true,
};

/// A sample with every scope granted and nothing measured.
fn permitted() -> Sample {
    Sample {
        scopes: PERMITTED,
        ..Sample::default()
    }
}

/// The report `sample` produces under no authority at all.
fn report_of(sample: &Sample) -> ResourceReport {
    let mut meters = RollingMeters::new();
    folded_report(sample, &mut meters, &SessionReport::HEALTHY)
}

/// Fold `sample` into `meters` and build the report from them, as the service
/// does: the meters are folded once per sample and the report only reads them,
/// so a test that builds twice does not advance a trace twice.
fn folded_report(
    sample: &Sample,
    meters: &mut RollingMeters,
    session: &SessionReport,
) -> ResourceReport {
    meters.record(sample, Hysteresis::new(), session);
    build_resource_report(sample, meters, &OwnerBundles::new(), session, &NoAuthority)
}

/// The device with `id`, which the report must carry.
fn device(report: &ResourceReport, id: DeviceId) -> &ResourceDevice {
    report
        .devices
        .iter()
        .find(|device| device.id == id)
        .expect("the rail must carry this device")
}

/// The reading of the fact named `label` among a pane's blocks.
fn fact<'a>(device: &'a ResourceDevice, label: &str) -> &'a Reading {
    for block in &device.blocks {
        let facts: &[ReadingFact] = match &block.body {
            BlockBody::Facts(facts) | BlockBody::Health { facts, .. } => facts,
            _ => continue,
        };
        if let Some(found) = facts.iter().find(|fact| fact.label == label) {
            return &found.value;
        }
    }
    panic!("no pane block carries a fact named {label}");
}

/// The volume identity the one-volume fixtures use.
const VOLUME: [u8; VOLUME_ID_LEN] = [7; VOLUME_ID_LEN];

/// The block-service endpoint the fixtures' service counters name.
const DEV: u64 = 0x5953_2001;

/// The name the fixtures' device declares for itself, so a test asserting a
/// rail entry's name proves the *device* leads it rather than its volumes.
const DEVICE_NAME: BlkDeviceName = BlkDeviceName::new("virtio-blk");

/// The rail id of the device serving [`VOLUME`], as a sample carrying its
/// service counters names it.
const SERVED: DeviceId = DeviceId::Storage(StorageId::Device(DEV));

/// The rail id of [`VOLUME`] where no sample publishes a serving device for
/// it, so the volume stands as its own subject.
const UNSERVED: DeviceId = DeviceId::Storage(StorageId::Volume(VOLUME));

/// A mount of [`VOLUME`] at `target` with `total`/`avail` blocks of `block`
/// bytes each, nothing withheld.
fn mount(target: &str, block: u32, total: u64, avail: u64) -> MountRecord {
    mount_of("nvme0", target, VOLUME, block, total, avail)
}

/// A mount of [`VOLUME`] whose format withholds `free - avail` blocks from
/// ordinary allocation.
fn reserved_mount(target: &str, block: u32, total: u64, free: u64, avail: u64) -> MountRecord {
    reserve_mount(target, block, (total, free, avail), false)
}

/// [`reserved_mount`], saying whether the volume is down to its reserve.
fn reserve_mount(
    target: &str,
    block: u32,
    (total, free, avail): (u64, u64, u64),
    in_reserve: bool,
) -> MountRecord {
    MountRecord::new(
        b"nvme0",
        target.as_bytes(),
        b"arxfs",
        MountFlags::default(),
        MountVolumeState {
            usage: VolumeStats {
                block_size: block,
                in_reserve,
                total_blocks: total,
                free_blocks: free,
                avail_blocks: avail,
                files: 0,
                files_free: 0,
            },
            availability: MountAvailability::Available,
            medium: None,
        },
        VOLUME,
    )
    .expect("a valid mount record")
}

/// The board's own frame: 3,200 damaged pixels of a 2.07 M screen, resolved
/// by blending 4.2 M layer contributions.
fn frame_report() -> FrameReport {
    FrameReport {
        screen_px: 2_073_600,
        damaged_px: 3_200,
        blended_px: 4_203_904,
        opaque_px: 1_842_110,
        dirty_rects: 7,
        present_calls: 1,
        chrome_hits: 124,
        chrome_misses: 2,
        layers: 0,
    }
}

/// One accelerated graphics device with memory of its own.
fn graphics_device() -> DisplayStats {
    DisplayStats {
        seat_id: 1,
        busy_ns: 250_000_000,
        idle_ns: 750_000_000,
        engine_load: false,
        device: DisplayDeviceReport {
            mem_resident_bytes: 8 << 20,
            mem_total_bytes: 256 << 20,
            accel: Some(AccelCaps {
                max_layers: 4,
                max_width_px: 1_920,
                max_height_px: 1_080,
                per_layer_opacity: true,
                hw_scaling: false,
                band_free_blend: false,
            }),
            cursor: None,
        },
        mode: Some(DisplayMode {
            width_px: 1_920,
            height_px: 1_080,
            stride_bytes: 7_680,
            format: DisplayFormat::Bgra8888,
        }),
        clock: Some(CLOCK),
    }
}

/// A clock held below the most it runs at.
const CLOCK: ClockRate = ClockRate {
    hz: 200_000_000,
    max_hz: 500_000_000,
};

/// One CPU of `class`, whose clock the port does not measure.
fn cpu(index: u32) -> CpuInfoRecord {
    CpuInfoRecord::new(
        index,
        CpuCoreClass::Performance,
        0,
        0,
        0,
        0,
        1_000_000,
        b"Test Core",
    )
    .expect("a valid CPU record")
}

#[test]
fn the_rail_always_carries_the_processor_memory_graphics_and_machine_panes() {
    let report = report_of(&permitted());
    for id in [
        DeviceId::Cpu,
        DeviceId::Memory,
        DeviceId::Graphics,
        DeviceId::Audio,
        DeviceId::Identity,
        DeviceId::Sessions,
        DeviceId::Authority,
    ] {
        let _ = device(&report, id);
    }
    // A machine with nothing mounted and no interface has no `Storage` or
    // `Network` entry at all — the rail is what discovery found, never a
    // fixed set of classes with empty slots in it.
    assert!(!report
        .devices
        .iter()
        .any(|device| device.group == RailGroup::Storage));
    assert!(!report
        .devices
        .iter()
        .any(|device| device.group == RailGroup::Network));
}

/// The rail's `Storage` entries, in rail order, with their names.
fn storage(report: &ResourceReport) -> Vec<(DeviceId, alloc::string::String)> {
    report
        .devices
        .iter()
        .filter(|d| d.group == RailGroup::Storage)
        .map(|d| (d.id, d.name.clone()))
        .collect()
}

#[test]
fn the_rail_grows_one_entry_per_discovered_device_and_interface() {
    let sample = Sample {
        mounts: Some(alloc::vec![
            mount_of("nvme0", "System:", [7; VOLUME_ID_LEN], 4_096, 100, 40),
            mount_of("sda", "Backup:", [9; VOLUME_ID_LEN], 4_096, 200, 10),
        ]),
        net_facts: Some(alloc::vec![iface("eth0"), iface("eth1"), iface("lo")]),
        ..permitted()
    };
    let report = report_of(&sample);
    assert_eq!(storage(&report).len(), 2);
    assert_eq!(
        report
            .devices
            .iter()
            .filter(|d| d.group == RailGroup::Network)
            .count(),
        3
    );
}

#[test]
fn a_volume_states_where_its_root_is_mounted_and_under_what_policy() {
    let shown = mount_of("ARXFSRoot", "/", [7; VOLUME_ID_LEN], 4_096, 100, 40);
    // A volume no binding shows from its root states no mount point.
    let unshown = mount_of("Spare", "", [9; VOLUME_ID_LEN], 4_096, 50, 10);
    let sample = Sample {
        mounts: Some(alloc::vec![shown, unshown]),
        ..permitted()
    };
    let report = report_of(&sample);
    let root = device(
        &report,
        DeviceId::Storage(StorageId::Volume([7; VOLUME_ID_LEN])),
    );
    assert_eq!(fact(root, "/"), &Reading::measured("rw"));
    assert_eq!(fact(root, "Volumes"), &Reading::measured("1"));
    let spare = device(
        &report,
        DeviceId::Storage(StorageId::Volume([9; VOLUME_ID_LEN])),
    );
    for block in &spare.blocks {
        if let BlockBody::Facts(facts) | BlockBody::Health { facts, .. } = &block.body {
            assert!(
                facts.iter().all(|fact| !fact.label.is_empty()),
                "an unshown volume names no empty mount point"
            );
        }
    }
}

#[test]
fn volumes_sharing_one_served_device_are_one_rail_entry() {
    // Two partitions of one disk report the *same* device fold, so drawing
    // one entry each would state that disk's throughput twice.
    let root = [7; VOLUME_ID_LEN];
    let system = [8; VOLUME_ID_LEN];
    let counters = BlkIoCounters {
        read_bytes: 4 << 20,
        write_bytes: 1 << 20,
        read_ops: 512,
        write_ops: 128,
        busy_ns: 500_000_000,
        read_wait_ns: 64_000_000,
        write_wait_ns: 32_000_000,
    };
    let sample = Sample {
        mounts: Some(alloc::vec![
            mount_of("ARXFSRoot", "/", root, 4_096, 100, 40),
            mount_of("ARXFSSystem", "/System", system, 4_096, 50, 10),
        ]),
        volume_io_stats: Some(alloc::vec![
            VolumeIoStatsRecord::new(root, DEV, counters, DEVICE_NAME),
            VolumeIoStatsRecord::new(system, DEV, counters, DEVICE_NAME),
        ]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    };
    let report = report_of(&sample);
    // The **device** leads the entry, then the volumes on it: a reader
    // choosing which disk to look at must be told the disk, not a filesystem
    // that happens to sit on it.
    assert_eq!(
        storage(&report),
        alloc::vec![(
            SERVED,
            alloc::string::String::from("virtio-blk · ARXFSRoot · ARXFSSystem")
        )]
    );
    let device = device(&report, SERVED);
    assert_eq!(fact(device, "Device"), &Reading::measured("virtio-blk"));
    assert_eq!(fact(device, "Volumes"), &Reading::measured("2"));
    // Both volumes' capacities, each counted once: 240 KiB of 400 KiB and
    // 160 KiB of 200 KiB.
    assert_eq!(
        fact(device, "Capacity"),
        &Reading::measured("400.0 KiB of 600.0 KiB")
    );
    // Each volume names its own filesystem and capacity, then its mounts.
    let _ = fact(device, "ARXFSRoot");
    let _ = fact(device, "ARXFSSystem");
    let _ = fact(device, "/");
    let _ = fact(device, "/System");
}

#[test]
fn a_device_whose_driver_declares_no_name_is_named_by_its_volumes_alone() {
    // Nothing above the driver knows what the device is, so an unnamed one
    // states the absence rather than inventing an identity — and the entry
    // still reaches its volumes.
    let sample = Sample {
        mounts: Some(alloc::vec![mount_of(
            "Backup",
            "/Storage/Backup",
            VOLUME,
            4_096,
            100,
            40
        )]),
        volume_io_stats: Some(alloc::vec![VolumeIoStatsRecord::new(
            VOLUME,
            DEV,
            BlkIoCounters::default(),
            BlkDeviceName::UNNAMED,
        )]),
        ..permitted()
    };
    let report = report_of(&sample);
    assert_eq!(
        storage(&report),
        alloc::vec![(SERVED, alloc::string::String::from("Backup"))]
    );
    assert_eq!(
        fact(device(&report, SERVED), "Device"),
        &Reading::Absent(Unmeasured::Unavailable)
    );
}

#[test]
fn a_devices_health_pill_takes_the_worst_of_the_volumes_on_it() {
    // A volume that has gone unavailable overrides the device's live overlay
    // in *its own* record alone, so reading only the first volume would
    // report a healthy device with a dirty volume sitting on it. The
    // buckets are the device's own fold and identical in every record.
    let root = [7; VOLUME_ID_LEN];
    let system = [8; VOLUME_ID_LEN];
    let counters = BlkHealthCounters {
        completions: 12,
        ok: 12,
        ..BlkHealthCounters::default()
    };
    let sample = Sample {
        mounts: Some(alloc::vec![
            mount_of("ARXFSRoot", "/", root, 4_096, 100, 40),
            with_availability(
                &mount_of("ARXFSSystem", "/System", system, 512, 50, 10),
                MountAvailability::UnavailableDirty,
            ),
        ]),
        volume_io_stats: Some(alloc::vec![
            VolumeIoStatsRecord::new(root, DEV, BlkIoCounters::default(), DEVICE_NAME),
            VolumeIoStatsRecord::new(system, DEV, BlkIoCounters::default(), DEVICE_NAME),
        ]),
        volume_health: Some(alloc::vec![
            VolumeIoHealthRecord::new(root, DEV, MountAvailability::Available, counters),
            VolumeIoHealthRecord::new(system, DEV, MountAvailability::UnavailableDirty, counters),
        ]),
        ..permitted()
    };
    let report = report_of(&sample);
    let device = device(&report, SERVED);
    let health = device
        .blocks
        .iter()
        .find_map(|block| match &block.body {
            BlockBody::Health { severity, .. } => Some(*severity),
            _ => None,
        })
        .expect("the pane carries a health block");
    // The worst volume on the device decides, not whichever was read first.
    assert_eq!(health, VolumeHealth::Failing);
    // Each volume's own availability is still stated beside it.
    assert_eq!(
        fact(device, "ARXFSSystem"),
        &Reading::measured("arxfs · 20.0 KiB of 25.0 KiB · unavailable (dirty)")
    );
    // Two volumes formatted differently name both block sizes rather than
    // reporting whichever came first as the device's.
    assert_eq!(
        fact(device, "Block size"),
        &Reading::measured("4.0 KiB · 512 B")
    );
}

#[test]
fn a_device_folds_its_counters_once_however_many_mounts_project_it() {
    // Folding per mount deltas a device's cumulative counters against
    // themselves: the second fold of one sample sees the first fold's own
    // reading as the interval's earlier end, derives a nought rate, and
    // plots it. The rail then shows an idle disk and a flat trace for the
    // volume the machine is actually running from.
    let mut meters = RollingMeters::new();
    let projected = |stats: VolumeIoStatsRecord| Sample {
        mounts: Some(alloc::vec![
            mount("/", 4_096, 100, 40),
            mount("/System/Logs", 4_096, 100, 40),
            mount("/System/Settings", 4_096, 100, 40),
        ]),
        volume_io_stats: Some(alloc::vec![stats]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    };
    let first = projected(io_stats(0, 0, 0, 0, 0, 0, 0));
    let _ = folded_report(&first, &mut meters, &SessionReport::HEALTHY);
    let second = projected(io_stats(
        4 << 20,
        1 << 20,
        512,
        128,
        500_000_000,
        64_000_000,
        32_000_000,
    ));
    let report = folded_report(&second, &mut meters, &SessionReport::HEALTHY);
    let device = device(&report, SERVED);
    assert_eq!(device.hero.value, Reading::measured("5.0 MiB/s"));
    // One interval, one trace point — not one per projection.
    assert_eq!(series_lengths(&device.trend), (1, Some(1)));
    assert_eq!(meters.devices.rate_trace(SERVED).primary.len(), 1);
}

#[test]
fn a_mount_with_no_backing_volume_is_no_storage_device() {
    // The in-RAM layout directories the default namespace lays out carry no
    // volume, no capacity and no device. They are view plumbing, and
    // reporting them as disks is the per-mount defect wearing another hat.
    let sample = Sample {
        mounts: Some(alloc::vec![
            mount_of("", "/System", [0; VOLUME_ID_LEN], 0, 0, 0),
            mount_of("", "/Users", [0; VOLUME_ID_LEN], 0, 0, 0),
        ]),
        ..permitted()
    };
    assert!(storage(&report_of(&sample)).is_empty());
}

#[test]
fn another_principals_private_volume_is_no_storage_device() {
    let theirs = mount_of(
        "Letters.adf",
        "/Storage/letters",
        [3; VOLUME_ID_LEN],
        512,
        1760,
        40,
    )
    .with_owner(tairix_abi::sysinfo::MountOwner {
        uid: 1001,
        private: true,
    })
    .withheld();
    let sample = Sample {
        mounts: Some(alloc::vec![mount("System:", 4_096, 100, 40), theirs]),
        ..permitted()
    };
    assert_eq!(
        storage(&report_of(&sample)),
        [(UNSERVED, String::from("nvme0"))]
    );
}

#[test]
fn the_rail_states_a_refused_inventory_rather_than_reading_as_empty() {
    // An empty rail group and a refused one are different statements: with
    // the reading absent the report names the refusal, so the surface can
    // say so in words instead of showing nothing.
    let refused = Sample {
        scopes: ScopeVerdicts {
            hardware_scope: false,
            ..PERMITTED
        },
        ..Sample::default()
    };
    let report = report_of(&refused);
    assert_eq!(report.interfaces_absent, Some(Unmeasured::NotPermitted));

    let answered = Sample {
        net_facts: Some(alloc::vec![]),
        ..permitted()
    };
    assert_eq!(report_of(&answered).interfaces_absent, None);
}

#[test]
fn the_machine_group_carries_no_trace_because_its_readings_are_facts() {
    let report = report_of(&permitted());
    for id in [DeviceId::Identity, DeviceId::Sessions, DeviceId::Authority] {
        let machine = device(&report, id);
        assert!(
            machine.trend.is_empty(),
            "a fact pane has no rate to plot, and the absent instrument says so"
        );
        assert_eq!(machine.hero.instrument, HeroInstrument::default());
    }
}

#[test]
fn the_resource_panes_carry_both_a_trace_and_a_share_bar() {
    let sample = Sample {
        cpu_busy_permille: Some(180),
        memory_pressure: Some(MemoryPressureSample {
            band: 2,
            total_bytes: 16_000_000_000,
            free_bytes: 7_520_000_000,
        }),
        ..permitted()
    };
    // Recorded, because a trace is a history: a report built on fresh meters
    // has nothing to plot and would prove nothing about the instrument.
    let mut hysteresis = Hysteresis::new();
    let mut meters = RollingMeters::new();
    for _ in 0..2 {
        let _ = derive_summary(&sample, &mut hysteresis);
        meters.record(&sample, hysteresis, &SessionReport::HEALTHY);
    }
    let report = folded_report(&sample, &mut meters, &SessionReport::HEALTHY);
    // The two answer different questions, and the boards draw both on each of
    // these panes: the trace says what the resource has been doing, the bar
    // how much of it is in use now.
    let cpu = &device(&report, DeviceId::Cpu).hero.instrument;
    assert!(!cpu.trace.is_empty(), "the processor plots its own history");
    assert_eq!(cpu.track, Some(Some(180)));
    let memory = &device(&report, DeviceId::Memory).hero.instrument;
    assert!(
        !memory.trace.is_empty(),
        "memory plots its committed-share history too"
    );
    assert_eq!(memory.track, Some(Some(530)));
}

#[test]
fn a_core_whose_clock_is_unmeasured_reads_absent_never_a_nominal_figure() {
    let sample = Sample {
        cpu_info: Some(alloc::vec![cpu(0)]),
        core_busy: alloc::vec![CoreBusy {
            cpu: 0,
            permille: Some(410),
        }],
        ..permitted()
    };
    let report = report_of(&sample);
    let grid = device(&report, DeviceId::Cpu)
        .blocks
        .iter()
        .find_map(|block| match &block.body {
            BlockBody::Cores(cells) => Some(cells),
            _ => None,
        })
        .expect("the CPU pane must carry its per-core grid");
    assert_eq!(grid.len(), 1);
    assert_eq!(grid[0].busy, Reading::measured("41%"));
    assert_eq!(
        grid[0].clock,
        Reading::Absent(Unmeasured::Unavailable),
        "a port that measures no clock reports none, never an assumed nominal"
    );
}

#[test]
fn the_per_core_grid_states_its_absence_when_the_inventory_did_not_answer() {
    let report = report_of(&permitted());
    let cpu = device(&report, DeviceId::Cpu);
    assert!(cpu.blocks.iter().any(|block| matches!(
        &block.body,
        BlockBody::Absence(text) if text.contains("unavailable")
    )));
}

#[test]
fn a_storage_devices_capacity_comes_from_its_volumes_block_counts() {
    let sample = Sample {
        mounts: Some(alloc::vec![mount("System:", 4_096, 100, 40)]),
        ..permitted()
    };
    let report = report_of(&sample);
    // With no service counters published there is no serving device to
    // group on, so the volume stands as its own subject.
    let volume = device(&report, UNSERVED);
    // 60 of 100 blocks of 4 KiB used.
    assert_eq!(
        fact(volume, "Capacity"),
        &Reading::measured("240.0 KiB of 400.0 KiB")
    );
    // With no service counters its busy share is unmeasured, and the rail
    // says so rather than standing in how full it is.
    assert_eq!(volume.reading, Reading::Absent(Unmeasured::Unavailable));
}

#[test]
fn a_withheld_reserve_is_free_space_on_the_medium_not_used_space() {
    // 100 blocks of 4 KiB: 40 unallocated, of which only 30 may be handed
    // out. The reserve is empty, so it belongs to neither the used figure
    // nor the share — reporting it as spent would show a volume fuller
    // than it is.
    let sample = Sample {
        mounts: Some(alloc::vec![reserved_mount("System:", 4_096, 100, 40, 30)]),
        ..permitted()
    };
    let report = report_of(&sample);
    let volume = device(&report, UNSERVED);
    assert_eq!(
        fact(volume, "Capacity"),
        &Reading::measured("240.0 KiB of 400.0 KiB")
    );
    // And the row that states what may still be allocated is named for
    // that figure, which on a reserved format is the smaller one.
    assert_eq!(fact(volume, "Available"), &Reading::measured("120.0 KiB"));
}

#[test]
fn a_volume_down_to_its_reserve_is_stated_on_its_device() {
    let sample = Sample {
        mounts: Some(alloc::vec![reserve_mount(
            "System:",
            4_096,
            (100, 10, 0),
            true
        )]),
        ..permitted()
    };
    let report = report_of(&sample);
    let volume = device(&report, UNSERVED);
    assert_eq!(
        fact(volume, "Space"),
        &Reading::measured("down to its reserve: ordinary writes may be refused")
    );
    // A volume with room outside its reserve says nothing of it.
    let sample = Sample {
        mounts: Some(alloc::vec![reserved_mount("System:", 4_096, 100, 40, 30)]),
        ..permitted()
    };
    let report = report_of(&sample);
    let volume = device(&report, UNSERVED);
    assert!(volume.blocks.iter().all(|block| match &block.body {
        BlockBody::Facts(facts) | BlockBody::Health { facts, .. } => {
            facts.iter().all(|fact| fact.label != "Space")
        }
        _ => true,
    }));
}

/// A volume's cumulative service counters, as one sample reports them.
fn io_stats(
    read_bytes: u64,
    write_bytes: u64,
    read_ops: u64,
    write_ops: u64,
    busy_ns: u64,
    read_wait_ns: u64,
    write_wait_ns: u64,
) -> VolumeIoStatsRecord {
    VolumeIoStatsRecord::new(
        VOLUME,
        DEV,
        BlkIoCounters {
            read_bytes,
            write_bytes,
            read_ops,
            write_ops,
            busy_ns,
            read_wait_ns,
            write_wait_ns,
        },
        DEVICE_NAME,
    )
}

/// A volume's queue occupancy on a solid-state device's budget.
fn io_queue(in_flight: u64, depth_sum: u64, samples: u64) -> VolumeIoQueueRecord {
    VolumeIoQueueRecord::new(
        VOLUME,
        DEV,
        BlkQueueCounters {
            in_flight,
            queue_depth_sum: depth_sum,
            queue_samples: samples,
        },
        BlkDeviceClass::SolidState.budget(),
    )
}

/// A one-volume sample carrying `stats` and `queue` over a one-second
/// interval.
fn volume_sample(stats: VolumeIoStatsRecord, queue: Option<VolumeIoQueueRecord>) -> Sample {
    Sample {
        mounts: Some(alloc::vec![mount("System:", 4_096, 100, 40)]),
        volume_io_stats: Some(alloc::vec![stats]),
        volume_io_queue: queue.map(|queue| alloc::vec![queue]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    }
}

#[test]
fn a_volumes_first_sample_yields_no_rate_at_all() {
    // A cumulative total is not a rate: with only one reading there is no
    // interval to divide by, so every derived row states its absence rather
    // than reading as an idle disk.
    let sample = volume_sample(
        io_stats(1 << 20, 0, 256, 0, 100_000_000, 40_000_000, 0),
        Some(io_queue(1, 256, 256)),
    );
    let report = report_of(&sample);
    let volume = device(&report, SERVED);
    for label in ["Utilisation", "Await, read", "Service time", "Queue depth"] {
        assert_eq!(
            fact(volume, label),
            &Reading::Absent(Unmeasured::Unavailable),
            "{label} has no interval to derive over on a first sample"
        );
    }
    assert_eq!(volume.hero.value, Reading::Absent(Unmeasured::Unavailable));
    // The instant gauge needs no interval, so it reads on the first sample —
    // against the ceiling the device's own class permits.
    assert_eq!(
        fact(volume, "In-flight requests"),
        &Reading::measured(format!(
            "1 of {}",
            BlkDeviceClass::SolidState.budget().queue_depth
        ))
    );
}

#[test]
fn a_volumes_service_block_derives_every_row_from_two_samples() {
    // Between the two samples: 4 MiB read in 512 ops, 1 MiB written in 128,
    // the device busy for half the second, reads waiting 64 ms in total and
    // writes 32 ms. Every row below is one of those deltas over another.
    let mut meters = RollingMeters::new();
    let first = volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), Some(io_queue(0, 0, 0)));
    let _ = folded_report(&first, &mut meters, &SessionReport::HEALTHY);
    let second = volume_sample(
        io_stats(
            4 << 20,
            1 << 20,
            512,
            128,
            500_000_000,
            64_000_000,
            32_000_000,
        ),
        Some(io_queue(3, 1_280, 640)),
    );
    let report = folded_report(&second, &mut meters, &SessionReport::HEALTHY);
    let volume = device(&report, SERVED);

    // busy_ns delta over the interval.
    assert_eq!(fact(volume, "Utilisation"), &Reading::measured("50%"));
    // wait_ns delta over the matching ops delta: 64 ms / 512 = 125 us.
    assert_eq!(fact(volume, "Await, read"), &Reading::measured("125.0 us"));
    // 32 ms / 128 = 250 us.
    assert_eq!(fact(volume, "Await, write"), &Reading::measured("250.0 us"));
    // busy_ns delta over every request that completed: 500 ms / 640.
    assert_eq!(fact(volume, "Service time"), &Reading::measured("781.2 us"));
    // depth sum delta over arrivals delta: 1280 / 640 = 2.00.
    assert_eq!(fact(volume, "Queue depth"), &Reading::measured("2.00 mean"));
    assert_eq!(
        fact(volume, "In-flight requests"),
        &Reading::measured("3 of 32")
    );
    // The queue record carries the budget, so the capacity block states the
    // envelope the device is really served with.
    let budget = BlkDeviceClass::SolidState.budget();
    assert_eq!(
        fact(volume, "Device class budget"),
        &Reading::measured(format!(
            "{} deep · {} deadline",
            budget.queue_depth,
            crate::format::format_latency(budget.deadline_ns)
        ))
    );

    // The hero is the rate, split by direction and traced duplex.
    assert_eq!(volume.hero.value, Reading::measured("5.0 MiB/s"));
    assert!(volume
        .hero
        .context
        .iter()
        .any(|line| line.contains("4.0 MiB/s read") && line.contains("1.0 MiB/s write")));
    assert!(volume
        .hero
        .context
        .iter()
        .any(|line| line.contains("640 IOPS") && line.contains("50% utilised")));
    let instrument = &volume.hero.instrument;
    assert_eq!(series_lengths(&instrument.trace), (1, Some(1)));
    // Reads and writes are separate directions, each in its own colour: one
    // hue for both said nothing about which way the bytes went.
    assert_eq!(
        series_roles(&instrument.trace),
        (Some(SignalRole::DiskRead), Some(SignalRole::DiskWrite))
    );
    // The rail states how busy the device is — the same utilisation, not the
    // 60% the volume holds — and its trace carries both directions so the
    // sidebar shows writes too.
    assert_eq!(volume.reading, Reading::measured("50%"));
    assert_eq!(series_lengths(&volume.trend), (1, Some(1)));
    assert_eq!(
        series_roles(&volume.trend),
        (Some(SignalRole::DiskRead), Some(SignalRole::DiskWrite))
    );
}

#[test]
fn a_denied_queue_scope_costs_the_queue_rows_alone() {
    // The service counters are ungated and the queue counters are not, so a
    // caller without the kernel scope still reads its utilisation and await
    // while the two queue rows state that they were not permitted.
    let mut meters = RollingMeters::new();
    let denied = ScopeVerdicts {
        memory_pressure: false,
        ..PERMITTED
    };
    let first = Sample {
        scopes: denied,
        ..volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), None)
    };
    let _ = folded_report(&first, &mut meters, &SessionReport::HEALTHY);
    let second = Sample {
        scopes: denied,
        ..volume_sample(
            io_stats(4 << 20, 0, 512, 0, 500_000_000, 64_000_000, 0),
            None,
        )
    };
    let report = folded_report(&second, &mut meters, &SessionReport::HEALTHY);
    let volume = device(&report, SERVED);
    assert_eq!(fact(volume, "Utilisation"), &Reading::measured("50%"));
    assert_eq!(fact(volume, "Await, read"), &Reading::measured("125.0 us"));
    for label in ["Queue depth", "In-flight requests"] {
        assert_eq!(
            fact(volume, label),
            &Reading::Absent(Unmeasured::NotPermitted),
            "{label} is gated on the kernel scope and says which refusal"
        );
    }
}

#[test]
fn a_sample_with_no_counters_breaks_the_series_rather_than_deltaing_over_the_gap() {
    // The counters are cumulative since attach, so deltaing a fresh reading
    // against a stale one — or against nought — would report a whole
    // lifetime's transfer as one interval's rate. A sample the query could
    // not answer therefore makes the next one a first sample again.
    let mut meters = RollingMeters::new();
    let low = io_stats(1 << 20, 0, 128, 0, 100_000_000, 16_000_000, 0);
    let high = io_stats(64 << 20, 0, 8_192, 0, 900_000_000, 512_000_000, 0);
    let steps = [
        volume_sample(low, None),
        // The query did not answer this cycle.
        Sample {
            volume_io_stats: None,
            ..volume_sample(low, None)
        },
        volume_sample(high, None),
    ];
    let mut last = None;
    for sample in steps {
        last = Some(folded_report(&sample, &mut meters, &SessionReport::HEALTHY));
    }
    let report = last.expect("three samples were folded");
    let volume = device(&report, SERVED);
    assert_eq!(volume.hero.value, Reading::Absent(Unmeasured::Unavailable));
    assert_eq!(
        fact(volume, "Utilisation"),
        &Reading::Absent(Unmeasured::Unavailable)
    );
    assert!(
        volume.trend.is_empty(),
        "no interval was measurable, so no point was plotted"
    );
}

#[test]
fn the_graphics_utilisation_is_an_interval_share_and_breaks_on_a_gap() {
    // `busy_ns` is cumulative since the display service started, so the share
    // must be a delta over the sample's own interval. A cycle the query could
    // not answer makes the next one a first sample again, rather than
    // reporting a whole service lifetime's occupancy as this interval's.
    let mut meters = RollingMeters::new();
    let graphics = |busy_ns: u64, elapsed_ns: Option<u64>, present: bool| Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: present.then(|| {
            alloc::vec![DisplayStats {
                busy_ns,
                ..graphics_device()
            }]
        }),
        elapsed_ns,
        ..permitted()
    };
    let step = |meters: &mut RollingMeters, sample: &Sample| {
        folded_report(sample, meters, &SessionReport::HEALTHY)
    };

    let _ = step(&mut meters, &graphics(NANOS_PER_SEC_U64, None, true));
    // A quarter of a one-second interval spent busy.
    let report = step(
        &mut meters,
        &graphics(1_250_000_000, Some(NANOS_PER_SEC_U64), true),
    );
    assert_eq!(
        fact(device(&report, DeviceId::Graphics), "Device utilisation"),
        &Reading::measured("25%")
    );
    assert_eq!(
        utilisation_trend(&report).0,
        [250],
        "the one interval measured"
    );

    // The query does not answer, then answers a far larger total: the share
    // must be absent both times rather than deltaing over the gap.
    let report = step(&mut meters, &graphics(0, Some(NANOS_PER_SEC_U64), false));
    assert_eq!(
        fact(device(&report, DeviceId::Graphics), "Device utilisation"),
        &Reading::Absent(Unmeasured::Unavailable),
        "permitted but unanswered: a fault to show, not a refusal"
    );
    let report = step(
        &mut meters,
        &graphics(9_000_000_000, Some(NANOS_PER_SEC_U64), true),
    );
    assert_eq!(
        fact(device(&report, DeviceId::Graphics), "Device utilisation"),
        &Reading::Absent(Unmeasured::Unavailable),
        "the sample after an absent one is a first sample again"
    );
    assert_eq!(
        utilisation_trend(&report).0,
        [250],
        "an interval nobody measured adds no point"
    );
}

/// The device's utilisation as the head of the Compositor pane graphs it: its
/// samples and its caption.
fn utilisation_trend(report: &ResourceReport) -> (Vec<u16>, String) {
    let hero = &device(report, DeviceId::Graphics).hero;
    let Trace::Single { samples, .. } = &hero.instrument.trace else {
        panic!("one trace: {:?}", hero.instrument);
    };
    (samples.clone(), hero.caption.clone())
}

/// The Compositor pane's graph of its frames' damage: its samples and its
/// caption.
fn damage_trend(report: &ResourceReport) -> (Vec<u16>, String) {
    device(report, DeviceId::Graphics)
        .blocks
        .iter()
        .find(|block| block.title == "COMPOSITOR")
        .and_then(|block| match &block.body {
            BlockBody::Trend {
                trace: Trace::Single { samples, .. },
                caption,
            } => Some((samples.clone(), caption.clone())),
            _ => None,
        })
        .expect("the pane graphs its frames")
}

/// The device's load is what the pane is read for, so it stands at its head
/// with the clock it runs at, and the rail reads the same.
#[test]
fn the_display_device_s_load_and_clock_head_the_compositor_pane() {
    let mut meters = RollingMeters::new();
    let sample = |busy_ns| Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: Some(alloc::vec![DisplayStats {
            busy_ns,
            ..graphics_device()
        }]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    };
    let first = folded_report(&sample(0), &mut meters, &SessionReport::HEALTHY);
    let pane = device(&first, DeviceId::Graphics);
    assert_eq!(pane.hero.value, Reading::Absent(Unmeasured::Unavailable));
    assert_eq!(pane.reading, Reading::Absent(Unmeasured::Unavailable));

    let report = folded_report(&sample(250_000_000), &mut meters, &SessionReport::HEALTHY);
    let pane = device(&report, DeviceId::Graphics);
    assert_eq!(pane.hero.value, Reading::measured("25"));
    assert_eq!(pane.hero.unit, "% utilised");
    assert_eq!(
        pane.hero.context,
        [
            "Running at 200 MHz of 500 MHz",
            "Video memory: 8.0 MiB of 256.0 MiB"
        ]
    );
    assert_eq!(pane.reading, Reading::measured("25%"));
    assert_eq!(pane.trend, Trace::single(SignalRole::Gpu, alloc::vec![250]));
    assert_eq!(
        fact(pane, "Clock"),
        &Reading::measured("200 MHz of 500 MHz")
    );
}

/// A desktop that recomposes nothing reads noughts, and every graph of it
/// runs on: what it did before is what a reader came to see.
#[test]
fn a_still_desktop_reads_nought_and_keeps_its_graph() {
    let still = FrameReport {
        screen_px: 1_920 * 1_080,
        damaged_px: 0,
        blended_px: 0,
        opaque_px: 0,
        dirty_rects: 0,
        present_calls: 0,
        chrome_hits: 0,
        chrome_misses: 0,
        layers: 0,
    };
    let whole = FrameReport {
        damaged_px: still.screen_px,
        dirty_rects: 1,
        ..still
    };
    for display_stats in [None, Some(alloc::vec![graphics_device()])] {
        let sample = Sample {
            display_stats,
            ..permitted()
        };
        let mut meters = RollingMeters::new();
        let mut last = None;
        for frame in [whole, still, still] {
            let session = SessionReport {
                frame: Some(frame),
                ..SessionReport::HEALTHY
            };
            last = Some(folded_report(&sample, &mut meters, &session));
        }
        let report = last.expect("three samples were folded");
        assert_eq!(
            damage_trend(&report),
            (
                alloc::vec![1_000, 0, 0],
                String::from("0 px damaged by the last frame · 2.0M px full scale")
            )
        );
        let pane = device(&report, DeviceId::Graphics);
        for (label, reading) in [
            ("Damaged", "0 px"),
            ("Blended contributions", "0 px"),
            ("Overdraw", "nothing damaged"),
            ("Dirty rectangles", "0"),
        ] {
            assert_eq!(fact(pane, label), &Reading::measured(reading), "{label}");
        }
        if sample.display_stats.is_none() {
            assert_eq!(pane.hero.value, Reading::measured("0"));
            assert_eq!(pane.hero.unit, "px blended");
            assert_eq!(pane.reading, Reading::measured("0 px"));
            assert_eq!(
                pane.hero.instrument.trace,
                Trace::single(SignalRole::Gpu, alloc::vec![1_000, 0, 0])
            );
        }
    }
}

/// Each GPU a driver serves has a pane of its own under the display path,
/// headed by its load and its clock.
#[test]
fn every_gpu_served_has_a_pane_of_its_load_its_clocks_and_its_memory() {
    let gpu = |node, busy_ns| GpuDeviceStats {
        node,
        usage: GpuUsage {
            busy_ns,
            idle_ns: 0,
            clock: Some(ClockRate {
                hz: 500_000_000,
                max_hz: 500_000_000,
            }),
            memory_clock: (node == 71).then_some(CLOCK),
            mem_used_bytes: 32 << 20,
            mem_total_bytes: 1 << 30,
            contexts: 2,
        },
    };
    let mut meters = RollingMeters::new();
    let mut read = |gpus: Vec<GpuDeviceStats>| {
        let sample = Sample {
            gpu_stats: Some(gpus),
            elapsed_ns: Some(NANOS_PER_SEC_U64),
            ..permitted()
        };
        folded_report(&sample, &mut meters, &SessionReport::HEALTHY)
    };
    let _ = read(alloc::vec![gpu(71, 0), gpu(72, 0)]);
    let report = read(alloc::vec![gpu(71, 600_000_000), gpu(72, 0)]);
    let named: Vec<(&str, DeviceId)> = report
        .devices
        .iter()
        .filter(|device| device.group == RailGroup::Graphics)
        .map(|device| (device.name.as_str(), device.id))
        .collect();
    assert_eq!(
        named,
        [
            ("Compositor", DeviceId::Graphics),
            ("GPU 1", DeviceId::Gpu(71)),
            ("GPU 2", DeviceId::Gpu(72)),
        ]
    );
    let first = device(&report, DeviceId::Gpu(71));
    assert_eq!(first.reading, Reading::measured("60%"));
    assert_eq!(first.hero.value, Reading::measured("60"));
    assert_eq!(first.hero.unit, "% busy");
    assert_eq!(first.hero.caption, "100% full scale · time work was on it");
    assert_eq!(
        first.hero.context,
        [
            "Running at 500 MHz of 500 MHz",
            "32.0 MiB of 1.0 GiB held by its clients"
        ]
    );
    assert_eq!(
        fact(first, "Memory path clock"),
        &Reading::measured("200 MHz of 500 MHz")
    );
    assert_eq!(fact(first, "Contexts"), &Reading::measured("2"));
    let second = device(&report, DeviceId::Gpu(72));
    assert_eq!(second.reading, Reading::measured("0%"));
    assert_eq!(
        fact(second, "Memory path clock"),
        &Reading::Absent(Unmeasured::NoInterface)
    );

    let report = read(alloc::vec![gpu(71, 600_000_000)]);
    assert_eq!(
        device(&report, DeviceId::Gpu(71)).name,
        "GPU",
        "the only one needs no number"
    );
    assert!(report
        .devices
        .iter()
        .all(|device| device.id != DeviceId::Gpu(72)));
}

#[test]
fn the_graphics_utilisation_names_what_it_counts() {
    let mut meters = RollingMeters::new();
    let graphics = |busy_ns: u64, engine_load: bool| Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: Some(alloc::vec![DisplayStats {
            busy_ns,
            engine_load,
            ..graphics_device()
        }]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    };
    for (engine_load, measure) in [(true, "compositing load"), (false, "time presenting")] {
        let _ = folded_report(
            &graphics(0, engine_load),
            &mut meters,
            &SessionReport::HEALTHY,
        );
        let report = folded_report(
            &graphics(140_000_000, engine_load),
            &mut meters,
            &SessionReport::HEALTHY,
        );
        let pane = device(&report, DeviceId::Graphics);
        assert_eq!(fact(pane, "Device utilisation"), &Reading::measured("14%"));
        assert_eq!(fact(pane, "Measured as"), &Reading::measured(measure));
        let (samples, caption) = utilisation_trend(&report);
        assert_eq!(samples.last(), Some(&140));
        assert_eq!(caption, format!("100% full scale · {measure}"));
    }
}

#[test]
fn an_unmounted_volume_leaks_neither_its_counters_nor_its_trace() {
    // Two samples give the volume a rate. It is then unmounted, and the same
    // id returns: its first sample after the return must again yield no rate,
    // which is only true if the fold dropped its counters and its history
    // with the mount.
    let mut meters = RollingMeters::new();
    let stats = io_stats(4 << 20, 0, 512, 0, 500_000_000, 64_000_000, 0);
    for sample in [
        volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), None),
        volume_sample(stats, None),
    ] {
        let _ = folded_report(&sample, &mut meters, &SessionReport::HEALTHY);
    }
    let id = SERVED;
    assert!(!meters.devices.rate_trace(id).is_empty());

    // Unmounted: the sample names no volume at all.
    let _ = folded_report(&permitted(), &mut meters, &SessionReport::HEALTHY);
    assert!(meters.devices.rate_trace(id).is_empty());
    assert_eq!(meters.devices.volume_service(id), VolumeService::default());

    // Back again, with the counters the departed volume left behind: the
    // first sample after the return is a first sample, so there is no rate.
    let report = folded_report(
        &volume_sample(stats, None),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let volume = device(&report, id);
    assert_eq!(volume.hero.value, Reading::Absent(Unmeasured::Unavailable));
    assert_eq!(
        fact(volume, "Utilisation"),
        &Reading::Absent(Unmeasured::Unavailable)
    );
}

/// A sample naming `eth0` with `rx`/`tx` cumulative bytes on it, over a
/// one-second interval.
fn interface_sample(rx: u64, tx: u64) -> Sample {
    Sample {
        net_facts: Some(alloc::vec![iface("eth0")]),
        net_counters: Some(alloc::vec![NetInterfaceCountersRecord {
            name: if_name(b"eth0"),
            counters: NetCounters {
                rx_bytes: rx,
                tx_bytes: tx,
                ..NetCounters::default()
            },
        }]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    }
}

#[test]
fn an_interface_entry_carries_the_trace_its_counters_derive() {
    // The rail folds every interface's cumulative counters; an entry that
    // then drew no trace would be measuring and discarding. A rate has no
    // ceiling to fill a bar against, so the hero trends duplex rather than
    // tracking.
    let mut meters = RollingMeters::new();
    let first = interface_sample(0, 0);
    let _ = folded_report(&first, &mut meters, &SessionReport::HEALTHY);
    let report = folded_report(
        &interface_sample(4 << 20, 1 << 20),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let eth0 = device(&report, DeviceId::Interface(if_name(b"eth0")));
    assert_eq!(series_lengths(&eth0.trend), (1, Some(1)));
    let instrument = &eth0.hero.instrument;
    assert_eq!(series_lengths(&instrument.trace), (1, Some(1)));
    // Its own direction pair, not file I/O's, so a network pane still reads
    // as network while receive and send separate.
    for trace in [&eth0.trend, &instrument.trace] {
        assert_eq!(
            series_roles(trace),
            (Some(SignalRole::NetReceive), Some(SignalRole::NetSend))
        );
    }
    // Four mebibytes a second is the peak, so it tops the box and the send
    // side is read against that same scale.
    assert_eq!(
        duplex_points(&eth0.trend),
        (alloc::vec![1000], alloc::vec![250])
    );
    assert!(
        eth0.hero.caption.starts_with("4.0 MiB/s full scale"),
        "{}",
        eth0.hero.caption
    );
}

/// The stack serves its rates in bits; the pane spells them in bytes, as the
/// trace of the interface's own byte counters beside them is drawn.
#[test]
fn an_interfaces_served_rate_is_spelled_in_bytes_as_its_trace_is() {
    let sample = Sample {
        net_rates: Some(alloc::vec![NetInterfaceRatesRecord {
            name: if_name(b"eth0"),
            window: tairix_abi::Duration64::from_secs(1),
            rx_pps: 10,
            rx_bps: 8 * 1024,
            tx_pps: 5,
            tx_bps: 8 * 512,
        }]),
        ..interface_sample(0, 0)
    };
    let report = report_of(&sample);
    let eth0 = device(&report, DeviceId::Interface(if_name(b"eth0")));
    assert_eq!(
        eth0.reading,
        Reading::measured(alloc::string::String::from("1.5 KiB/s"))
    );
    assert_eq!(
        eth0.hero.context.first().map(alloc::string::String::as_str),
        Some("1.0 KiB/s in · 512 B/s out")
    );
}

/// A duplex trace's two series, or a failure naming what it was instead.
fn duplex_points(trace: &Trace) -> (Vec<u16>, Vec<u16>) {
    match trace {
        Trace::Duplex { into, out, .. } => (into.clone(), out.clone()),
        other => panic!("a byte rate traces duplex: {other:?}"),
    }
}

#[test]
fn a_storage_devices_rail_entry_reads_how_busy_it_is_not_how_full() {
    // The volume holds 60% of its blocks; over the interval the device was
    // busy for a quarter of it.
    let mut meters = RollingMeters::new();
    let _ = folded_report(
        &volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), None),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let report = folded_report(
        &volume_sample(io_stats(1 << 20, 0, 64, 0, 250_000_000, 8_000_000, 0), None),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let volume = device(&report, SERVED);
    assert_eq!(volume.reading, Reading::measured("25%"));
    assert_eq!(
        fact(volume, "Utilisation"),
        &Reading::measured("25%"),
        "one figure, read the same in the rail and in the pane"
    );
}

#[test]
fn a_storage_devices_first_sample_reads_its_busy_share_as_unmeasured() {
    // A cumulative busy time is not a share: with one reading there is no
    // interval to divide by, so the rail states the absence, never a nought.
    let report = report_of(&volume_sample(
        io_stats(1 << 20, 0, 64, 0, 250_000_000, 0, 0),
        None,
    ));
    assert_eq!(
        device(&report, SERVED).reading,
        Reading::Absent(Unmeasured::Unavailable)
    );
}

#[test]
fn ordinary_disk_traffic_is_drawn_where_a_reader_can_see_it() {
    // Every byte trace was read against a fixed gigabyte a second, so the half
    // a mebibyte a second a desktop disk moves drew under a pixel and the rail
    // showed a working disk as idle.
    let mut meters = RollingMeters::new();
    let _ = folded_report(
        &volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), None),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let report = folded_report(
        &volume_sample(
            io_stats(
                512 << 10,
                128 << 10,
                64,
                16,
                10_000_000,
                1_000_000,
                1_000_000,
            ),
            None,
        ),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let volume = device(&report, SERVED);
    assert_eq!(
        duplex_points(&volume.trend),
        (alloc::vec![1000], alloc::vec![250]),
        "the peak tops its box, and writes are read against the same scale"
    );
    assert_eq!(
        volume.hero.instrument.trace, volume.trend,
        "the pane draws the rail's trace"
    );
    assert_eq!(
        volume.hero.caption,
        "512.0 KiB/s full scale · read above, write below"
    );
}

#[test]
fn a_trace_with_no_points_states_no_scale() {
    let report = report_of(&volume_sample(io_stats(0, 0, 0, 0, 0, 0, 0), None));
    let volume = device(&report, SERVED);
    assert!(volume.trend.is_empty());
    assert_eq!(volume.hero.caption, "read above, write below");
}

/// A band reads as the System Information API names it, so one machine reads
/// alike here, in `top`, in `sysinfo` and on the System Monitor screensaver.
#[test]
fn the_memory_pane_names_every_band_as_the_system_information_api_does() {
    use tairix_abi::sysinfo::{MemoryPressureBand, PRESSURE_BAND_NAMES};

    for (depth, name) in PRESSURE_BAND_NAMES.iter().enumerate() {
        let sample = Sample {
            pressure_band: Some(MemoryPressureBand {
                band: u8::try_from(depth).expect("fits"),
                reserved: [0; 7],
            }),
            ..permitted()
        };
        let report = report_of(&sample);
        let memory = device(&report, DeviceId::Memory);
        assert_eq!(
            fact(memory, "Pressure band"),
            &Reading::measured(alloc::string::String::from(*name)),
            "band {depth}"
        );
    }
}

/// What is committed and what is available make up the whole: memory promised
/// to a program counts against what is available before it is touched, while
/// its frames are still free.
#[test]
fn what_is_available_is_what_is_not_committed() {
    let total = 16 << 30;
    let sample = Sample {
        memory_pressure: Some(MemoryPressureSample {
            band: 0,
            total_bytes: total,
            free_bytes: 4 << 30,
        }),
        kernel_memory: Some(kernel_memory(total, total / 2, total / 2)),
        ..permitted()
    };
    let report = report_of(&sample);
    let hero = &device(&report, DeviceId::Memory).hero;
    assert_eq!(hero.context[0], "75% committed \u{b7} 4.0 GiB available");
    assert_eq!(hero.value, Reading::measured("12.0 GiB"));
}

#[test]
fn the_memory_entry_carries_its_own_committed_share_trace() {
    // Its trace is the memory reading's own history, never the CPU's and
    // never an empty vector dressed up as a decision.
    let mut hysteresis = Hysteresis::new();
    let mut meters = RollingMeters::new();
    let sample = Sample {
        memory_pressure: Some(MemoryPressureSample {
            band: 0,
            total_bytes: 16_000_000_000,
            free_bytes: 7_520_000_000,
        }),
        cpu_busy_permille: Some(180),
        ..permitted()
    };
    for _ in 0..2 {
        let _ = derive_summary(&sample, &mut hysteresis);
        meters.record(&sample, hysteresis, &SessionReport::HEALTHY);
    }
    // Built directly: the meters carry exactly the two samples folded above,
    // and building a report must not add a third point.
    let report = build_resource_report(
        &sample,
        &meters,
        &OwnerBundles::new(),
        &SessionReport::HEALTHY,
        &NoAuthority,
    );
    assert_eq!(
        device(&report, DeviceId::Memory).trend,
        Trace::single(SignalRole::Memory, alloc::vec![530, 530])
    );
}

/// Building a report reads the meters and folds nothing, so a trace's
/// horizontal axis is *time* — one slot per sample — and not "reports since I
/// started watching".
///
/// The session's frame report arrives several times a second while the
/// compositor is busy and not at all while it is quiet, and each one rebuilds
/// an open panel. Folding in the builder therefore advanced the display path's
/// trace in bursts and stalled it between them, and dragged the storage and
/// interface traces along on seat and owner-bundle reports too.
#[test]
fn rebuilding_a_report_never_advances_a_trace() {
    let mut meters = RollingMeters::new();
    let sample = Sample {
        memory_pressure: Some(MemoryPressureSample {
            band: 0,
            total_bytes: 16_000_000_000,
            free_bytes: 7_520_000_000,
        }),
        cpu_busy_permille: Some(180),
        net_facts: Some(alloc::vec![iface("eth0")]),
        display_stats: Some(alloc::vec![graphics_device()]),
        cpu_load: Some(alloc::vec![load(0, 1_000, 10)]),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    };
    // Two samples, so the scheduler's trace holds a point, then a handful of
    // rebuilds as reports would drive.
    meters.record(&sample, Hysteresis::new(), &SessionReport::HEALTHY);
    let later = Sample {
        cpu_load: Some(alloc::vec![load(0, 3_000, 30)]),
        ..sample.clone()
    };
    meters.record(&later, Hysteresis::new(), &SessionReport::HEALTHY);
    let sample = later;
    let after_fold = (
        device(
            &build_resource_report(
                &sample,
                &meters,
                &OwnerBundles::new(),
                &SessionReport::HEALTHY,
                &NoAuthority,
            ),
            DeviceId::Graphics,
        )
        .trend
        .clone(),
        meters.system.cpu_history().len(),
        meters.system.memory_history().len(),
        meters.scheduler.trace(),
    );
    assert_eq!(
        after_fold.3.primary.len(),
        1,
        "the fixture graphs the scheduler"
    );
    for _ in 0..5 {
        let report = build_resource_report(
            &sample,
            &meters,
            &OwnerBundles::new(),
            &SessionReport::HEALTHY,
            &NoAuthority,
        );
        assert_eq!(
            (
                device(&report, DeviceId::Graphics).trend.clone(),
                meters.system.cpu_history().len(),
                meters.system.memory_history().len(),
                meters.scheduler.trace(),
            ),
            after_fold,
            "a rebuild advanced a trace"
        );
    }
}

#[test]
fn an_interface_address_is_spelled_the_one_way_every_surface_spells_it() {
    // The rendering is `lib/procinfo`'s, shared with the `info:`/`state:`
    // reads and the Settings DNS pane. This pane once wrote IPv6 as eight
    // uncompressed groups while those wrote RFC 5952, so one machine spelled
    // one address two ways; the test pins which spelling won.
    let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    addrs[0] = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr: {
            let mut slot = [0u8; 16];
            slot[..4].copy_from_slice(&[192, 168, 1, 10]);
            slot
        },
        temporary: false,
    };
    addrs[1] = NetIfAddr {
        family: NetAddrFamily::V6,
        prefix: 64,
        state: NetAddrState::Tentative,
        addr: {
            let mut slot = [0u8; 16];
            slot[..2].copy_from_slice(&0xfe80u16.to_be_bytes());
            slot[15] = 1;
            slot
        },
        temporary: false,
    };
    let sample = Sample {
        net_facts: Some(alloc::vec![iface("eth0")]),
        net_state: Some(alloc::vec![NetInterfaceStateRecord {
            name: if_name(b"eth0"),
            kind: tairix_abi::net_ipc::NetIfKind::Ethernet,
            link_up: true,
            addr_count: 2,
            addrs,
            discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
        }]),
        ..permitted()
    };
    let report = report_of(&sample);
    let eth0 = device(&report, DeviceId::Interface(if_name(b"eth0")));
    let stated: alloc::vec::Vec<&str> = eth0
        .blocks
        .iter()
        .filter_map(|block| match &block.body {
            BlockBody::Facts(facts) | BlockBody::Health { facts, .. } => Some(facts),
            _ => None,
        })
        .flatten()
        .filter(|fact| fact.label == "Address")
        .filter_map(|fact| fact.value.text())
        .collect();
    assert_eq!(
        stated,
        ["192.168.1.10/24", "fe80::1/64 (tentative)"],
        "RFC 5952 canonical, with a state suffix only where it is notable"
    );
}

#[test]
fn the_interface_pane_states_that_per_task_attribution_has_no_interface() {
    let sample = Sample {
        net_facts: Some(alloc::vec![iface("eth0")]),
        ..permitted()
    };
    let report = report_of(&sample);
    let iface = device(&report, DeviceId::Interface(if_name(b"eth0")));
    // An empty list would read as "none", so the absence is stated in words.
    assert!(iface.blocks.iter().any(|block| matches!(
        &block.body,
        BlockBody::Absence(text) if text.contains("per-process socket accounting")
    )));
}

/// A kernel reading whose classes charge `charged` bytes of a `total`,
/// spread across every class, and whose mapping count `user_resident_bytes`
/// is the figure the composition used to be built from.
fn kernel_memory(total: u64, charged: u64, user_resident_bytes: u64) -> KernelMemoryStats {
    let mut class_bytes = [0u64; MEMORY_CLASS_COUNT];
    let each = charged / MEMORY_CLASS_COUNT as u64;
    class_bytes.fill(each);
    // The rounding remainder joins the first class, so the figures partition
    // exactly as the kernel's own do.
    class_bytes[MemoryClass::UserAnon.index()] += charged - each * MEMORY_CLASS_COUNT as u64;
    KernelMemoryStats {
        total_bytes: total,
        free_bytes: total.saturating_sub(charged),
        kernel_heap_bytes: 900_000_000,
        user_resident_bytes,
        page_size: 4_096,
        reserved: 0,
        class_bytes,
    }
}

/// The memory pane's composition parts, or `None` where it states an absence.
fn composition_parts(sample: &Sample) -> Option<alloc::vec::Vec<CompositionPart>> {
    device(&report_of(sample), DeviceId::Memory)
        .blocks
        .iter()
        .find_map(|block| match &block.body {
            BlockBody::Composition(parts) => Some(parts.clone()),
            _ => None,
        })
}

#[test]
fn the_memory_composition_closes_on_the_whole_it_measures() {
    let sample = Sample {
        kernel_memory: Some(kernel_memory(16_000_000_000, 8_600_000_000, 4_100_000_000)),
        ..permitted()
    };
    let parts = composition_parts(&sample).expect("the memory pane must carry its composition");
    // The shares must account for the whole exactly, or the bar would
    // under-report where the memory went.
    let total: u32 = parts.iter().map(|part| u32::from(part.share)).sum();
    assert_eq!(total, 1_000);
    assert!(parts.last().expect("a remainder").remainder);
    // One part per class that holds anything, plus the free remainder.
    assert_eq!(parts.len(), MEMORY_CLASS_COUNT + 1);
    assert!(bar_of(&parts).is_ok(), "the bar must construct");
}

#[test]
fn a_mapping_count_larger_than_the_ram_in_use_still_draws_the_composition() {
    // The shape that read "unknown" under load: the per-space mapping count
    // exceeds the RAM in use, because a shared frame counts once per space and
    // a user driver's MMIO window counts although it is no RAM at all. Built
    // from that figure the named shares summed past the whole and the bar
    // refused construction; built from the class partition it cannot.
    let total = 16_000_000_000u64;
    let charged = 4_000_000_000u64;
    let sample = Sample {
        kernel_memory: Some(kernel_memory(total, charged, total * 3)),
        ..permitted()
    };
    let stats = sample.kernel_memory.expect("the fixture sets it");
    assert!(
        stats.user_resident_bytes > stats.total_bytes - stats.free_bytes,
        "the fixture must be the over-counting shape"
    );
    let parts = composition_parts(&sample).expect("the composition must still draw");
    let named: u32 = parts
        .iter()
        .filter(|part| !part.remainder)
        .map(|part| u32::from(part.share))
        .sum();
    assert!(named <= 1_000, "the named shares fitted the whole");
    // The bar the pane draws from them must construct, which is the thing
    // that failed: a refused construction is what the pane rendered as an
    // absence.
    assert!(bar_of(&parts).is_ok(), "the bar must construct");
}

/// The bar the pane builds from `parts` — the construction that refused when
/// the shares did not partition the whole.
fn bar_of(parts: &[CompositionPart]) -> Result<CompositionBar, CompositionError> {
    let segments = parts
        .iter()
        .map(|part| {
            if part.remainder {
                CompositionSegment::remainder(part.label.clone(), part.amount.clone(), part.share)
            } else {
                CompositionSegment::new(part.label.clone(), part.amount.clone(), part.share)
            }
        })
        .collect();
    CompositionBar::new(PressureKind::Memory, segments)
}

#[test]
fn a_class_holding_nothing_is_dropped_rather_than_drawn_nameless() {
    // A run of no width the key still names is a part a reader cannot find,
    // so a quiet machine shows only the classes it genuinely has.
    let mut stats = kernel_memory(16_000_000_000, 4_000_000_000, 1_000_000_000);
    let dropped = stats.class_bytes[MemoryClass::Dma.index()];
    stats.class_bytes[MemoryClass::UserAnon.index()] += dropped;
    stats.class_bytes[MemoryClass::Dma.index()] = 0;
    let sample = Sample {
        kernel_memory: Some(stats),
        ..permitted()
    };
    let parts = composition_parts(&sample).expect("the composition draws");
    assert!(!parts.iter().any(|part| part.label == "Device buffers"));
    assert_eq!(parts.len(), MEMORY_CLASS_COUNT);
    assert_eq!(
        parts.iter().map(|part| u32::from(part.share)).sum::<u32>(),
        1_000
    );
}

#[test]
fn the_memory_composition_states_its_absence_without_the_kernel_reading() {
    let refused = Sample {
        scopes: ScopeVerdicts {
            memory_pressure: false,
            ..PERMITTED
        },
        ..Sample::default()
    };
    let report = report_of(&refused);
    assert!(device(&report, DeviceId::Memory)
        .blocks
        .iter()
        .any(|block| matches!(
            &block.body,
            BlockBody::Absence(text) if text.contains("not permitted")
        )));
}

#[test]
fn the_graphics_pane_reads_absent_until_the_session_reports_a_frame() {
    let report = report_of(&permitted());
    let graphics = device(&report, DeviceId::Graphics);
    // Only the session that owns the compositor can count a frame, and it
    // has not spoken: an absent reading, never a zero that would read as an
    // idle frame.
    assert_eq!(
        graphics.hero.value,
        Reading::Absent(Unmeasured::Unavailable)
    );
}

#[test]
fn the_graphics_rail_entry_reads_the_frames_damage_not_the_hero_figure() {
    // The board's `Compositor 3.2k px` is the damage; the hero's 4.2 M is the
    // contributions blended to resolve it. Showing the hero's figure in the
    // rail would state one reading twice, two magnitudes apart.
    let mut meters = RollingMeters::new();
    let session = SessionReport {
        frame: Some(frame_report()),
        ..SessionReport::HEALTHY
    };
    let report = folded_report(&permitted(), &mut meters, &session);
    let graphics = device(&report, DeviceId::Graphics);
    assert_eq!(graphics.reading, Reading::measured("3.2k px"));
    // The hero's figure carries no unit of its own — the unit trails it, so a
    // spelled-out one would read "4.2M px M px blended".
    assert_eq!(graphics.hero.value, Reading::measured("4.2"));
    assert_eq!(graphics.hero.unit, "M px blended");
    // And the trace now has a series behind it: the frame's damage as a
    // permille of its own screen.
    assert_eq!(
        graphics.trend,
        Trace::single(SignalRole::Gpu, alloc::vec![1])
    );
}

#[test]
fn the_graphics_pane_publishes_the_devices_own_capability_and_memory() {
    let sample = Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: Some(alloc::vec![graphics_device()]),
        ..permitted()
    };
    let report = report_of(&sample);
    let graphics = device(&report, DeviceId::Graphics);
    assert_eq!(
        fact(graphics, "Max hardware layers"),
        &Reading::measured("4")
    );
    assert_eq!(
        fact(graphics, "Per-layer opacity"),
        &Reading::measured("yes")
    );
    assert_eq!(
        fact(graphics, "Band-free blending"),
        &Reading::measured("no")
    );
    assert_eq!(
        fact(graphics, "Scan-out"),
        &Reading::measured("1920×1080 · BGRA8888")
    );
    assert_eq!(
        fact(graphics, "Video memory"),
        &Reading::measured("8.0 MiB of 256.0 MiB")
    );
    // A first sample has no interval to divide the cumulative busy time by,
    // so the utilisation is absent rather than a service lifetime's average
    // dressed as this moment.
    assert_eq!(
        fact(graphics, "Device utilisation"),
        &Reading::Absent(Unmeasured::Unavailable)
    );
    // A per-engine split still has no producer, and says so.
    assert_eq!(
        fact(graphics, "Decode / encode engines"),
        &Reading::Absent(Unmeasured::NoInterface)
    );
}

#[test]
fn a_device_with_no_output_connected_says_so_in_its_scan_out() {
    let sample = Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: Some(alloc::vec![DisplayStats {
            mode: None,
            ..graphics_device()
        }]),
        ..permitted()
    };
    let report = report_of(&sample);
    assert_eq!(
        fact(device(&report, DeviceId::Graphics), "Scan-out"),
        &Reading::measured("No output connected")
    );
}

#[test]
fn a_device_with_no_memory_of_its_own_says_so_rather_than_reading_zero() {
    let sample = Sample {
        hardware: Some(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Display
        )]),
        display_stats: Some(alloc::vec![DisplayStats {
            seat_id: 0,
            busy_ns: 0,
            idle_ns: 0,
            engine_load: false,
            device: DisplayDeviceReport::SOFTWARE,
            mode: Some(DisplayMode {
                width_px: 800,
                height_px: 600,
                stride_bytes: 3_200,
                format: DisplayFormat::Bgra8888,
            }),
            clock: None,
        }]),
        ..permitted()
    };
    let report = report_of(&sample);
    let graphics = device(&report, DeviceId::Graphics);
    assert_eq!(
        fact(graphics, "Video memory"),
        &Reading::measured("none of its own · scans out of system RAM")
    );
    assert_eq!(
        fact(graphics, "Accelerated layers"),
        &Reading::measured("none · the device has no hardware compositor")
    );
}

#[test]
fn a_withheld_hardware_scope_marks_the_graphics_device_not_permitted() {
    let refused = Sample {
        hardware: None,
        scopes: ScopeVerdicts {
            global_process_scope: true,
            memory_pressure: true,
            hardware_scope: false,
        },
        ..Sample::default()
    };
    let report = report_of(&refused);
    let graphics = device(&report, DeviceId::Graphics);
    assert_eq!(
        fact(graphics, "Accelerated layers"),
        &Reading::Absent(Unmeasured::NotPermitted)
    );
}

#[test]
fn a_devices_commands_offer_only_what_the_service_can_carry_out() {
    let report = report_of(&permitted());
    let cpu = device(&report, DeviceId::Cpu);
    // "Sort tasks by CPU" is a view transition the surface performs itself;
    // every other command has no endpoint behind it and is drawn disabled
    // rather than marked for authority, since a grant would not conjure one.
    let ready = cpu
        .actions
        .iter()
        .filter(|action| action.verdict == crate::view::ActionVerdict::Ready)
        .count();
    assert_eq!(ready, 1);
    assert!(cpu
        .actions
        .iter()
        .all(|action| action.verdict != crate::view::ActionVerdict::DeniedByAuthority));
}

#[test]
fn the_authority_pane_names_a_withheld_scope_as_not_permitted() {
    let refused = Sample {
        scopes: ScopeVerdicts {
            global_process_scope: false,
            memory_pressure: false,
            hardware_scope: false,
        },
        ..Sample::default()
    };
    let report = report_of(&refused);
    let authority = device(&report, DeviceId::Authority);
    assert_eq!(
        fact(authority, "Kernel readings"),
        &Reading::Absent(Unmeasured::NotPermitted)
    );
}

/// One CPU of `index` reporting `features`, so a heterogeneous fixture can
/// give its cores different ISA sets.
fn cpu_with_features(index: u32, features: CpuFeatureSet) -> CpuInfoRecord {
    CpuInfoRecord::new(
        index,
        CpuCoreClass::Performance,
        0,
        features.bits(),
        0,
        0,
        1_000_000,
        b"Test Core",
    )
    .expect("a valid CPU record")
}

/// What a program may actually rely on is the intersection: a heterogeneous
/// machine schedules a task on whichever core is free, so an extension only
/// some cores implement is one no unpinned program may use.
#[test]
fn the_isa_fact_lists_the_features_every_core_implements() {
    let common = CpuFeatureSet::new()
        .with(CpuFeature::Asimd)
        .with(CpuFeature::Crc32);
    let sample = Sample {
        cpu_info: Some(alloc::vec![
            cpu_with_features(0, common.with(CpuFeature::Sha2)),
            cpu_with_features(1, common),
        ]),
        ..permitted()
    };
    let report = report_of(&sample);
    let cpu = device(&report, DeviceId::Cpu);

    assert_eq!(
        *fact(cpu, "ISA features"),
        Reading::measured(tairix_procinfo::cpu_feature_flags(common.bits())),
        "an extension only one core implements was reported as available"
    );
}

/// A port that reads no ISA features answers zero bits. That reads as
/// unmeasured, never as "this CPU implements none": the second would be a
/// claim about the silicon that nothing measured.
#[test]
fn a_processor_reporting_no_features_states_the_reading_is_unmeasured() {
    let sample = Sample {
        cpu_info: Some(alloc::vec![cpu(0)]),
        ..permitted()
    };
    let report = report_of(&sample);
    let cpu = device(&report, DeviceId::Cpu);

    assert_eq!(
        *fact(cpu, "ISA features"),
        Reading::Absent(Unmeasured::Unavailable)
    );
}

/// With no per-CPU inventory at all the fact states *why* it is absent, from
/// the verdict the sample already reached, rather than restating it.
#[test]
fn the_isa_fact_states_a_refused_inventory_as_refused() {
    let sample = Sample {
        cpu_info: None,
        ..permitted()
    };
    let report = report_of(&sample);
    let cpu = device(&report, DeviceId::Cpu);

    assert!(matches!(*fact(cpu, "ISA features"), Reading::Absent(_)));
}

fn sound_device(
    device_id: u32,
    direction: tairix_abi::driver::audio::StreamDirection,
    name: &str,
) -> tairix_abi::audio::AudioDeviceDescriptor {
    use tairix_abi::audio::{AudioGain, AudioLocation, ControlAccess, DefaultChoice};
    use tairix_abi::driver::audio::{
        AudioName, ChannelMap, JackState, Rate, RateSupport, SampleFormats,
    };
    tairix_abi::audio::AudioDeviceDescriptor {
        device_id,
        direction,
        jack: JackState::Present,
        default: DefaultChoice::Inherited,
        formats: SampleFormats::EMPTY,
        channel_map: ChannelMap::STEREO,
        rates: RateSupport::Continuous {
            min: Rate::HZ_48000,
            max: Rate::HZ_48000,
        },
        gain: None,
        name: AudioName::new(name).expect("a short name"),
        location: AudioLocation::new(0x51, 0).expect("a place"),
        level: AudioGain::new(-650).expect("attenuation"),
        own_level: false,
        muted: true,
        access: ControlAccess::Shown,
        clock_millihertz: 47_999_500,
        lost_frames: 12,
    }
}

/// The Audio pane states each device's controls and measured rate and each
/// stream's owner, and says what it could not read rather than showing
/// nothing.
#[test]
fn the_audio_pane_states_its_devices_and_streams() {
    use tairix_abi::audio::{StreamDescriptor, StreamRole, StreamState};
    use tairix_abi::driver::audio::{Frames, StreamDirection};
    let mut sample = permitted();
    sample.audio_devices = Some(alloc::vec![
        sound_device(1, StreamDirection::Playback, "Speakers"),
        sound_device(2, StreamDirection::Capture, "Microphone"),
    ]);
    sample.audio_streams = Some(alloc::vec![StreamDescriptor {
        stream_id: 7,
        device_id: 1,
        direction: StreamDirection::Playback,
        role: StreamRole::Media,
        state: StreamState::Running,
        position: Frames::new(4_800),
        xruns: 2,
        xrun_frames: 64,
        owner_uid: 1_000,
        owner_pid: 40,
        owner_app: None,
    }]);
    let report = report_of(&sample);
    let audio = device(&report, DeviceId::Audio);
    assert_eq!(audio.group, RailGroup::Sound);
    assert_eq!(audio.reading.text(), Some("1 stream"));
    let shown = format!("{:?}", audio.blocks);
    for fact in [
        "Speakers",
        "-6.5dB · muted · default · 47999.500 Hz · 12 frames lost",
        "Microphone",
        "pid 40",
        "plays on Speakers · running · frame 4800 · 2 underruns",
    ] {
        assert!(shown.contains(fact), "{fact} in {shown}");
    }

    let unread = report_of(&permitted());
    let audio = device(&unread, DeviceId::Audio);
    assert!(
        audio.reading.text().is_none(),
        "an unread count is no count"
    );
    let shown = format!("{:?}", audio.blocks);
    assert!(shown.contains("the sound devices"), "{shown}");
    assert!(shown.contains("the sound streams"), "{shown}");
}

/// A CPU's scheduler counters as a sample carries them.
fn load(cpu: u32, switches: u64, preemptions: u64) -> tairix_abi::sysinfo::CpuLoadRecord {
    tairix_abi::sysinfo::CpuLoadRecord {
        cpu,
        switches,
        preemptions,
        ..tairix_abi::sysinfo::CpuLoadRecord::default()
    }
}

/// A sample one second after the last carrying `loads`.
fn loads_sample(loads: Vec<tairix_abi::sysinfo::CpuLoadRecord>) -> Sample {
    Sample {
        cpu_load: Some(loads),
        elapsed_ns: Some(NANOS_PER_SEC_U64),
        ..permitted()
    }
}

/// The scheduler's figures are rates — the counters' growth over the
/// sample's own interval, summed over the CPUs — never totals since boot,
/// and the pane graphs them as one duplex trace.
#[test]
fn context_switches_and_preemptions_are_rates_graphed_in_the_cpu_pane() {
    let mut meters = RollingMeters::new();
    let first = folded_report(
        &loads_sample(alloc::vec![load(0, 10_000, 400), load(1, 20_000, 600)]),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let cpu = device(&first, DeviceId::Cpu);
    assert_eq!(
        fact(cpu, "Context switches"),
        &Reading::Absent(Unmeasured::Unavailable),
        "one sample measures no interval"
    );
    let second = folded_report(
        &loads_sample(alloc::vec![load(0, 10_900, 430), load(1, 21_500, 650)]),
        &mut meters,
        &SessionReport::HEALTHY,
    );
    let cpu = device(&second, DeviceId::Cpu);
    assert_eq!(fact(cpu, "Context switches"), &Reading::measured("2400 /s"));
    assert_eq!(
        fact(cpu, "Involuntary preemptions"),
        &Reading::measured("80 /s")
    );
    let trend = cpu
        .blocks
        .iter()
        .find_map(|block| match &block.body {
            BlockBody::Trend { trace, .. } => Some(trace),
            _ => None,
        })
        .expect("the pane graphs the scheduler's rates");
    assert_eq!(
        series_lengths(trend),
        (1, Some(1)),
        "one interval, one point each"
    );
    assert_eq!(
        series_roles(trend),
        (Some(SignalRole::Cpu), Some(SignalRole::Workload))
    );
    assert!(
        matches!(trend, Trace::Within { .. }),
        "a preemption is a switch, so it is drawn within the switches rather than mirrored"
    );
    let caption = cpu
        .blocks
        .iter()
        .find_map(|block| match &block.body {
            BlockBody::Trend { caption, .. } => Some(caption.as_str()),
            _ => None,
        })
        .expect("a caption");
    assert!(
        caption.starts_with("4096 /s full scale"),
        "the scale leads, since the axis row cuts the caption short: {caption}"
    );
}

/// Each CPU deltas against its own last reading: one that left or joined
/// between samples contributes nothing, and one whose counter went backwards
/// contributes nought rather than cancelling another's progress.
#[test]
fn scheduler_rates_follow_each_cpu_by_its_index() {
    let mut meters = RollingMeters::new();
    for loads in [
        alloc::vec![load(0, 1_000, 100), load(1, 5_000, 500)],
        alloc::vec![load(1, 5_300, 520), load(2, 9_999, 999), load(0, 900, 150)],
    ] {
        meters.record(
            &loads_sample(loads),
            Hysteresis::new(),
            &SessionReport::HEALTHY,
        );
    }
    assert_eq!(meters.scheduler.switches_per_sec(), Some(300));
    assert_eq!(meters.scheduler.preemptions_per_sec(), Some(70));

    // A sample without the counters breaks the series: the next one to carry
    // them is a first sample again.
    meters.record(&permitted(), Hysteresis::new(), &SessionReport::HEALTHY);
    assert_eq!(meters.scheduler.switches_per_sec(), None);
    meters.record(
        &loads_sample(alloc::vec![load(0, 2_000, 200)]),
        Hysteresis::new(),
        &SessionReport::HEALTHY,
    );
    assert_eq!(meters.scheduler.switches_per_sec(), None);
}

/// Without the scheduler's scope the rates wear the refusal and the trend
/// states its absence, never a nought.
#[test]
fn unpermitted_scheduler_rates_are_stated_rather_than_zeroed() {
    let report = report_of(&Sample::default());
    let cpu = device(&report, DeviceId::Cpu);
    assert_eq!(
        fact(cpu, "Context switches"),
        &Reading::Absent(Unmeasured::NotPermitted)
    );
    assert!(cpu.blocks.iter().any(|block| matches!(
        &block.body,
        BlockBody::Absence(statement) if statement.contains("scheduler")
    )));
}
