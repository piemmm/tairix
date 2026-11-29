//! `plans/IOMMU.md` MI0, MI2 and IOM6: a live DMA translation fault behind a
//! real emulated unit, delivered through the unit's fault interrupt — the path
//! the register models cannot exercise.
//!
//! A PID 1 seam of the vertical's own admits a misbehaving in-kernel
//! virtio-blk-PCI driver, brought up through the floor's own bring-up with its
//! DMA required to be translated. It reads the sector the runner planted
//! through its node's domain, declares the canary page it is about to aim at,
//! then points a device write at that page's physical address, an IOVA its
//! domain does not map. The unit refuses the write and raises its fault
//! interrupt; the per-unit fault service drains the record into
//! `DmaTranslationFault`. The driver ends its owner, and its function stops
//! mastering (IOM7).
//!
//! The run passes once every witness has arrived in its order: the unit
//! translating with no function found mastering; mastering granted the node;
//! the driver's declaration; an `unmapped` write fault on the declared unit
//! and stream at the canary's page; the canary, judged only after that, clean;
//! and the function stopped mastering.
//!
//! A fault storm is proven against the register models: one needs more
//! refusals inside the budget's window than a device can be made to raise on a
//! loaded host.

use core::convert::Infallible;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use alloc::boxed::Box;

use tairix_abi::blkio::BlkDeviceClass;
use tairix_abi::hwtree::snapshot_nodes;
use tairix_abi::{CapabilityId, DriverError, HwMatchKey, HwNode, IommuStreams};
use tairix_caps::CapabilitySet;
use tairix_drv_bus_virtio::PciTransport;
use tairix_drv_storage_virtio_blk::{wire, VIRTIO_BLK_DEVICE_ID};
use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_port_kernel::{fail, fail_with};
use tairix_itest_witness::{field_str, field_u64, sector0_byte};
use tairix_kernel::floor_dma::Confinement;
use tairix_kernel::hwtree_store::HW_TREE_SOURCE;
use tairix_kernel::x86_64::floor::{bring_up_virtio_pci, FloorDevice, FloorHost};
use tairix_kernel::x86_64::init_spawn::X86_64InitSpawn;
use tairix_kernel::x86_64::spawn_producer::SPAWN_TABLE_PHYSMAP;
use tairix_kernel_core::iommu::KERNEL_OWNER;
use tairix_kernel_core::waitq::{wait_arch, Parker, WaitQueue};
use tairix_kernel_core::{forever, AuditEvent, HwTreeSource, InitSpawnCtx, YieldHandle};
use tairix_kernel_mem::{FrameAllocator, MemoryClass, PhysMap, PAGE_SIZE};
use tairix_kernel_sec::captable::{ProcessId, TaskCapabilities};
use tairix_kernel_sec::identity::UserId;
use tairix_log::{Event, EventId, Field, FieldValue, Level, Sink};
use tairix_virtio::{
    ChainSegment, Direction, DmaHost, DmaSlab, RequestQueue, SplitQueue, Status, Transport,
    TRANSPORT_FEATURES, VIRTIO_F_ACCESS_PLATFORM,
};

/// The kernel identity the driver binds its MSI line to and derives its
/// capabilities under: a fixed kernel id below the task-id draw, apart from the
/// unlock and fault-service identities.
const MISBEHAVE_OWNER: ProcessId = ProcessId(0x5b8);

/// The driver's word that the canary is clean, on the audit stream: outside
/// every registered range, so no kernel record shares it.
const CANARY_CLEAN_RECORD: EventId = EventId(0x7E57_0001);

/// The driver's declaration of what it is about to aim at, likewise.
const DECLARED_RECORD: EventId = EventId(0x7E57_0003);

/// Descriptors the driver's queue holds: a request at a time, the rest
/// letting them rotate.
const REQUESTS: u16 = 8;

/// The device class's budgets the driver gives the fault service to record
/// the refusal before it calls the run failed.
const FAULT_RECORD_WAITS: u64 = 3;

