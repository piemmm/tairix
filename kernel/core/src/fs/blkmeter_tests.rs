//! Unit tests for the per-device I/O fold and the metered in-kernel device.

use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::driver::block::BlockClass;

use tairix_abi::blkio::BlkReissue;
use tairix_abi::driver::block::{Block, BlockGeometry};
use tairix_abi::driver::DriverError;
use tairix_log::Event;

use super::*;

/// The medium the fixture declares: a disk not known not to rotate, so it is
/// served as rotational.
const FIXTURE_MEDIUM: BlkMedium = BlkMedium::of_transport(tairix_abi::blkio::BlkTransport::Ata);

/// A sink that discards every event: these tests assert the counters and the
/// overlay, not the audit trail (`blkclient`'s own tests pin that).
struct NullSink;
impl Sink for NullSink {
    fn write_event(&self, _event: &Event<'_>) {}
}

/// The sink the tests audit health edges through.
static SINK: NullSink = NullSink;

/// Block size the fixture device is formatted with.
const BLOCK_SIZE: u32 = 512;

/// The same, as the width an index into the fixture's own bytes needs.
const BLOCK: usize = BLOCK_SIZE as usize;

/// A device identity in the reserved kernel-driven space.
const DEV: u64 = tairix_abi::blkio::kernel_block_device(0);

/// A tiny in-memory device whose operations can be made to fail with a chosen
/// error, for good or a set number of times, and whose promise to a consumer
/// can be set independently of its transfers succeeding.
struct FixtureBlock {
    data: Vec<u8>,
    fail: Option<DriverError>,
    /// How many more operations `fail` fails; `None` for every one.
    fails_left: Option<u32>,
    /// Its word, after a failure, on when it may be issued again.
    vouch: BlkReissue,
    /// How often it was asked for that word.
    asked: u32,
    /// How many operations reached it.
    attempts: u32,
    promise: MountAvailability,
    name: BlkDeviceName,
    medium: Option<BlkMedium>,
    flushes: usize,
    discards: usize,
    /// How long each operation takes on the test's wait clock.
    takes_ns: u64,
}

impl FixtureBlock {
    fn new(blocks: usize) -> Self {
        Self {
            data: vec![0u8; blocks * BLOCK],
            fail: None,
            fails_left: None,
            vouch: BlkReissue::Paced,
            asked: 0,
            attempts: 0,
            promise: MountAvailability::Available,
            name: BlkDeviceName::new("fixture-blk"),
            medium: Some(FIXTURE_MEDIUM),
            flushes: 0,
            discards: 0,
            takes_ns: 0,
        }
    }

    fn check(&mut self) -> Result<(), DriverError> {
        crate::test_boot::advance_clock(self.takes_ns);
        self.attempts += 1;
        let Some(err) = self.fail else {
            return Ok(());
        };
        match &mut self.fails_left {
            Some(0) => Ok(()),
            Some(left) => {
                *left -= 1;
                Err(err)
            }
            None => Err(err),
        }
    }
}

impl FixtureBlock {
    /// Byte offset of `lba`, refused if it is not inside the fixture.
    fn offset(&self, lba: u64, len: usize) -> Result<usize, DriverError> {
        let block = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)?;
        let start = block
            .checked_mul(BLOCK)
            .ok_or(DriverError::LengthOutOfRange)?;
        if start.saturating_add(len) > self.data.len() {
            return Err(DriverError::LengthOutOfRange);
        }
        Ok(start)
    }
}

impl Block for FixtureBlock {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(BlockGeometry {
            block_size: BLOCK_SIZE,
            block_count: (self.data.len() / BLOCK) as u64,
        })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        self.check()?;
        let start = self.offset(lba, buf.len())?;
        buf.copy_from_slice(&self.data[start..start + buf.len()]);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        self.check()?;
        let start = self.offset(lba, buf.len())?;
        self.data[start..start + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        self.check()?;
        self.flushes += 1;
        Ok(())
    }

    fn discard(&mut self, _lba: u64, _blocks: u64) -> Result<(), DriverError> {
        self.check()?;
        self.discards += 1;
        Ok(())
    }

    fn medium(&self) -> Option<BlkMedium> {
        self.medium
    }

    fn device_name(&self) -> BlkDeviceName {
        self.name
    }

    fn backing_availability(&self) -> MountAvailability {
        self.promise
    }

    fn reissue(&mut self) -> BlkReissue {
        self.asked += 1;
        self.vouch
    }
}