/// The unit translates with no function found mastering.
const TRANSLATING: u32 = 1 << 0;
/// Mastering was granted the node.
const MASTERED: u32 = 1 << 1;
/// The driver declared its aim.
const DECLARED: u32 = 1 << 2;
/// The refused write was recorded.
const FAULTED: u32 = 1 << 3;
/// The canary was judged clean.
const CANARY_CLEAN: u32 = 1 << 4;
/// Mastering was withdrawn from the node.
const WITHDRAWN: u32 = 1 << 5;
/// Every witness the run needs.
const EVERY_WITNESS: u32 = TRANSLATING | MASTERED | DECLARED | FAULTED | CANARY_CLEAN | WITHDRAWN;

/// The canary's page: a unit's record need not keep an IOVA's low twelve bits.
const PAGE_MASK: u64 = !(PAGE_SIZE as u64 - 1);

tairix_itest_finisher::failure_table! {
    /// Where the fault vertical failed.
    enum Step {
        /// The unit did not come up translating with its fault path served.
        Unit = 1 => "the unit did not come up translating with nothing stopped or refused",
        /// Mastering changed other than the run allows.
        Mastering = 2 =>
            "bus mastering changed other than granted once, then withdrawn from that node",
        /// The declaration was incomplete.
        Declaration = 3 => "the driver's declaration lacked its unit, streams or canary",
        /// A fault that was not the aimed write.
        ForeignFault = 4 => "a translation fault was not the declared write's",
        /// Mastering came before the unit translated.
        EarlyGrant = 5 => "bus mastering was granted before the unit translated",
        /// The declaration came before the grant.
        EarlyDeclaration = 6 => "the driver declared its aim before its node was granted mastering",
        /// The fault came before the unit or the declaration.
        EarlyFault = 7 =>
            "the refused write was recorded before the unit translated or the aim was declared",
        /// The canary was judged before the fault was recorded.
        EarlyCanary = 8 => "the canary was judged before the refused write was recorded",
        /// Mastering was withdrawn too soon.
        EarlyWithdrawal = 9 =>
            "bus mastering was withdrawn before the grant or the canary's judgement",
        /// The seam offered no static audit sink.
        NoAudit = 10 => "the PID 1 seam offered no static audit sink",
        /// The driver was not admitted.
        Spawn = 11 => "the misbehaving driver could not be admitted",
        /// The driver stopped short.
        Driver = 12 => "the misbehaving driver stopped short",
    }
}

/// What a unit's record of a refused access states.
#[derive(Copy, Clone)]
pub struct Records {
    /// Which way the access went.
    pub direction: bool,
    /// The address it named.
    pub address: bool,
}

/// The run's witnesses, each accepted only once those it follows have
/// arrived, and the queue the driver waits on for the refusal's record.
struct FaultRun {
    /// What the unit's fault records state.
    records: Records,
    /// The witnesses in, a bit each.
    seen: AtomicU32,
    /// The node granted bus mastering once the unit translates.
    node: AtomicU64,
    /// The unit the driver declared its device masters behind.
    unit: AtomicU64,
    /// The first of the streams the driver declared.
    first_stream: AtomicU64,
    /// How many streams the driver declared.
    streams: AtomicU64,
    /// The page of the canary the driver declared.
    canary: AtomicU64,
    /// Woken as the refusal's record arrives.
    recorded: WaitQueue,
}

impl FaultRun {
    /// Nothing witnessed, of a unit whose records state `records`.
    const fn new(records: Records) -> Self {
        Self {
            records,
            seen: AtomicU32::new(0),
            node: AtomicU64::new(u64::MAX),
            unit: AtomicU64::new(u64::MAX),
            first_stream: AtomicU64::new(u64::MAX),
            streams: AtomicU64::new(0),
            canary: AtomicU64::new(u64::MAX),
            recorded: WaitQueue::new(),
        }
    }

    /// Record `witness`, which follows every one of `after`: arriving earlier
    /// fails the run at `early`, and the one completing the set passes it.
    fn follows(&self, witness: u32, after: u32, early: Step) -> Verdict<Step> {
        let seen = self.seen.fetch_or(witness, Ordering::AcqRel);
        if seen & after != after {
            Verdict::Fail(early)
        } else if seen | witness == EVERY_WITNESS {
            Verdict::Pass(
                "the refused write was recorded, the canary is clean and the function stopped mastering",
            )
        } else {
            Verdict::Pending
        }
    }

    /// Whether `witness` is in.
    fn seen(&self, witness: u32) -> bool {
        self.seen.load(Ordering::Acquire) & witness != 0
    }

    /// A unit came up: translating with its fault path served, or the run
    /// proves nothing.
    fn unit_up(&self, event: &Event<'_>) -> Verdict<Step> {
        if field_str(event, "outcome") == Some("translating")
            && field_u64(event, "stopped") == Some(0)
            && field_u64(event, "refused") == Some(0)
        {
            self.seen.fetch_or(TRANSLATING, Ordering::AcqRel);
            Verdict::Pending
        } else {
            Verdict::Fail(Step::Unit)
        }
    }

    /// A function's bus mastering changed: granted once a unit translates,
    /// and withdrawn, read back, from the node granted it once the canary is
    /// judged.
    fn mastering(&self, event: &Event<'_>) -> Verdict<Step> {
        let node = field_u64(event, "node");
        let applied = field_str(event, "outcome") == Some("applied");
        match (field_str(event, "master"), node) {
            (Some("on"), Some(node)) if applied => {
                self.node.store(node, Ordering::Release);
                self.follows(MASTERED, TRANSLATING, Step::EarlyGrant)
            }
            (Some("off"), Some(node)) if applied && node == self.node.load(Ordering::Acquire) => {
                self.follows(WITHDRAWN, MASTERED | CANARY_CLEAN, Step::EarlyWithdrawal)
            }
            _ => Verdict::Fail(Step::Mastering),
        }
    }

    /// The driver named what it is about to aim at.
    fn declared(&self, event: &Event<'_>) -> Verdict<Step> {
        let (Some(unit), Some(first), Some(count), Some(canary)) = (
            field_u64(event, "unit"),
            field_u64(event, "first_stream"),
            field_u64(event, "streams"),
            field_u64(event, "canary"),
        ) else {
            return Verdict::Fail(Step::Declaration);
        };
        self.unit.store(unit, Ordering::Release);
        self.first_stream.store(first, Ordering::Release);
        self.streams.store(count, Ordering::Release);
        self.canary.store(canary & PAGE_MASK, Ordering::Release);
        self.follows(DECLARED, MASTERED, Step::EarlyDeclaration)
    }

    /// The refused write, recorded against everything the driver declared.
    fn fault(&self, event: &Event<'_>) -> Verdict<Step> {
        let first = self.first_stream.load(Ordering::Acquire);
        let streams = first..first.saturating_add(self.streams.load(Ordering::Acquire));
        let ours = self.seen(DECLARED)
            && field_u64(event, "node") == Some(self.node.load(Ordering::Acquire))
            && field_u64(event, "unit") == Some(self.unit.load(Ordering::Acquire))
            && field_u64(event, "stream").is_some_and(|stream| streams.contains(&stream))
            && (!self.records.address
                || field_u64(event, "iova").map(|iova| iova & PAGE_MASK)
                    == Some(self.canary.load(Ordering::Acquire)))
            && field_str(event, "reason") == Some("unmapped")
            && (!self.records.direction || field_str(event, "access") == Some("write"));
        if !ours {
            return Verdict::Fail(Step::ForeignFault);
        }
        let verdict = self.follows(FAULTED, TRANSLATING | DECLARED, Step::EarlyFault);
        // The service drains with the unit unlocked, in its own task.
        if let Some(arch) = wait_arch() {
            self.recorded.wake_all(arch);
        }
        verdict
    }
}

impl Witness for FaultRun {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.id == AuditEvent::DmaTranslationUnit.id() {
            self.unit_up(event)
        } else if event.id == AuditEvent::DmaTranslationFault.id() {
            self.fault(event)
        } else if event.id == AuditEvent::DmaBusMaster.id() {
            self.mastering(event)
        } else if event.id == DECLARED_RECORD {
            self.declared(event)
        } else if event.id == CANARY_CLEAN_RECORD {
            self.follows(CANARY_CLEAN, FAULTED, Step::EarlyCanary)
        } else {
            Verdict::Pending
        }
    }
}