/// A meter over one attempt, for the counter assertions.
fn meter() -> DeviceIoMeter {
    DeviceIoMeter::new(DEV, &SINK)
}

#[test]
fn a_new_meter_reports_its_identity_and_no_readings() {
    let source = meter().io_source();
    assert_eq!(source.dev, DEV);
    assert!(!source.device.is_named());
    let counters = source.counters.snapshot();
    assert_eq!(counters.completions, 0);
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 0);
    assert_eq!(io.write_bytes, 0);
    // An unclassified device is served the bounded envelope, never a slow
    // medium's patience on nothing but hope.
    assert_eq!(
        source.budget,
        BlkDeviceClass::of(None).budget(),
        "an unanswered device buys no patience"
    );
}

#[test]
fn adopting_the_device_takes_its_name_and_its_mediums_budget() {
    let mut meter = meter();
    meter.adopt_device(Some(FIXTURE_MEDIUM), BlkDeviceName::new("fixture-blk"));
    let source = meter.io_source();
    assert_eq!(source.device.as_str(), "fixture-blk");
    assert_eq!(source.budget, BlkDeviceClass::Rotational.budget());
}

#[test]
fn an_answered_attempt_folds_its_bytes_latency_and_bucket() {
    let meter = meter();
    meter.issued(1_000);
    meter.completed(
        BlkOp::Read,
        1_000,
        3_000,
        Attempt::Answered {
            status: BlkStatus::Ok,
            bytes: 4_096,
        },
    );

    let source = meter.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 4_096);
    assert_eq!(io.read_ops, 1);
    assert_eq!(io.read_wait_ns, 2_000);
    assert_eq!(io.busy_ns, 2_000, "the device held the request throughout");

    let counters = source.counters.snapshot();
    assert_eq!(counters.completions, 1);
    assert_eq!(counters.ok, 1);

    let queue = source.stats.queue_snapshot();
    assert_eq!(queue.in_flight, 0, "the attempt has left the device");
    assert_eq!(queue.queue_samples, 1);
    assert_eq!(queue.queue_depth_sum, 1);
}

#[test]
fn a_write_folds_into_the_write_direction_only() {
    let meter = meter();
    meter.issued(0);
    meter.completed(
        BlkOp::Write,
        0,
        500,
        Attempt::Answered {
            status: BlkStatus::Ok,
            bytes: 1_024,
        },
    );

    let io = meter.io_source().stats.io_snapshot();
    assert_eq!(io.write_bytes, 1_024);
    assert_eq!(io.write_ops, 1);
    assert_eq!(io.read_bytes, 0);
    assert_eq!(io.read_ops, 0);
}

#[test]
fn an_unanswered_attempt_folds_no_latency_but_still_costs_device_time() {
    let meter = meter();
    meter.issued(100);
    meter.completed(
        BlkOp::Read,
        100,
        900,
        Attempt::Unanswered {
            status: BlkStatus::Timeout,
        },
    );

    let source = meter.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 0, "no payload survived");
    assert_eq!(io.read_ops, 0, "await averages answered attempts only");
    assert_eq!(io.read_wait_ns, 0);
    assert_eq!(
        io.busy_ns, 800,
        "the device consumed the whole deadline and utilisation must show it"
    );
    assert_eq!(
        source.counters.snapshot().timeouts,
        1,
        "a deadline the device consumed whole is a timeout, not an absence"
    );
}

#[test]
fn a_reissue_is_tallied_separately_from_the_completion_it_retries() {
    let meter = meter();
    meter.issued(0);
    meter.completed(
        BlkOp::Read,
        0,
        1,
        Attempt::Answered {
            status: BlkStatus::TransientError,
            bytes: 0,
        },
    );
    meter.reissued();

    let counters = meter.io_source().counters.snapshot();
    assert_eq!(counters.transient, 1);
    assert_eq!(counters.reissues, 1);
    assert_eq!(counters.completions, 1);
}

#[test]
fn the_overlay_follows_the_completion_health_and_recovers() {
    let meter = meter();
    assert_eq!(
        meter.live_availability(),
        Some(MountAvailability::Available),
        "a device with nothing said about it reads healthy"
    );

    meter.issued(0);
    meter.completed(
        BlkOp::Read,
        0,
        1,
        Attempt::Answered {
            status: BlkStatus::Degraded,
            bytes: 0,
        },
    );
    assert_eq!(meter.live_availability(), Some(MountAvailability::Degraded));

    meter.issued(1);
    meter.completed(
        BlkOp::Read,
        1,
        2,
        Attempt::Answered {
            status: BlkStatus::Ok,
            bytes: 4_096,
        },
    );
    assert_eq!(
        meter.live_availability(),
        Some(MountAvailability::Available),
        "a disk that comes back reads healthy again"
    );
}