/// The production PID 1 seam, with the misbehaving driver admitted in place of
/// root unlock before the dispatch loop.
static INIT_SPAWN: X86_64InitSpawn = X86_64InitSpawn::with_pre_dispatch(misbehave_pre_dispatch);

/// Admit the misbehaving driver kthread before the dispatch loop diverges. It
/// runs on first dispatch, so it parks normally. Nothing else is released: the
/// run is judged on the witness alone.
fn misbehave_pre_dispatch(ctx: &'static (dyn InitSpawnCtx + Sync)) {
    let Some(audit) = ctx.static_audit() else {
        fail(Step::NoAudit);
    };
    let body = Box::new(move |yielder: &mut dyn YieldHandle| {
        let Err(stage) = run_driver(ctx, audit, yielder);
        fail_with(
            Step::Driver,
            Field {
                key: "stage",
                value: FieldValue::Str(stage),
            },
        );
    });
    if ctx.spawn_kernel_service(body).is_none() {
        fail(Step::Spawn);
    }
}

/// The capabilities the driver reaches its hardware through: the DMA host's
/// `alloc_dma` gates on `CAP_MEM_DMA`, the register-window map on
/// `CAP_MMIO_MAP`.
fn driver_caps() -> CapabilitySet {
    let mut caps = CapabilitySet::empty();
    caps.insert(CapabilityId::MMIO_MAP);
    caps.insert(CapabilityId::MEM_DMA);
    caps
}

/// The translated virtio-blk node the probe published, and the streams its
/// unit knows its DMA by.
fn translated_block_node() -> Result<(HwNode, IommuStreams), &'static str> {
    let snapshot = HW_TREE_SOURCE
        .snapshot()
        .map_err(|_| "hardware-tree snapshot")?;
    let key = HwMatchKey::virtio(VIRTIO_BLK_DEVICE_ID);
    snapshot_nodes(&snapshot)
        .ok_or("hardware-tree decode")?
        .find_map(|node| {
            let streams = node
                .resources()
                .iter()
                .find_map(|resource| resource.iommu_streams().ok())?;
            node.match_keys().contains(&key).then_some((node, streams))
        })
        .ok_or("no translated virtio-blk node")
}

/// A carve, and the segment handing the device its first `len` bytes: a carve
/// spans whole pages, which the device would otherwise take as part of the
/// request.
struct Staged {
    slab: DmaSlab,
    segment: ChainSegment,
}

impl Staged {
    /// Carve `len` bytes for the device to move `direction`.
    fn carve(host: &FloorHost, len: usize, direction: Direction) -> Result<Self, &'static str> {
        let slab = host.alloc_dma_zeroed(len).map_err(|_| "request carve")?;
        let segment = ChainSegment {
            device_addr: slab.device_addr(),
            len: u32::try_from(len).map_err(|_| "segment length")?,
            direction,
        };
        Ok(Self { slab, segment })
    }
}

/// The device as the driver drives it: its one request queue, and the header
/// and status every request it makes reuses.
struct Block {
    transport: PciTransport,
    host: &'static FloorHost,
    rq: RequestQueue,
    header: Staged,
    status: Staged,
    budget_ns: u64,
}