#[test]
fn a_status_with_no_availability_signal_leaves_the_overlay_alone() {
    let meter = meter();
    meter.issued(0);
    meter.completed(
        BlkOp::Read,
        0,
        1,
        Attempt::Answered {
            status: BlkStatus::MediumError,
            bytes: 0,
        },
    );

    assert_eq!(
        meter.live_availability(),
        Some(MountAvailability::Available),
        "a bad sector is about the request, not the volume's availability"
    );
    assert_eq!(meter.io_source().counters.snapshot().medium_errors, 1);
}

#[test]
fn a_disk_is_quiet_once_it_has_been_left_alone_a_while() {
    let stats = BlkIoStatsAtomic::default();
    let at = |now_ns: u64| now_ns.saturating_add(QUIET_NS);
    assert_eq!(stats.quiet_at(0), at(0), "nothing is known of one just met");
    assert!(stats.quiet_at(QUIET_NS) <= QUIET_NS);

    stats.note_issue(9_000_000);
    assert_eq!(stats.quiet_at(20_000_000), at(20_000_000), "in use");
    stats.note_issue(21_000_000);
    stats.note_done(22_000_000);
    assert_eq!(stats.quiet_at(23_000_000), at(23_000_000), "by another");
    stats.note_done(24_000_000);
    assert_eq!(stats.quiet_at(25_000_000), at(24_000_000), "from the last");
    // A completion recorded late, by a slower CPU, takes nothing back.
    stats.note_issue(26_000_000);
    stats.note_done(23_500_000);
    assert_eq!(stats.quiet_at(27_000_000), at(24_000_000));
}

/// A disk in use is looked at ever less often, and one left alone no longer
/// than it need be.
#[test]
fn a_wait_for_a_quiet_disk_looks_ever_less_often_and_ends_with_the_quiet() {
    let _ = crate::test_boot::claim_scheduler();
    let stats = BlkIoStatsAtomic::default();
    let slept = core::cell::RefCell::new(alloc::vec::Vec::new());
    let sleep = |until: u64| {
        let ns = until - now_ns();
        crate::test_boot::advance_clock(ns);
        slept.borrow_mut().push(ns / 1_000_000);
    };
    stats.note_issue(now_ns());
    stats.await_quiet(&|until| {
        sleep(until);
        slept.borrow().len() < 8
    });
    assert_eq!(slept.take(), [2, 2, 4, 8, 16, 32, 64, 64]);

    stats.note_done(now_ns());
    crate::test_boot::advance_clock(500_000);
    stats.await_quiet(&|until| {
        assert_eq!(until - now_ns(), 1_500_000);
        sleep(until);
        true
    });
    assert_eq!(slept.take().len(), 1);
    stats.await_quiet(&|_| panic!("it has been quiet"));
}

#[test]
fn concurrent_attempts_read_a_deeper_queue() {
    let meter = meter();
    meter.issued(0);
    meter.issued(0);
    let queue = meter.io_source().stats.queue_snapshot();
    assert_eq!(queue.in_flight, 2);
    assert_eq!(queue.queue_depth_sum, 3, "one arriving, then two");

    meter.completed(
        BlkOp::Read,
        0,
        1,
        Attempt::Answered {
            status: BlkStatus::Ok,
            bytes: 0,
        },
    );
    assert_eq!(meter.io_source().stats.queue_snapshot().in_flight, 1);
}

#[test]
fn a_metered_device_names_itself_and_reads_as_what_it_wraps() {
    let device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    assert_eq!(device.device_name().as_str(), "fixture-blk");
    assert_eq!(device.medium(), Some(FIXTURE_MEDIUM));
    assert_eq!(device.device_class(), BlkDeviceClass::Rotational);

    let source = device.io_source();
    assert_eq!(source.dev, DEV);
    assert_eq!(source.device.as_str(), "fixture-blk");
    assert_eq!(
        source.budget,
        BlkDeviceClass::Rotational.budget(),
        "the wrapped device's medium earns the envelope"
    );
}

#[test]
fn a_metered_read_folds_the_bytes_it_moved() {
    let mut device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    let mut buf = [0u8; BLOCK];
    device.read_blocks(1, &mut buf).expect("the read succeeds");

    let source = device.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, u64::from(BLOCK_SIZE));
    assert_eq!(io.read_ops, 1);
    assert_eq!(source.counters.snapshot().ok, 1);
}

#[test]
fn a_metered_write_folds_the_bytes_it_moved() {
    let mut device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    let buf = [0xABu8; BLOCK];
    device.write_blocks(0, &buf).expect("the write succeeds");

    let io = device.io_source().stats.io_snapshot();
    assert_eq!(io.write_bytes, u64::from(BLOCK_SIZE));
    assert_eq!(io.write_ops, 1);
}

#[test]
fn a_metered_flush_occupies_the_device_but_moves_nothing() {
    let mut device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    device.flush().expect("the flush succeeds");

    let source = device.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 0);
    assert_eq!(io.write_bytes, 0);
    assert_eq!(io.read_ops, 0);
    assert_eq!(io.write_ops, 0);
    assert_eq!(
        source.counters.snapshot().completions,
        1,
        "a data-less operation is still a completion the device answered"
    );
}

#[test]
fn a_metered_discard_is_folded_as_an_occupancy_not_a_transfer() {
    let mut device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    device.discard(0, 1).expect("the discard succeeds");

    let source = device.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 0);
    assert_eq!(io.write_bytes, 0);
    assert_eq!(source.counters.snapshot().completions, 1);
}

/// The record is the device's own time, timed from the two readings the fold
/// takes, so a read a hair short of the bar passes unremarked.
#[test]
fn a_device_operation_taking_a_quarter_second_is_recorded_and_a_quicker_one_is_not() {
    use crate::test_sink::{with_log_level, TestSink};

    let _ = crate::test_boot::claim_scheduler();
    let sink: &'static TestSink = crate::forever(alloc::boxed::Box::new(TestSink::new()));
    let mut inner = FixtureBlock::new(4);
    inner.takes_ns = SLOW_DEVICE_NS - 1;
    let mut device = MeteredBlock::new(inner, DEV, sink);
    let mut buf = [0u8; BLOCK];
    with_log_level(Level::Trace, || {
        device.read_blocks(1, &mut buf).expect("reads");
        assert!(sink.snapshot().is_empty(), "a read short of the bar");
        device.device.takes_ns = SLOW_DEVICE_NS;
        device.read_blocks(2, &mut buf).expect("reads");
        device.device.fail = Some(DriverError::DeviceFault);
        assert_eq!(device.flush(), Err(DriverError::DeviceFault));
    });
    let events = sink.snapshot();
    assert_eq!(events.len(), 3, "{events:?}");
    let fields = |at: usize| -> Vec<(&str, &str)> {
        events[at]
            .fields
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect()
    };
    let dev = alloc::format!("{DEV}");
    assert_eq!(events[0].id, AuditEvent::DeviceOperationSlow.id());
    assert_eq!(events[0].level, Level::Warn);
    assert_eq!(
        fields(0),
        [
            ("dev", dev.as_str()),
            ("device", "fixture-blk"),
            ("op", "read"),
            ("lba", "2"),
            ("bytes", "512"),
            ("elapsed_ms", "250"),
            ("ok", "true"),
        ]
    );
    assert_eq!(
        fields(1),
        [
            ("dev", dev.as_str()),
            ("device", "fixture-blk"),
            ("op", "flush"),
            ("lba", "null"),
            ("bytes", "0"),
            ("elapsed_ms", "250"),
            ("ok", "false"),
        ],
        "a slow failure is named as one"
    );
    assert_eq!(events[2].id, AuditEvent::DeviceOperationFailed.id());
    assert_eq!(
        fields(2),
        [
            ("dev", dev.as_str()),
            ("device", "fixture-blk"),
            ("op", "flush"),
            ("lba", "null"),
            ("bytes", "0"),
            ("error", "device fault"),
            ("reissues", "0"),
            ("failed", "1"),
        ],
        "and, failing back to its caller, recorded as a failure"
    );
}