impl Block {
    /// Drive `device` as a block device whose DMA its unit translates.
    fn open(device: FloorDevice) -> Result<Self, &'static str> {
        let FloorDevice {
            mut transport,
            host,
        } = device;
        let negotiated = tairix_virtio::negotiate(
            &mut transport,
            || host.device_quiesced(),
            |offered| Ok::<_, tairix_virtio::VirtioError>(offered & TRANSPORT_FEATURES),
        )
        .map_err(|_| "feature negotiation")?;
        if negotiated.features & VIRTIO_F_ACCESS_PLATFORM == 0 {
            return Err("the device would reach memory around its unit");
        }
        let mut header = Staged::carve(host, wire::HEADER_LEN, Direction::DeviceRead)?;
        let kind = wire::VIRTIO_BLK_T_IN.to_le_bytes();
        header
            .slab
            .as_bytes_mut()
            .get_mut(..kind.len())
            .ok_or("request header carve")?
            .copy_from_slice(&kind);
        let status = Staged::carve(host, wire::STATUS_LEN, Direction::DeviceWrite)?;
        let queue = SplitQueue::new(&mut transport, host, 0, REQUESTS, wire::REQUEST_CHAIN_LEN)
            .map_err(|_| "queue setup")?;
        transport.set_status(negotiated.status.with(Status::DRIVER_OK));
        Ok(Self {
            transport,
            host,
            rq: RequestQueue::new(queue),
            header,
            status,
            budget_ns: BlkDeviceClass::Virtual.budget().deadline_ns,
        })
    }

    /// Ask the device to write sector 0 through `into`, answering the bytes it
    /// says it wrote.
    fn read_sector0(&mut self, into: ChainSegment) -> Result<u32, DriverError> {
        if let Some(status) = self.status.slab.as_bytes_mut().first_mut() {
            *status = wire::STATUS_UNANSWERED;
        }
        let chain = [self.header.segment, into, self.status.segment];
        self.rq
            .submit_and_wait(&mut self.transport, self.host, &chain, self.budget_ns)
            .map(|used| used.written)
    }

    /// The status the device answered the last request with.
    fn answered(&self) -> Option<u8> {
        self.status.slab.as_bytes().first().copied()
    }
}

/// A zeroed page of ours that the device's domain does not map: a write that
/// leaked past the unit would change it.
struct Canary {
    iova: u64,
    bytes: NonNull<u8>,
}

impl Canary {
    /// A frame drawn from `frames`, zeroed.
    fn zeroed(frames: &FrameAllocator) -> Result<Self, &'static str> {
        let frame = frames
            .alloc(MemoryClass::Kernel)
            .map_err(|_| "canary frame")?;
        let bytes = SPAWN_TABLE_PHYSMAP
            .translate(frame.start(), PAGE_SIZE)
            .ok_or("canary not in direct map")?;
        for offset in 0..PAGE_SIZE {
            // SAFETY: `bytes` covers `PAGE_SIZE` bytes of a frame just
            // allocated, which no CPU mapping but the direct map's reaches;
            // the device is the one other writer it may have, so every access
            // is volatile.
            unsafe { bytes.as_ptr().add(offset).write_volatile(0) };
        }
        Ok(Self {
            iova: frame.start().as_u64(),
            bytes,
        })
    }

    /// Whether the page still reads zero.
    fn clean(&self) -> bool {
        (0..PAGE_SIZE).all(|offset| {
            // SAFETY: the frame and pointer `zeroed` wrote through, read
            // volatile for the same reason.
            unsafe { self.bytes.as_ptr().add(offset).read_volatile() == 0 }
        })
    }
}

/// Declare to the witness the unit and `streams` the device masters as, and
/// the `canary` it is about to be aimed at.
fn declare(audit: &(dyn Sink + Sync), streams: IommuStreams, canary: &Canary) {
    let field = |key, value| Field {
        key,
        value: FieldValue::UnsignedInt(value),
    };
    tairix_log::log(
        audit,
        &Event {
            level: Level::Info,
            id: DECLARED_RECORD,
            message: "dma-fault vertical: aiming a write at the canary",
            fields: &[
                field("unit", u64::from(streams.unit())),
                field("first_stream", u64::from(streams.first())),
                field("streams", u64::from(streams.count())),
                field("canary", canary.iova),
            ],
        },
    );
}

/// Park until the witness holds the fault service's record of the refusal,
/// giving it [`FAULT_RECORD_WAITS`] of the device's budgets.
fn await_fault_record(
    parker: &Parker,
    yielder: &mut dyn YieldHandle,
    budget_ns: u64,
) -> Result<(), &'static str> {
    let due = parker
        .now_ns()
        .saturating_add(budget_ns.saturating_mul(FAULT_RECORD_WAITS));
    loop {
        // Registered before the check, so a record landing in between
        // re-readies the park instead of being slept through.
        parker
            .register(&WITNESS.recorded, Some(due))
            .map_err(|_| "no room to wait for the fault record")?;
        if WITNESS.seen(FAULTED) {
            return Ok(());
        }
        if parker.now_ns() >= due {
            return Err("the refused write was never recorded");
        }
        yielder.park();
    }
}