#[test]
fn a_failed_metered_operation_moves_no_bytes_and_lands_in_its_bucket() {
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::MediumError);
    let mut device = MeteredBlock::new(inner, DEV, &SINK);

    let mut buf = [0u8; BLOCK];
    assert_eq!(
        device.read_blocks(0, &mut buf),
        Err(DriverError::MediumError),
        "the error is the device's, unchanged"
    );

    let source = device.io_source();
    let io = source.stats.io_snapshot();
    assert_eq!(io.read_bytes, 0, "a failed read moved nothing");
    assert_eq!(
        io.read_ops, 1,
        "the device answered — a bad sector is a completion, not silence"
    );
    let counters = source.counters.snapshot();
    assert_eq!(counters.medium_errors, 1);
    assert_eq!(counters.completions, 1);
}

#[test]
fn a_metered_device_offline_error_drives_the_health_bucket() {
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::DeviceOffline);
    let mut device = MeteredBlock::new(inner, DEV, &SINK);

    let mut buf = [0u8; BLOCK];
    assert_eq!(
        device.read_blocks(0, &mut buf),
        Err(DriverError::DeviceOffline)
    );
    assert_eq!(device.io_source().counters.snapshot().offline, 1);
}

#[test]
fn a_successful_transfer_on_an_unwell_device_folds_degraded() {
    let mut inner = FixtureBlock::new(4);
    inner.promise = MountAvailability::Degraded;
    let mut device = MeteredBlock::new(inner, DEV, &SINK);

    let mut buf = [0u8; BLOCK];
    device.read_blocks(0, &mut buf).expect("the read succeeds");

    let source = device.io_source();
    assert_eq!(
        source.counters.snapshot().degraded,
        1,
        "a device serving perfectly well while short of redundancy is not `Ok`"
    );
    assert_eq!(
        source.live_availability(),
        Some(MountAvailability::Degraded)
    );
}

#[test]
fn a_metered_device_reports_the_worse_of_its_promise_and_its_fold() {
    let device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    assert_eq!(device.backing_availability(), MountAvailability::Available);

    // A transient error is a device riding out a blip; the metered device
    // must not go on promising a healthy backing to a layer deciding whether
    // to spend discretionary I/O on it.
    device.meter.issued(0);
    device.meter.completed(
        BlkOp::Read,
        0,
        1,
        Attempt::Answered {
            status: BlkStatus::TransientError,
            bytes: 0,
        },
    );
    assert_eq!(device.backing_availability(), MountAvailability::Recovering);
}

#[test]
fn a_metered_device_forwards_geometry_and_the_error_of_a_refused_request() {
    let device = MeteredBlock::new(FixtureBlock::new(4), DEV, &SINK);
    let geometry = device.geometry().expect("the geometry is the device's");
    assert_eq!(geometry.block_size, BLOCK_SIZE);
    assert_eq!(geometry.block_count, 4);

    // A geometry read is an observation, not an attempt: it must not appear
    // as device occupancy.
    assert_eq!(device.io_source().counters.snapshot().completions, 0);
}

#[test]
fn the_kernel_device_identity_space_is_disjoint_from_endpoint_ids() {
    assert!(tairix_abi::blkio::is_kernel_block_device(DEV));
    // The identities a served volume reports are endpoint ids, and the ones
    // the boot floor reports come from this block; nothing may be both.
    assert!(!tairix_abi::blkio::is_kernel_block_device(0));
    assert!(!tairix_abi::blkio::is_kernel_block_device(
        tairix_abi::sysinfo::SYSINFO_ENDPOINT
    ));
}

/// A metered device over `inner`, recording its audit trail.
fn audited(
    inner: FixtureBlock,
) -> (
    MeteredBlock<FixtureBlock>,
    &'static crate::test_sink::TestSink,
) {
    let sink: &'static crate::test_sink::TestSink =
        crate::forever(alloc::boxed::Box::new(crate::test_sink::TestSink::new()));
    (MeteredBlock::new(inner, DEV, sink), sink)
}

/// The failure records `sink` holds, as their `reissues` and `failed` fields.
fn failure_records(
    sink: &crate::test_sink::TestSink,
) -> Vec<(alloc::string::String, alloc::string::String)> {
    sink.snapshot()
        .into_iter()
        .filter(|event| event.id == AuditEvent::DeviceOperationFailed.id())
        .map(|event| {
            let field = |key: &str| {
                event
                    .fields
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default()
            };
            (field("reissues"), field("failed"))
        })
        .collect()
}

#[test]
fn a_failure_the_device_vouches_for_is_issued_again_at_once_and_succeeds() {
    let mut inner = FixtureBlock::new(4);
    inner.data[BLOCK..2 * BLOCK].fill(0x5A);
    inner.fail = Some(DriverError::TransferCorrupted);
    inner.fails_left = Some(2);
    inner.vouch = BlkReissue::Now;
    let (mut device, sink) = audited(inner);
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        device.read_blocks(1, &mut buf).expect("ridden out");
    });
    assert!(buf.iter().all(|&byte| byte == 0x5A));
    assert_eq!((device.device.attempts, device.device.asked), (3, 2));
    let counters = device.io_source().counters.snapshot();
    assert_eq!(
        (
            counters.completions,
            counters.transient,
            counters.ok,
            counters.reissues
        ),
        (3, 2, 1, 2),
        "each attempt folds as the device answered it"
    );
    assert_eq!(
        device.io_source().live_availability(),
        Some(MountAvailability::Available),
        "and the blip is over"
    );
    assert!(failure_records(sink).is_empty(), "no caller saw a failure");
}

#[test]
fn a_failure_that_keeps_coming_back_reaches_its_caller_once_the_budget_is_spent() {
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::TimedOut);
    inner.vouch = BlkReissue::Now;
    let (mut device, sink) = audited(inner);
    let retries = device.meter.budget().max_retries;
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        assert_eq!(device.read_blocks(0, &mut buf), Err(DriverError::TimedOut));
    });
    assert_eq!(device.device.attempts, retries + 1);
    assert_eq!(
        device.io_source().counters.snapshot().reissues,
        u64::from(retries)
    );
    assert_eq!(
        failure_records(sink),
        [(alloc::format!("{retries}"), "1".into())]
    );
}

#[test]
fn a_fault_is_never_issued_again() {
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::DeviceFault);
    inner.vouch = BlkReissue::Now;
    let (mut device, sink) = audited(inner);
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        assert_eq!(
            device.read_blocks(0, &mut buf),
            Err(DriverError::DeviceFault)
        );
    });
    assert_eq!((device.device.attempts, device.device.asked), (1, 1));
    assert_eq!(failure_records(sink), [("0".into(), "1".into())]);
}

#[test]
fn a_reissue_the_device_cannot_vouch_for_waits_and_is_never_spun() {
    // The pacing is a park, and a caller no scheduler can park is answered
    // with the failure instead.
    let _ = crate::test_boot::claim_scheduler();
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::TransferCorrupted);
    inner.fails_left = Some(1);
    let (mut device, sink) = audited(inner);
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        assert_eq!(
            device.read_blocks(0, &mut buf),
            Err(DriverError::TransferCorrupted)
        );
    });
    assert_eq!(
        device.device.attempts, 1,
        "no second attempt without the wait"
    );
    assert_eq!(failure_records(sink), [("0".into(), "1".into())]);
}

#[test]
fn a_request_the_device_refused_is_neither_issued_again_nor_recorded() {
    let mut inner = FixtureBlock::new(4);
    inner.vouch = BlkReissue::Now;
    let (mut device, sink) = audited(inner);
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        assert_eq!(
            device.read_blocks(9, &mut buf),
            Err(DriverError::LengthOutOfRange)
        );
    });
    assert_eq!((device.device.attempts, device.device.asked), (1, 0));
    assert!(failure_records(sink).is_empty());
}

#[test]
fn a_transient_failure_past_the_grace_window_is_not_issued_again() {
    let _ = crate::test_boot::claim_scheduler();
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::TimedOut);
    inner.vouch = BlkReissue::Now;
    let mut device = MeteredBlock::new(inner, DEV, &SINK);
    // Every attempt outlasts the whole window, so the first reissue already
    // finds it elapsed.
    device.device.takes_ns = device.health.budget().grace_ns;
    let mut buf = [0u8; BLOCK];
    assert_eq!(device.read_blocks(0, &mut buf), Err(DriverError::TimedOut));
    assert_eq!(
        device.device.attempts, 2,
        "the window let one reissue through"
    );
}

#[test]
fn failures_reaching_their_callers_are_recorded_each_time_their_count_doubles() {
    let mut inner = FixtureBlock::new(4);
    inner.fail = Some(DriverError::DeviceFault);
    let (mut device, sink) = audited(inner);
    let mut buf = [0u8; BLOCK];
    crate::test_sink::with_log_level(Level::Trace, || {
        for _ in 0..9 {
            assert!(device.read_blocks(0, &mut buf).is_err());
        }
    });
    let failed: Vec<alloc::string::String> = failure_records(sink)
        .into_iter()
        .map(|(_, failed)| failed)
        .collect();
    assert_eq!(failed, ["1", "2", "4", "8"]);
}