/// Bring the misbehaving virtio-blk-PCI device up through its node's
/// translation domain, read the planted sector through it, then provoke one
/// live fault and prove the refused write landed nowhere. On success it parks
/// for life; the witness ends the run.
fn run_driver(
    ctx: &'static (dyn InitSpawnCtx + Sync),
    audit: &'static (dyn Sink + Sync),
    yielder: &mut dyn YieldHandle,
) -> Result<Infallible, &'static str> {
    let frames = ctx.static_frames().ok_or("no kernel frame allocator")?;
    let translation = ctx.dma_translation().ok_or("no dma translation unit")?;
    let parker = Parker::current().ok_or("the driver cannot park")?;
    let (node, streams) = translated_block_node()?;
    let record = TaskCapabilities::derive(
        MISBEHAVE_OWNER,
        UserId(0),
        driver_caps(),
        driver_caps(),
        audit,
    )
    .map_err(|_| "no memory for the driver's capability record")?;
    let caller: &'static TaskCapabilities = forever(Box::new(record));
    let mut block = Block::open(bring_up_virtio_pci(
        ctx,
        &node,
        caller,
        audit,
        frames,
        Confinement::Translated,
    )?)?;

    // The device reaches its domain's mappings through the unit: the planted
    // sector reads back whole.
    let sector = usize::try_from(wire::SECTOR_SIZE).map_err(|_| "sector size")?;
    let data = Staged::carve(block.host, sector, Direction::DeviceWrite)?;
    let written = block
        .read_sector0(data.segment)
        .map_err(|_| "the planted sector's read did not complete through the unit")?;
    match block.answered() {
        Some(wire::STATUS_OK) => {}
        Some(wire::STATUS_IOERR) => return Err("the planted sector's read failed"),
        Some(wire::STATUS_UNSUPP) => return Err("the planted sector's read was refused"),
        Some(wire::STATUS_UNANSWERED) => return Err("the planted sector's read was not answered"),
        Some(_) => return Err("the planted sector's read answered no status the device has"),
        None => return Err("the status carve holds no byte"),
    }
    let vouched = sector
        .checked_add(wire::STATUS_LEN)
        .ok_or("request length")?;
    if usize::try_from(written).ok() != Some(vouched) {
        return Err("the device vouched for other than the planted sector");
    }
    let planted = data
        .slab
        .as_bytes()
        .get(..sector)
        .ok_or("the sector's carve is short")?
        .iter()
        .enumerate()
        .all(|(i, &byte)| byte == sector0_byte(i));
    if !planted {
        return Err("the planted sector read back changed");
    }

    // QEMU bounces a mapping its unit refuses and drops the write when it
    // unmaps it, so the request may well complete: the refusal is proven by
    // the unit's record and the canary, never by the device's answer.
    let canary = Canary::zeroed(frames)?;
    declare(audit, streams, &canary);
    let aimed = ChainSegment {
        device_addr: canary.iova,
        len: wire::SECTOR_SIZE,
        direction: Direction::DeviceWrite,
    };
    match block.read_sector0(aimed) {
        Ok(_) | Err(DriverError::DeviceOffline) => {}
        Err(_) => return Err("the aimed request broke the queue"),
    }

    // Judged only once the unit's refusal is recorded: the device may try the
    // write after the request's wait gave up on it.
    await_fault_record(&parker, yielder, block.budget_ns)?;
    if !canary.clean() {
        return Err("refused DMA write reached the canary page");
    }
    tairix_log::info(
        audit,
        CANARY_CLEAN_RECORD,
        "dma-fault vertical: canary clean",
    );

    // End the owner the way every driver's end does: the function stops
    // mastering before its domain goes.
    if !translation.revoke(node.id(), KERNEL_OWNER) {
        return Err("the unit could not confirm the owner's end");
    }

    // Parked for life, so nothing the device was handed is freed.
    loop {
        yielder.park();
    }
}

// `WITNESS` is the chassis's static, which the driver waits on.
tairix_itest_boot_chassis::observed_kernel! {
    witness: FaultRun = FaultRun::new(crate::RECORDS),
    level: Level::Info,
    init_spawn: &INIT_SPAWN,
}
