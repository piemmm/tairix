//! The freestanding body of the mass-storage `Run` binary (`main.rs`):
//! URB-backed transport, LUN bring-up, per-LUN block-service publication,
//! and the wait-set serve loop (`plans/DEVICES.md` D2).

use tairix_abi::blkio::{
    encode_error_completion, fault_domain_wait_timeout, recovery_wait_timeout, Answer,
    BlkCompletion, BlkHealth, BlkHealthState, BlkMedium, BlkPublication, BlkStatus, BlkTransport,
    FaultDomain, FaultDomainState, RecoveryAction, RecoveryLadder, BLK_COMPLETION_LEN,
    BLK_DATA_LEN, BLK_REQUEST_LEN,
};
use tairix_abi::hwtree::HW_NODE_ROOT;
use tairix_abi::sysinfo::BlkHealthTransition;
use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::usb_urb::ENDPOINT_ADDRESS_IN;
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::{CapabilityId, Errno, HwDeviceClass, HwMatchKey, HwNode, HwProperty, HwResource};
use tairix_caps::CapabilitySet;
use tairix_drv_storage_usb_msd::bot::{Bot, MsdTransport};
use tairix_drv_storage_usb_msd::cbi::{Cbi, CbiStatus};
use tairix_drv_storage_usb_msd::desc::{
    find_storage_interface, StorageInterface, StorageProtocol, UasEndpoints,
};
use tairix_drv_storage_usb_msd::ready::{NotReady, Readiness, ReadyWait, WaitEnd, MEDIA_POLL_NS};
use tairix_drv_storage_usb_msd::recover::{
    failed_closed, serve_lun_with_domain, FailedClosed, LunRecovery, ServeBuffers,
};
use tairix_drv_storage_usb_msd::scsi::{
    CommandSet, Inquiry, LunBlock, LunState, ScsiDevice, ScsiTransport, DEVICE_TYPE_DIRECT_ACCESS,
    MAX_LUNS,
};
use tairix_drv_storage_usb_msd::serve::blk_block_for;
use tairix_drv_storage_usb_msd::uas::{Uas, UasPipes};
use tairix_drvrt::exit::{end, DriverExit};
use tairix_drvrt::{RtDriverHost, RtGrantSyscalls};
use tairix_log::{log, Event, EventId, Field, FieldValue, Level};
use tairix_rt::LogSink;
use tairix_usb::device::BULK_BUF_LEN;
use tairix_usb::transport::{
    read_configuration, read_serial_number, Deadline, DeviceSerial, UrbCall, UrbClient, UrbLink,
    CONTROL_BUDGET_MAX,
};
use tairix_util::fmt::format_hex_u64;

/// Diagnostic event id: the one-shot "LUNs published, serving" beacon.
const MSD_READY: EventId = EventId(27_360);

/// Diagnostic event id: a bring-up step completed.
const MSD_SETUP: EventId = EventId(27_361);

/// Diagnostic event id: a bring-up or serve step failed.
const MSD_ERROR: EventId = EventId(27_362);

/// Diagnostic event id: one LUN was brought up and its node published.
const MSD_LUN_READY: EventId = EventId(27_363);

/// Diagnostic event id: one LUN was skipped (not a direct-access unit) —
/// logged, never a crash.
const MSD_LUN_SKIPPED: EventId = EventId(27_364);

/// Diagnostic event id: the interface disappeared; nodes retracted and
/// the driver exits for a clean reload on re-plug.
const MSD_DETACHED: EventId = EventId(27_365);

/// Diagnostic event id: a LUN's recovery grace window elapsed without it
/// answering, so it failed closed. The disk stays present and its endpoint
/// keeps serving fail-closed answers — a later genuine return still recovers
/// it (sticky-but-recoverable, no reboot).
const MSD_GRACE_EXPIRED: EventId = EventId(27_366);

/// Diagnostic event id: the recovery ladder escalated to a transport reset
/// for a stalling LUN — the bounded step taken to try to bring a recovering
/// unit back before its grace window is left to fail it closed.
const MSD_RECOVERY_RESET: EventId = EventId(27_367);

/// Diagnostic event id: a LUN reported itself gone, failing closed with no
/// grace window to ride out.
const MSD_HEALTH_OFFLINE: EventId = EventId(27_374);

/// Diagnostic event id: a LUN failed closed on a fault nothing can recover.
const MSD_HEALTH_FAILED: EventId = EventId(27_375);

/// Diagnostic event id: a broken exchange reset the transport, clearing the
/// halt of each bulk pipe on the device and in the controller.
const MSD_TRANSPORT_RESET: EventId = EventId(27_376);

/// Diagnostic event id: a unit is present with no medium, and is tested for
/// one being inserted.
const MSD_LUN_EMPTY: EventId = EventId(27_377);

/// Diagnostic event id: a unit is coming ready — a disk spinning up — and
/// its request is held until it is, with no reset and no retry spent.
const MSD_LUN_COMING_READY: EventId = EventId(27_378);

/// Diagnostic event id: a unit that needed an initializing command was sent
/// START STOP UNIT.
const MSD_LUN_STARTED: EventId = EventId(27_379);

/// Diagnostic event id: a unit's medium left or changed; its node is
/// retracted, and a medium that arrives is published afresh.
const MSD_LUN_MEDIUM_LEFT: EventId = EventId(27_380);

/// Diagnostic event id: a unit was given up on: it needs a person, refused,
/// or did not come ready within its ready budget.
const MSD_LUN_NOT_READY: EventId = EventId(27_381);

/// Diagnostic event id: a LUN reported itself unhealthy while still serving
/// valid data (a recovered-error threshold, a pending sector reallocation) —
/// the device-level [`BlkHealthTransition::Degraded`] edge.
const MSD_HEALTH_DEGRADED: EventId = EventId(27_368);

/// Diagnostic event id: a LUN stalled or reset and entered its bounded
/// recovery grace window — the device-level [`BlkHealthTransition::Recovering`]
/// edge. Its I/O is ridden out reissuably while it is given a chance to return.
const MSD_HEALTH_RECOVERING: EventId = EventId(27_369);

/// Diagnostic event id: a degraded, recovering, or failed-closed LUN returned
/// to healthy service — the device-level [`BlkHealthTransition::Recovered`]
/// edge. "The disk came back": logged as a recovery, not a fault.
const MSD_HEALTH_RECOVERED: EventId = EventId(27_370);

/// Diagnostic event id: the device's shared transport reset, holding every
/// LUN reissuable under one recovery window — the fault-domain
/// [`BlkHealthTransition::Recovering`] edge for the shared BOT transport.
const MSD_DOMAIN_RECOVERING: EventId = EventId(27_371);

/// Diagnostic event id: the device's shared transport demonstrably returned
/// (a unit completed a real transfer), recovering the whole device — the
/// fault-domain [`BlkHealthTransition::Recovered`] edge.
const MSD_DOMAIN_RECOVERED: EventId = EventId(27_372);

/// Diagnostic event id: the shared-transport recovery window elapsed without a
/// return, failing the whole device closed. It stays sticky-but-recoverable —
/// a later genuine transfer recovers it with no reboot.
const MSD_DOMAIN_OFFLINE: EventId = EventId(27_373);

/// Requests one client of a per-LUN endpoint may hold at once. The volume
/// layer submits one request at a time (it blocks on the reply); the room
/// beyond absorbs a re-submit racing the previous reply.
const BLK_ENDPOINT_DEPTH: usize = 4;

/// The class-side URB transport: one synchronous, capability-checked
/// `ipc_call` to the host-controller driver's per-interface endpoint. It
/// records a vanished endpoint (`Errno::NotFound`) so the serve loop can
/// retract the LUN nodes and exit for a clean reload.
struct IpcUrbCall {
    endpoint: u64,
    disconnected: bool,
}

impl UrbCall for IpcUrbCall {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        match tairix_rt::ipc_call(self.endpoint, request, reply) {
            Ok(len) => Ok(len),
            Err(neg) => {
                let errno = Errno::from_syscall(neg);
                // Only a vanished endpoint is a detach. An unreadable refusal
                // is not one, so it leaves the LUNs published and lets the
                // unit's own recovery ladder fail it closed.
                if errno == Errno::NotFound {
                    self.disconnected = true;
                }
                Err(errno)
            }
        }
    }
}

/// The driver's one URB link to its interface; both wire-transport adapters
/// — [`UrbTransport`] for BOT/CBI and [`UasUrbPipes`] for UAS — move their
/// bytes through it.
type MsdLink = UrbLink<'static, IpcUrbCall>;

/// Whether the interface's transport endpoint has vanished (the HCD retracted
/// the interface: the device was unplugged).
fn disconnected(link: &MsdLink) -> bool {
    link.client().transport().disconnected
}

/// An exchange of `exchange_ns` beginning now.
fn exchange_of(exchange_ns: u64) -> Deadline {
    Deadline::after(exchange_ns, tairix_rt::clock_get)
}

/// Clear the halt of each of `endpoints`, in order, logging the reset once
/// with how it went.
fn clear_pipes(link: &mut MsdLink, endpoints: &[u8]) -> Result<(), Errno> {
    let cleared = endpoints
        .iter()
        .try_for_each(|&endpoint| link.clear_halt(endpoint));
    let (level, outcome) = match cleared {
        Ok(()) => (Level::Warn, 0),
        Err(errno) => (Level::Error, errno as u64),
    };
    log_hex_event(
        MSD_TRANSPORT_RESET,
        level,
        "usb-msd: a broken exchange reset the transport",
        "errno_hex",
        outcome,
    );
    cleared
}

/// [`MsdTransport`] (the BOT/CBI seam) over the URB link, addressing the
/// endpoints the device's own configuration descriptor named.
struct UrbTransport {
    link: MsdLink,
    bulk_in_endpoint: u8,
    bulk_out_endpoint: u8,
    /// The CBI command-completion interrupt endpoint; `0` for a BOT
    /// interface, whose transport never reads one (a use is refused).
    interrupt_endpoint: u8,
    /// The exchange every transfer is bounded by.
    exchange: Deadline,
}

/// A control request runs within what the exchange has left, as every other
/// transfer does, so a reset recovery cannot outlast the command it serves.
impl MsdTransport for UrbTransport {
    fn control_in(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, Errno> {
        let budget = self.exchange.remaining_ms().ok_or(Errno::TimedOut)?;
        self.link.control_in(setup, data, budget)
    }

    fn control_out(&mut self, setup: [u8; 8], data: &[u8]) -> Result<(), Errno> {
        let budget = self.exchange.remaining_ms().ok_or(Errno::TimedOut)?;
        self.link.control_out(setup, data, budget)
    }

    fn control_no_data(&mut self, setup: [u8; 8]) -> Result<(), Errno> {
        let budget = self.exchange.remaining_ms().ok_or(Errno::TimedOut)?;
        self.link.control_no_data(setup, budget)
    }

    fn bulk_in(&mut self, data: &mut [u8]) -> Result<usize, Errno> {
        self.link
            .bulk_in(self.bulk_in_endpoint, data, self.exchange)
    }

    fn bulk_out(&mut self, data: &[u8]) -> Result<usize, Errno> {
        self.link
            .bulk_out(self.bulk_out_endpoint, data, self.exchange)
    }

    fn interrupt_in(&mut self, data: &mut [u8]) -> Result<usize, Errno> {
        if self.interrupt_endpoint == 0 {
            return Err(Errno::NotImplemented);
        }
        let completion = self.link.interrupt_in(
            self.interrupt_endpoint,
            data.len(),
            data,
            Some(self.exchange),
        )?;
        usize::try_from(completion.transferred).map_err(|_| Errno::LengthOutOfRange)
    }

    fn discard_interrupts(&mut self) -> Result<(), Errno> {
        if self.interrupt_endpoint == 0 {
            return Err(Errno::NotImplemented);
        }
        self.link
            .discard_reports(self.interrupt_endpoint | ENDPOINT_ADDRESS_IN)
    }

    fn begin_exchange(&mut self, exchange_ns: u64) {
        self.exchange = exchange_of(exchange_ns);
    }

    fn clear_halts(&mut self) -> Result<(), Errno> {
        clear_pipes(
            &mut self.link,
            &[
                self.bulk_in_endpoint | ENDPOINT_ADDRESS_IN,
                self.bulk_out_endpoint,
            ],
        )
    }

    fn scrub(&mut self) {
        self.link.scrub();
    }
}

/// [`UasPipes`] over the URB link, addressing the four pipes the Pipe
/// Usage descriptors named.
struct UasUrbPipes {
    link: MsdLink,
    endpoints: UasEndpoints,
    /// The exchange every transfer is bounded by.
    exchange: Deadline,
}

impl UasPipes for UasUrbPipes {
    fn command_out(&mut self, iu: &[u8]) -> Result<(), Errno> {
        self.link
            .bulk_out(self.endpoints.command, iu, self.exchange)
            .map(|_| ())
    }

    fn status_in(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        self.link.bulk_in(self.endpoints.status, buf, self.exchange)
    }

    fn data_in(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        self.link
            .bulk_in(self.endpoints.data_in, buf, self.exchange)
    }

    fn data_out(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        self.link
            .bulk_out(self.endpoints.data_out, buf, self.exchange)
    }

    fn begin_exchange(&mut self, exchange_ns: u64) {
        self.exchange = exchange_of(exchange_ns);
    }

    fn clear_halts(&mut self) -> Result<(), Errno> {
        let UasEndpoints {
            command,
            status,
            data_in,
            data_out,
        } = self.endpoints;
        clear_pipes(
            &mut self.link,
            &[
                command,
                status | ENDPOINT_ADDRESS_IN,
                data_in | ENDPOINT_ADDRESS_IN,
                data_out,
            ],
        )
    }

    fn scrub(&mut self) {
        self.link.scrub();
    }
}

/// Emit one structured diagnostic event with a single hex field.
fn log_hex_event(id: EventId, level: Level, message: &'static str, key: &'static str, value: u64) {
    let mut value_buf = [0u8; 16];
    log(
        &LogSink,
        &Event {
            level,
            id,
            message,
            fields: &[Field {
                key,
                value: FieldValue::Str(format_hex_u64(value, &mut value_buf)),
            }],
        },
    );
}

/// Emit one structured diagnostic event with up to two hex fields.
fn log_hex_fields(
    id: EventId,
    level: Level,
    message: &'static str,
    values: &[(&'static str, u64); 2],
) {
    let mut first = [0u8; 16];
    let mut second = [0u8; 16];
    log(
        &LogSink,
        &Event {
            level,
            id,
            message,
            fields: &[
                Field {
                    key: values[0].0,
                    value: FieldValue::Str(format_hex_u64(values[0].1, &mut first)),
                },
                Field {
                    key: values[1].0,
                    value: FieldValue::Str(format_hex_u64(values[1].1, &mut second)),
                },
            ],
        },
    );
}

/// One publication of a unit: its node, the binding its requests carry, what
/// it was brought up as, and its health.
struct LunServe {
    node_id: u32,
    inquiry: Inquiry,
    publication: BlkPublication,
    state: LunState,
    /// The unit's health state machine and recovery grace window.
    health: BlkHealth,
    /// The unit's recovery-escalation ladder: what this driver does to the
    /// hardware between reissued attempts while the unit is recovering.
    ladder: RecoveryLadder,
    /// The request held while the unit comes ready.
    hold: Option<Hold>,
    /// When a unit whose medium can leave is next asked whether it has: its
    /// drive raises nothing on its own when it does.
    poll_ns: Option<u64>,
}

/// A request held while its unit comes ready.
struct Hold {
    ticket: u64,
    request: [u8; BLK_REQUEST_LEN],
    len: usize,
    wait: ReadyWait,
}

/// A unit's endpoint, bound at its first publication and kept for the life
/// of the driver, so a request made for an earlier publication is still
/// answered, refused stale; and the data window of its current publication.
struct Channel {
    endpoint: u64,
    window: Window,
    /// Whether the endpoint is a member of the serve wait-set.
    joined: bool,
}

/// A publication's shared data window: the kernel retires a region once the
/// node it was conferred through leaves the tree, so each publication takes
/// a fresh one. Unmapped when dropped.
struct Window {
    base: usize,
    shm_id: u64,
}

impl Window {
    fn create() -> Option<Self> {
        let mut shm_id = 0u64;
        // A negative return is the errno and a base this pointer width cannot
        // hold is equally unusable: either way there is no window.
        let base = usize::try_from(tairix_rt::shm_create(BLK_DATA_LEN, &mut shm_id)).ok()?;
        Some(Self { base, shm_id })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: `shm_create` mapped `BLK_DATA_LEN` bytes of zeroed,
        // cacheable, RW (non-executable) memory into this process at `base`,
        // and it stays mapped until this window is dropped. `&mut self` makes
        // the slice the one reference into it in this address space; the
        // consumer maps the same frames through its own grant.
        unsafe { core::slice::from_raw_parts_mut(self.base as *mut u8, BLK_DATA_LEN) }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // A refused unmap leaves the region mapped until the driver exits;
        // nothing else can be done with it.
        let _ = tairix_rt::shm_unmap(self.base as u64, BLK_DATA_LEN);
    }
}

/// Where a unit is in its life.
// The units live in one fixed array for the driver's life and change phase
// rarely, so a published unit's size costs one move per transition.
#[allow(clippy::large_enum_variant)]
enum Phase {
    /// Coming up.
    Arriving { inquiry: Inquiry, wait: ReadyWait },
    /// Present with no medium: tested for one being inserted at `due_ns`.
    Empty { inquiry: Inquiry, due_ns: u64 },
    /// A removable unit whose medium was given up on: tested at `due_ns` for
    /// that medium leaving or changing, and not brought up again while it
    /// stays.
    Rejected { inquiry: Inquiry, due_ns: u64 },
    /// Published.
    Serving(LunServe),
    /// Not a disk, or a fixed one given up on.
    Refused,
}

/// One logical unit of the device.
struct Lun {
    phase: Phase,
    channel: Option<Channel>,
}

impl Lun {
    /// The instant this unit next needs a command of its own, if it does.
    fn due_ns(&self) -> Option<u64> {
        match &self.phase {
            Phase::Arriving { wait, .. } => Some(wait.due_ns()),
            Phase::Empty { due_ns, .. } | Phase::Rejected { due_ns, .. } => Some(*due_ns),
            Phase::Serving(serve) => match &serve.hold {
                Some(hold) => Some(hold.wait.due_ns()),
                None => serve.poll_ns,
            },
            Phase::Refused => None,
        }
    }
}

/// Create the block-service endpoint `id`. Binding it grant-restricted
/// (`send_caps` carries `CAP_IPC_ENDPOINT`) makes the kernel mint this
/// driver the matching per-endpoint grant, which it forwards onto the LUN
/// node so a consumer inherits exactly the right to drive this one unit.
/// `false` if the kernel refused the id.
fn create_blk_endpoint(id: u64) -> bool {
    let mut send_caps = CapabilitySet::empty();
    send_caps.insert(CapabilityId::IPC_ENDPOINT);
    let recv_caps = CapabilitySet::empty();
    tairix_rt::call_create(
        id,
        &send_caps,
        &recv_caps,
        BLK_REQUEST_LEN,
        BLK_COMPLETION_LEN,
        BLK_ENDPOINT_DEPTH,
    ) == 0
}

/// Bind LUN `lun`'s block-service endpoint inside this driver's derived
/// block `block_base`: the id is `block_base + lun`. Every create must
/// succeed first try — a refusal means the reserved range was squatted
/// on, and the bring-up fails closed.
fn bind_blk_endpoint(block_base: u64, lun: u8) -> Option<u64> {
    let id = block_base + u64::from(lun);
    if create_blk_endpoint(id) {
        Some(id)
    } else {
        None
    }
}

/// Publish one unit's storage node: class `Storage`, a `tairix,usb-msd-lun`
/// compatible key the volume layer selects on, the two transport grants
/// (the block-service endpoint and the shared data window), and what the
/// unit reported of its medium. Returns the kernel-assigned node id.
fn emit_lun_node(channel: &Channel, medium: BlkMedium) -> Option<u32> {
    let mut node = HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Storage);
    let key = HwMatchKey::compatible(b"tairix,usb-msd-lun").ok()?;
    node.push_match_key(key).ok()?;
    node.push_resource(HwResource::endpoint(channel.endpoint))
        .ok()?;
    node.push_resource(HwResource::shared(channel.window.shm_id))
        .ok()?;
    node.push_resource(HwResource::block_medium(medium)).ok()?;
    // A negative return is the errno; anything else is the assigned node id.
    u32::try_from(tairix_rt::hw_emit_node(&node)).ok()
}

/// Bring a ready unit up: what it reports of itself, its geometry, and its
/// write policy — for an optical drive, what it reports of its disc.
fn bring_up<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    lun: u8,
    inquiry: Inquiry,
) -> Result<LunState, Errno> {
    let report = scsi.probe(lun, inquiry)?;
    scsi.set_medium(lun, report.medium);
    let geometry = scsi.read_capacity(lun)?;
    if inquiry.is_optical() {
        let disc = scsi.disc(lun, geometry)?;
        return Ok(LunState {
            geometry: disc.geometry,
            write_protected: !disc.random_writable,
            report,
            disc_layout: Some(disc.layout),
        });
    }
    let write_protected = scsi.write_protected(lun)?;
    Ok(LunState {
        geometry,
        write_protected,
        report,
        disc_layout: None,
    })
}

/// Retract every published unit's node (device unplugged / fatal exit).
fn retract_all(luns: &[Lun]) {
    for lun in luns {
        if let Phase::Serving(serve) = &lun.phase {
            retract(serve.node_id);
        }
    }
}

fn retract(node_id: u32) {
    // A device unplug, a medium leaving, or a fatal exit is a surprise
    // removal, never refused for being in use, so the flag set is empty.
    let _ = tairix_rt::hw_remove_node(node_id, tairix_abi::HwRemoveFlags::empty());
}

/// The binding of a fresh publication: the monotonic clock, which no two
/// publications on the machine share, made odd so it is never the binding of
/// a driver that never re-publishes.
fn fresh_binding() -> u64 {
    tairix_rt::clock_get() | 1
}

/// Advance every published unit's recovery grace window on a pure time tick
/// at monotonic `now_ns`, failing closed any unit that has stayed
/// `Recovering` past its window without a further request to fold through
/// `observe` (`BlkHealth::poll`). Called on every serve-loop wake, so a quiet
/// stalled disk still fails closed on time, driven by the timer rather than
/// a busy-poll.
fn expire_idle_grace_windows(luns: &mut [Lun], now_ns: u64) {
    for lun in luns {
        if let Phase::Serving(serve) = &mut lun.phase {
            let before = serve.health.state();
            let after = serve.health.poll(now_ns);
            note_health_edge(before, after, serve.node_id);
        }
    }
}

/// Record a LUN's device-level health edge from `before` to `after` as one
/// audit event, naming the unit's fault-domain node, so a returning disk, a
/// degrade, a grace-window entry, and a fail-closed each land on the health
/// trail (`plans/FIX-IO.md` IO5).
///
/// The Degraded / Recovering / Recovered edges use the **shared**
/// [`BlkHealthTransition`] vocabulary — the same the kernel block client emits
/// for a volume — so a driver process and the consumer cannot classify a
/// recovery or a degrade differently. The fail-closed edges are not part of
/// that vocabulary, and each is logged as what it is: the grace window
/// elapsing ([`MSD_GRACE_EXPIRED`]), a unit reported gone
/// ([`MSD_HEALTH_OFFLINE`]), or a fault nothing recovers
/// ([`MSD_HEALTH_FAILED`]). The disk stays present and sticky-but-recoverable,
/// so a later genuine return is a `Recovered` edge, not a surprise-removal.
/// Surprise removal itself is the hotplug path's event and is never logged
/// here. Edge-triggered: an unchanged state logs nothing, so a run of
/// identical outcomes is one event, not one per request.
fn note_health_edge(before: BlkHealthState, after: BlkHealthState, node_id: u32) {
    if before == after {
        return;
    }
    if let Some(transition) = BlkHealthTransition::for_device(before, after) {
        let (id, level, message) = match transition {
            BlkHealthTransition::Degraded => (
                MSD_HEALTH_DEGRADED,
                Level::Warn,
                "usb-msd: LUN reports itself degraded but still serving",
            ),
            BlkHealthTransition::Recovering => (
                MSD_HEALTH_RECOVERING,
                Level::Warn,
                "usb-msd: LUN stalled/reset, entered its recovery grace window",
            ),
            BlkHealthTransition::Recovered => (
                MSD_HEALTH_RECOVERED,
                Level::Info,
                "usb-msd: LUN recovered, serving normally again",
            ),
        };
        log_hex_event(id, level, message, "node_hex", u64::from(node_id));
    } else if let Some(failed) = failed_closed(before, after) {
        let (id, message) = match failed {
            FailedClosed::GraceElapsed => (
                MSD_GRACE_EXPIRED,
                "usb-msd: LUN recovery grace window elapsed, failing closed",
            ),
            FailedClosed::Gone => (
                MSD_HEALTH_OFFLINE,
                "usb-msd: LUN reported gone, failing closed",
            ),
            FailedClosed::Unrecoverable => (
                MSD_HEALTH_FAILED,
                "usb-msd: LUN failed closed on an unrecoverable fault",
            ),
        };
        log_hex_event(id, Level::Warn, message, "node_hex", u64::from(node_id));
    }
}

/// Record a shared-transport fault-domain edge from `before` to `after` as
/// one audit event, naming the device's transport owner id.
///
/// It uses the **shared** [`BlkHealthTransition`] vocabulary — the same the
/// per-device LUN edges and the kernel block client use — so a device-wide
/// transport recovery and a per-LUN recovery cannot be classified differently.
/// A quiesce (`Healthy → Recovering`, or a re-entry from `Offline`) is
/// [`BlkHealthTransition::Recovering`]; a demonstrated return
/// (`Recovering | Offline → Healthy`) is [`BlkHealthTransition::Recovered`].
/// The fail-closed edge (`→ Offline`, the shared window elapsing) is not part
/// of that vocabulary and is logged as the distinct [`MSD_DOMAIN_OFFLINE`]
/// event; an interior transport has no degraded-but-serving state of its own,
/// so [`BlkHealthTransition::Degraded`] cannot occur. Edge-triggered: an
/// unchanged state logs nothing.
fn note_domain_edge(before: FaultDomainState, after: FaultDomainState, owner: u32) {
    if before == after {
        return;
    }
    if let Some(transition) = BlkHealthTransition::for_fault_domain(before, after) {
        let (id, level, message) = match transition {
            BlkHealthTransition::Recovering => (
                MSD_DOMAIN_RECOVERING,
                Level::Warn,
                "usb-msd: shared transport reset, whole device held recovering under one window",
            ),
            BlkHealthTransition::Recovered => (
                MSD_DOMAIN_RECOVERED,
                Level::Info,
                "usb-msd: shared transport returned, device recovered",
            ),
            // An interior transport never reports itself degraded-but-serving.
            BlkHealthTransition::Degraded => return,
        };
        log_hex_event(id, level, message, "owner_hex", u64::from(owner));
    } else if matches!(after, FaultDomainState::Offline) {
        log_hex_event(
            MSD_DOMAIN_OFFLINE,
            Level::Warn,
            "usb-msd: shared transport recovery window elapsed, device failed closed",
            "owner_hex",
            u64::from(owner),
        );
    }
}

/// The [`BlkStatus`] this driver's interior fault-domain ancestors currently
/// impose on a LUN request, as the kernel folds it over the live tree.
///
/// Called by [`serve_lun_with_domain`] **only on the recovery path** (a stall
/// the device did not answer definitively), so a healthy transfer never asks,
/// and a resetting controller or hub is attributed to the fault domain rather
/// than to the disk. It fails **safe**: a refused answer — no matched node, or
/// a node already gone — imposes nothing, so the leaf answers on its own
/// health.
fn ancestor_status() -> BlkStatus {
    tairix_rt::hw_self_node().map_or(BlkStatus::Ok, |record| record.ancestor_status())
}

/// Map the transport the matched interface node carried: the URB call
/// endpoint's id, the shared bulk data buffer, and the interface number its
/// requests address.
///
/// `Err` is the exit code the entry point returns. A buffer too small for one
/// bulk chunk, or a base this pointer width cannot hold, is a mis-provisioned
/// node refused here, before any slice is built over it.
fn map_urb_transport() -> Result<(u64, &'static mut [u8], u8), i32> {
    // No MMIO/DMA grants to map, so no coherency shim is needed.
    let caps = tairix_drv_storage_usb_msd::REQUIRED_CAPABILITIES
        .iter()
        .copied()
        .collect();
    let Ok(host) = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None) else {
        return Err(end(DriverExit::NoHost, &[]));
    };
    let Some(endpoint) = host.endpoint_grant() else {
        return Err(end(DriverExit::NoResources, &[]));
    };
    let Some(interface) = host
        .property(HwProperty::UsbInterface)
        .and_then(|number| u8::try_from(number).ok())
    else {
        return Err(end(DriverExit::NoResources, &[]));
    };
    let Ok(shm) = host.shared_buffer(BULK_BUF_LEN) else {
        return Err(end(DriverExit::NoResources, &[]));
    };
    Ok((endpoint, &mut shm[..BULK_BUF_LEN], interface))
}

/// Learn `interface`'s transport endpoints from the device's own
/// configuration descriptor (never assumed), read whole through the shared
/// buffer each control-IN lands in.
///
/// `Err` is the exit code the entry point returns.
fn discover_storage_interface(
    client: &mut UrbClient<IpcUrbCall>,
    shm: &[u8],
    interface: u8,
) -> Result<StorageInterface, i32> {
    let config = read_configuration(&mut |setup, data| control_in(client, shm, setup, data))
        .map_err(|_| end(DriverExit::BringupFailed, &[]))?;
    find_storage_interface(&config, interface).map_err(|_| end(DriverExit::BringupFailed, &[]))
}

/// The device's serial number, which its units' identities are taken from:
/// `None` for a device naming none or failing the read, which proves nothing
/// and is still served.
fn read_device_serial(client: &mut UrbClient<IpcUrbCall>, shm: &[u8]) -> Option<DeviceSerial> {
    read_serial_number(&mut |setup, data| control_in(client, shm, setup, data))
        .ok()
        .flatten()
}

/// One control-IN transfer through `client`, its data stage landing in the
/// shared buffer `shm` and copied out into `data`: the bytes delivered.
fn control_in(
    client: &mut UrbClient<IpcUrbCall>,
    shm: &[u8],
    setup: [u8; 8],
    data: &mut [u8],
) -> Result<usize, Errno> {
    let len = u32::try_from(data.len()).map_err(|_| Errno::LengthOutOfRange)?;
    let delivered = usize::try_from(client.control_in(setup, len, CONTROL_BUDGET_MAX)?)
        .map_err(|_| Errno::LengthOutOfRange)?
        .min(data.len());
    let landed = shm.get(..delivered).ok_or(Errno::LengthOutOfRange)?;
    data[..delivered].copy_from_slice(landed);
    Ok(delivered)
}

/// Program entry point. `tairix-rt`'s `_start` calls it once the runtime
/// is set up and routes its return value through the `exit` syscall.
///
/// On success this never returns: the block-service loop runs for the
/// life of the device, and a detach exits `0` so `devmgr` reloads the
/// driver cleanly on re-plug.
fn main() -> i32 {
    let (endpoint, shm, interface_number) = match map_urb_transport() {
        Ok(transport) => transport,
        Err(code) => return code,
    };
    let mut client = UrbClient::new(IpcUrbCall {
        endpoint,
        disconnected: false,
    });
    let interface = match discover_storage_interface(&mut client, shm, interface_number) {
        Ok(interface) => interface,
        Err(code) => return code,
    };
    let serial = read_device_serial(&mut client, shm);

    // Build the wire transport the interface's protocol byte named and run
    // the one shared bring-up + serve body over it.
    let link = UrbLink::new(client, shm);
    match interface.protocol {
        StorageProtocol::Bot { bulk_in, bulk_out } => {
            log_hex_event(
                MSD_SETUP,
                Level::Info,
                "usb-msd: BOT interface + bulk endpoint pair derived from descriptors",
                "in_out_hex",
                (u64::from(bulk_in) << 8) | u64::from(bulk_out),
            );
            let transport = UrbTransport {
                link,
                bulk_in_endpoint: bulk_in,
                bulk_out_endpoint: bulk_out,
                interrupt_endpoint: 0,
                exchange: exchange_of(0),
            };
            let mut scsi = ScsiDevice::new(
                Bot::new(transport, interface.interface_number),
                interface.command_set,
            );
            scsi.set_serial(serial);
            run_device(scsi, endpoint, |scsi| {
                disconnected(&scsi.transport().transport().link)
            })
        }
        StorageProtocol::Cbi {
            bulk_in,
            bulk_out,
            interrupt_in,
        } => {
            log_hex_event(
                MSD_SETUP,
                Level::Info,
                "usb-msd: CBI interface endpoints derived from descriptors",
                "in_out_int_hex",
                (u64::from(bulk_in) << 16) | (u64::from(bulk_out) << 8) | u64::from(interrupt_in),
            );
            let transport = UrbTransport {
                link,
                bulk_in_endpoint: bulk_in,
                bulk_out_endpoint: bulk_out,
                interrupt_endpoint: interrupt_in,
                exchange: exchange_of(0),
            };
            // The accepted CBI command set is UFI (the floppy set), whose
            // completion block carries ASC/ASCQ.
            let status = match interface.command_set {
                CommandSet::Ufi => CbiStatus::UfiSense,
                CommandSet::Transparent | CommandSet::Atapi => CbiStatus::CommandStatus,
            };
            let mut scsi = ScsiDevice::new(
                Cbi::new(transport, interface.interface_number, status),
                interface.command_set,
            );
            scsi.set_serial(serial);
            run_device(scsi, endpoint, |scsi| {
                disconnected(&scsi.transport().transport().link)
            })
        }
        StorageProtocol::Uas(endpoints) => {
            log_hex_event(
                MSD_SETUP,
                Level::Info,
                "usb-msd: UAS pipes derived from descriptors",
                "cmd_sts_din_dout_hex",
                (u64::from(endpoints.command) << 24)
                    | (u64::from(endpoints.status) << 16)
                    | (u64::from(endpoints.data_in) << 8)
                    | u64::from(endpoints.data_out),
            );
            let pipes = UasUrbPipes {
                link,
                endpoints,
                exchange: exchange_of(0),
            };
            let mut scsi = ScsiDevice::new(Uas::new(pipes), interface.command_set);
            scsi.set_serial(serial);
            run_device(scsi, endpoint, |scsi| {
                disconnected(&scsi.transport().pipes().link)
            })
        }
    }
}

/// What every unit of the device shares: the serve wait-set (each joined
/// unit endpoint, token = unit number), the block of endpoint ids units bind
/// in, and the shared transport's fault domain.
struct Shared {
    set: u64,
    blk_block: u64,
    domain: FaultDomain,
    domain_owner: u32,
}

/// Bring every unit of the device online and serve block requests for the
/// life of the device: the one bring-up + serve body every wire transport
/// runs.
///
/// Each unit comes up on its own timers inside the serve loop, so one disk
/// spinning up never holds back its siblings, and a unit is published the
/// moment it is ready. `disconnected` observes the transport's vanished
/// endpoint (the HCD retracted the interface: the device was unplugged), so
/// the loop retracts the unit nodes and exits `0` for a clean reload on
/// re-plug.
fn run_device<T, F>(mut scsi: ScsiDevice<T>, urb_endpoint: u64, disconnected: F) -> i32
where
    T: ScsiTransport,
    F: Fn(&ScsiDevice<T>) -> bool,
{
    let Ok(lun_count) = scsi.lun_count() else {
        return end(DriverExit::BringupFailed, &[]);
    };
    let Some(blk_block) = blk_block_for(urb_endpoint) else {
        return end(DriverExit::NoService, &[]);
    };
    let Ok(set) = u64::try_from(tairix_rt::waitset_create()) else {
        return end(DriverExit::NoService, &[]);
    };
    let mut luns: [Lun; MAX_LUNS] = core::array::from_fn(|_| Lun {
        phase: Phase::Refused,
        channel: None,
    });
    let now_ns = tairix_rt::clock_get();
    for (number, lun) in (0..lun_count).zip(luns.iter_mut()) {
        lun.phase = arrive(&mut scsi, number, now_ns);
    }
    if luns.iter().all(|lun| matches!(lun.phase, Phase::Refused)) {
        log_hex_event(
            MSD_ERROR,
            Level::Error,
            "usb-msd: no logical unit could be brought up",
            "count_hex",
            u64::from(lun_count),
        );
        return end(DriverExit::BringupFailed, &[]);
    }
    // The shared BOT transport is the fault domain of this device's units: a
    // transport-wide reset hits every unit at once, so it is one recovery
    // episode across the device, not one per unit. Units come and go, so its
    // window is the most patient a USB unit can be given.
    let domain_owner = u32::try_from(urb_endpoint & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    let patience = BlkMedium::of_transport(BlkTransport::Usb)
        .class()
        .budget()
        .grace_ns;
    let mut shared = Shared {
        set,
        blk_block,
        domain: FaultDomain::new(domain_owner, patience),
        domain_owner,
    };
    serve(&mut scsi, &mut luns, &mut shared, &disconnected)
}

/// Meet unit `number` for the first time: a direct-access unit or an
/// optical drive starts coming up, anything else is skipped.
fn arrive<T: ScsiTransport>(scsi: &mut ScsiDevice<T>, number: u8, now_ns: u64) -> Phase {
    match scsi.inquiry(number) {
        Ok(inquiry) if inquiry.device_type == DEVICE_TYPE_DIRECT_ACCESS || inquiry.is_optical() => {
            arriving(scsi, number, inquiry, now_ns)
        }
        Ok(inquiry) => {
            log_hex_event(
                MSD_LUN_SKIPPED,
                Level::Info,
                "usb-msd: LUN skipped (neither a disk nor an optical drive)",
                "type_hex",
                u64::from(inquiry.device_type),
            );
            Phase::Refused
        }
        Err(err) => {
            log_hex_event(
                MSD_ERROR,
                Level::Warn,
                "usb-msd: LUN bring-up failed",
                "errno_hex",
                err as u64,
            );
            Phase::Refused
        }
    }
}

/// Serve the units until the device detaches (exit `0`) or the service path
/// fails closed.
fn serve<T, F>(
    scsi: &mut ScsiDevice<T>,
    luns: &mut [Lun; MAX_LUNS],
    shared: &mut Shared,
    disconnected: &F,
) -> i32
where
    T: ScsiTransport,
    F: Fn(&ScsiDevice<T>) -> bool,
{
    let mut settled = false;
    loop {
        let now_ns = tairix_rt::clock_get();
        for (number, lun) in (0u8..).zip(luns.iter_mut()) {
            if lun.due_ns().is_some_and(|due| due <= now_ns) {
                if let Err(code) = step(scsi, lun, number, shared, now_ns) {
                    retract_all(luns);
                    return code;
                }
            }
        }
        if disconnected(scsi) {
            return detach(luns);
        }
        // Everything present as the device came up has been published, or
        // found empty or refused, so a unit published from here on arrived
        // on a running machine.
        if !settled
            && !luns
                .iter()
                .any(|lun| matches!(lun.phase, Phase::Arriving { .. }))
        {
            settled = true;
            let _ = tairix_rt::hw_node_settle();
            log(
                &LogSink,
                &Event {
                    level: Level::Info,
                    id: MSD_READY,
                    message: "usb-msd: logical units brought up, serving block requests",
                    fields: &[],
                },
            );
        }
        expire_idle_grace_windows(luns, now_ns);
        let domain_before = shared.domain.state();
        note_domain_edge(
            domain_before,
            shared.domain.poll(now_ns),
            shared.domain_owner,
        );
        let timeout = wait_timeout(luns, &shared.domain, now_ns);
        let mut token = 0u64;
        let ret = tairix_rt::waitset_wait(shared.set, timeout, &mut token);
        if ret < 0 {
            // A timed-out wait is a unit's timer or a grace window coming
            // due, handled at the top of the loop. Any other error is fatal.
            if Errno::from_syscall(ret) == Errno::TimedOut {
                continue;
            }
            retract_all(luns);
            return end(DriverExit::NoService, &[]);
        }
        let Some((number, lun)) = u8::try_from(token)
            .ok()
            .and_then(|number| Some((number, luns.get_mut(usize::from(number))?)))
        else {
            continue;
        };
        answer(scsi, lun, number, shared, tairix_rt::clock_get());
        if disconnected(scsi) {
            return detach(luns);
        }
    }
}

/// The device is gone: retract every unit and exit cleanly, so a re-plug
/// re-enumerates and reloads this driver.
fn detach(luns: &[Lun]) -> i32 {
    log(
        &LogSink,
        &Event {
            level: Level::Info,
            id: MSD_DETACHED,
            message: "usb-msd: device detached, retracting LUN nodes and exiting",
            fields: &[],
        },
    );
    retract_all(luns);
    0
}

/// The relative timeout the serve loop parks for: the soonest of every
/// unit's own timer, every grace window and the shared transport's window,
/// or none.
fn wait_timeout(luns: &[Lun], domain: &FaultDomain, now_ns: u64) -> u64 {
    let units = luns
        .iter()
        .filter_map(Lun::due_ns)
        .map(|due| due.saturating_sub(now_ns))
        .min();
    let healths = luns.iter().filter_map(|lun| match &lun.phase {
        Phase::Serving(serve) => Some(&serve.health),
        _ => None,
    });
    [
        units,
        recovery_wait_timeout(healths, now_ns),
        fault_domain_wait_timeout(core::iter::once(domain), now_ns),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(NO_TIMEOUT_NS)
}

/// Run the test a unit is waiting on: START STOP UNIT when `start`, else
/// TEST UNIT READY. A broken exchange, whose reset recovery has already run,
/// reads as the unit still coming ready, which its ready budget bounds.
fn test<T: ScsiTransport>(scsi: &mut ScsiDevice<T>, number: u8, start: bool) -> Readiness {
    if !start {
        return scsi
            .test_unit_ready(number)
            .unwrap_or(Readiness::BecomingReady);
    }
    let answer = scsi.start_unit(number);
    log_hex_event(
        MSD_LUN_STARTED,
        Level::Info,
        "usb-msd: unit needing an initializing command sent START STOP UNIT",
        "lun_errno_hex",
        lun_errno(number, answer.err()),
    );
    answer.unwrap_or(Readiness::BecomingReady)
}

/// A unit number with the errno its last command answered, for one hex field.
fn lun_errno(number: u8, err: Option<Errno>) -> u64 {
    (u64::from(number) << 32) | err.map_or(0, |err| err as u64)
}

/// Advance unit `number`, whose timer has come due.
///
/// `Err` is the exit code the driver ends with: a service resource a ready
/// unit needs was refused.
fn step<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    lun: &mut Lun,
    number: u8,
    shared: &mut Shared,
    now_ns: u64,
) -> Result<(), i32> {
    let next = match &mut lun.phase {
        Phase::Arriving { inquiry, wait } => {
            let inquiry = *inquiry;
            let readiness = test(scsi, number, wait.owes_start());
            match wait.answer(readiness, now_ns) {
                None => None,
                Some(WaitEnd::Ready) => match bring_up(scsi, number, inquiry) {
                    Ok(state) => Some(Phase::Serving(publish(
                        number,
                        inquiry,
                        state,
                        &mut lun.channel,
                        shared,
                        now_ns,
                    )?)),
                    Err(err) => wait
                        .retry(NotReady::Unusable(err), now_ns)
                        .map(|why| given_up(number, inquiry, why, now_ns)),
                },
                Some(WaitEnd::NoMedium) => Some(empty(number, inquiry, now_ns)),
                // An arriving unit publishes nothing a change could stale.
                Some(WaitEnd::Changed) => Some(arriving(scsi, number, inquiry, now_ns)),
                Some(WaitEnd::GiveUp(why)) => Some(given_up(number, inquiry, why, now_ns)),
            }
        }
        Phase::Empty { inquiry, due_ns } => match test(scsi, number, false) {
            Readiness::NoMedium => {
                *due_ns = now_ns.saturating_add(MEDIA_POLL_NS);
                None
            }
            _ => Some(arriving(scsi, number, *inquiry, now_ns)),
        },
        Phase::Rejected { inquiry, due_ns } => match test(scsi, number, false) {
            Readiness::NoMedium => Some(empty(number, *inquiry, now_ns)),
            // A reset may have replaced the attention a change raised.
            Readiness::MediumChanged | Readiness::Attention => {
                Some(arriving(scsi, number, *inquiry, now_ns))
            }
            _ => {
                *due_ns = now_ns.saturating_add(MEDIA_POLL_NS);
                None
            }
        },
        Phase::Serving(serve) if serve.hold.is_none() => poll(scsi, serve, number, now_ns),
        Phase::Serving(serve) => {
            let Some(channel) = lun.channel.as_mut() else {
                return Ok(());
            };
            step_hold(scsi, serve, channel, number, shared, now_ns)
        }
        Phase::Refused => None,
    };
    if let Some(phase) = next {
        lun.phase = phase;
    }
    Ok(())
}

/// Ask a published unit whose medium can leave whether it has, at `now_ns`:
/// a medium gone or changed retracts its node, as a failed request would.
/// Answers the unit's next phase when it changes.
fn poll<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &mut LunServe,
    number: u8,
    now_ns: u64,
) -> Option<Phase> {
    let readiness = test(scsi, number, false);
    if matches!(readiness, Readiness::NoMedium | Readiness::MediumChanged) {
        return Some(medium_left(scsi, serve, number, readiness, now_ns));
    }
    // A spin-down, a reset, a refusal: the next request finds out what it
    // meant, through the unit's health.
    serve.poll_ns = Some(now_ns.saturating_add(MEDIA_POLL_NS));
    None
}

/// Publish unit `number`, brought up as `state`: bind its endpoint the first
/// time, take a fresh window, join the endpoint to the serve set, and emit
/// its node under a fresh binding.
///
/// `Err` is the exit code: the reserved range was squatted on or the kernel
/// refused the node, and the device fails closed.
fn publish(
    number: u8,
    inquiry: Inquiry,
    state: LunState,
    channel: &mut Option<Channel>,
    shared: &mut Shared,
    now_ns: u64,
) -> Result<LunServe, i32> {
    let no_service = || end(DriverExit::NoService, &[]);
    let window = Window::create().ok_or_else(no_service)?;
    let channel = if let Some(channel) = channel {
        // The last publication's window goes: its node has left the tree.
        channel.window = window;
        channel
    } else {
        let endpoint = bind_blk_endpoint(shared.blk_block, number).ok_or_else(no_service)?;
        channel.insert(Channel {
            endpoint,
            window,
            joined: false,
        })
    };
    if !join(shared.set, channel, number) {
        return Err(no_service());
    }
    let node_id = emit_lun_node(channel, state.report.medium).ok_or_else(no_service)?;
    log_hex_fields(
        MSD_LUN_READY,
        Level::Info,
        "usb-msd: LUN published as a storage node",
        &[
            ("blocks_hex", state.geometry.block_count),
            (
                "medium_hex",
                u64::from_le_bytes(BlkMedium::encode(Some(state.report.medium))),
            ),
        ],
    );
    let class = state.report.medium.class();
    Ok(LunServe {
        node_id,
        inquiry,
        publication: BlkPublication {
            read_only: state.write_protected,
            binding: fresh_binding(),
        },
        state,
        health: BlkHealth::new(class),
        ladder: RecoveryLadder::new(class),
        hold: None,
        poll_ns: inquiry
            .removable
            .then_some(now_ns.saturating_add(MEDIA_POLL_NS)),
    })
}

/// A unit starting to come up, tested at once.
fn arriving<T: ScsiTransport>(
    scsi: &ScsiDevice<T>,
    number: u8,
    inquiry: Inquiry,
    now_ns: u64,
) -> Phase {
    Phase::Arriving {
        inquiry,
        wait: ReadyWait::new(now_ns, scsi.budget(number).ready_ns),
    }
}

/// A unit given up on for `why`: a removable one waits for its medium to
/// leave or change, a fixed one is refused.
fn given_up(number: u8, inquiry: Inquiry, why: NotReady, now_ns: u64) -> Phase {
    give_up(number, why);
    if inquiry.removable {
        Phase::Rejected {
            inquiry,
            due_ns: now_ns.saturating_add(MEDIA_POLL_NS),
        }
    } else {
        Phase::Refused
    }
}

/// A unit found with no medium, tested for one being inserted.
fn empty(number: u8, inquiry: Inquiry, now_ns: u64) -> Phase {
    log_hex_event(
        MSD_LUN_EMPTY,
        Level::Info,
        "usb-msd: unit present with no medium",
        "lun_hex",
        u64::from(number),
    );
    Phase::Empty {
        inquiry,
        due_ns: now_ns.saturating_add(MEDIA_POLL_NS),
    }
}

/// Log why unit `number` was given up on.
fn give_up(number: u8, why: NotReady) {
    let reason = match why {
        NotReady::Budget => 1 << 24,
        NotReady::Intervention => 2 << 24,
        NotReady::Refused(sense) => {
            (3 << 24)
                | (u64::from(sense.key) << 16)
                | (u64::from(sense.asc) << 8)
                | u64::from(sense.ascq)
        }
        NotReady::Unusable(err) => (4 << 24) | err as u64,
    };
    log_hex_fields(
        MSD_LUN_NOT_READY,
        Level::Warn,
        "usb-msd: unit given up on",
        &[("lun_hex", u64::from(number)), ("reason_hex", reason)],
    );
}

/// Advance the request a published unit holds while it comes ready, at
/// `now_ns`. Answers the unit's next phase when it changes.
fn step_hold<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &mut LunServe,
    channel: &mut Channel,
    number: u8,
    shared: &mut Shared,
    now_ns: u64,
) -> Option<Phase> {
    let hold = serve.hold.as_mut()?;
    let readiness = test(scsi, number, hold.wait.owes_start());
    match hold.wait.answer(readiness, now_ns) {
        None => None,
        Some(WaitEnd::Changed) => {
            if let Some(hold) = serve.hold.take() {
                reply_stale(channel.endpoint, hold.ticket);
            }
            rejoin(shared.set, channel, number);
            Some(medium_left(
                scsi,
                serve,
                number,
                Readiness::MediumChanged,
                now_ns,
            ))
        }
        Some(WaitEnd::Ready) => serve_held(scsi, serve, channel, number, shared, now_ns),
        Some(WaitEnd::NoMedium) => {
            answer_held(serve, channel, BlkStatus::Offline, now_ns);
            rejoin(shared.set, channel, number);
            Some(medium_left(
                scsi,
                serve,
                number,
                Readiness::NoMedium,
                now_ns,
            ))
        }
        Some(WaitEnd::GiveUp(why)) => {
            give_up_held(serve, channel, number, shared, why, now_ns);
            None
        }
    }
}

/// Serve the request a unit held, now it has answered ready.
fn serve_held<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &mut LunServe,
    channel: &mut Channel,
    number: u8,
    shared: &mut Shared,
    now_ns: u64,
) -> Option<Phase> {
    let (ticket, request, len) = serve
        .hold
        .as_ref()
        .map(|hold| (hold.ticket, hold.request, hold.len))?;
    let mut reply = [0u8; BLK_COMPLETION_LEN];
    let bufs = ServeBuffers {
        request: &request[..len],
        window: channel.window.bytes(),
        reply: &mut reply,
    };
    match run_request(scsi, number, serve, bufs, shared, now_ns) {
        // Ready to a test, not to the command: still coming ready, within the
        // same budget.
        Answer::Hold => {
            let spent = serve
                .hold
                .as_mut()
                .and_then(|hold| hold.wait.retry(NotReady::Budget, now_ns));
            if let Some(why) = spent {
                give_up_held(serve, channel, number, shared, why, now_ns);
            }
            None
        }
        Answer::Reply(answered) => {
            serve.hold = None;
            let _ = tairix_rt::call_reply(channel.endpoint, ticket, &reply[..answered]);
            rejoin(shared.set, channel, number);
            after_reply(scsi, serve, number, shared, now_ns)
        }
    }
}

/// Give up on the request a unit held, for `why`: answer it through the
/// unit's health, and serve the calls queued behind it again.
fn give_up_held(
    serve: &mut LunServe,
    channel: &mut Channel,
    number: u8,
    shared: &Shared,
    why: NotReady,
    now_ns: u64,
) {
    give_up(number, why);
    let raw = match why {
        NotReady::Budget => BlkStatus::Timeout,
        NotReady::Intervention | NotReady::Refused(_) | NotReady::Unusable(_) => BlkStatus::Fatal,
    };
    answer_held(serve, channel, raw, now_ns);
    rejoin(shared.set, channel, number);
}

/// Answer call `ticket` on `endpoint` stale: the publication it was made for
/// is gone.
fn reply_stale(endpoint: u64, ticket: u64) {
    let mut reply = [0u8; BLK_COMPLETION_LEN];
    let len = encode_error_completion(&mut reply, Errno::Stale).unwrap_or(0);
    let _ = tairix_rt::call_reply(endpoint, ticket, &reply[..len]);
}

/// Answer the held request with `raw` folded through the unit's health, and
/// release it.
fn answer_held(serve: &mut LunServe, channel: &Channel, raw: BlkStatus, now_ns: u64) {
    let Some(hold) = serve.hold.take() else {
        return;
    };
    let before = serve.health.state();
    let status = serve.health.observe(raw, now_ns);
    let mut reply = [0u8; BLK_COMPLETION_LEN];
    let len = BlkCompletion::default()
        .encode_status(status, &mut reply)
        .unwrap_or(0);
    let _ = tairix_rt::call_reply(channel.endpoint, hold.ticket, &reply[..len]);
    note_health_edge(before, serve.health.state(), serve.node_id);
}

/// Answer one request a wake reported on unit `number`'s endpoint.
fn answer<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    lun: &mut Lun,
    number: u8,
    shared: &mut Shared,
    now_ns: u64,
) {
    let Some(channel) = lun.channel.as_mut() else {
        return;
    };
    let mut request = [0u8; BLK_REQUEST_LEN];
    let mut ticket = 0u64;
    // Non-blocking: this wait-set serves every unit's endpoint, and the
    // queued call the wake reported may have been cancelled by its poster's
    // exit — parking here would starve the other units.
    let Ok(len) = tairix_rt::call_recv_nonblock(channel.endpoint, &mut request, &mut ticket) else {
        return;
    };
    let mut reply = [0u8; BLK_COMPLETION_LEN];
    let Phase::Serving(serve) = &mut lun.phase else {
        // A request for a publication that is gone: the medium left.
        reply_stale(channel.endpoint, ticket);
        return;
    };
    let bufs = ServeBuffers {
        request: &request[..len],
        window: channel.window.bytes(),
        reply: &mut reply,
    };
    let next = match run_request(scsi, number, serve, bufs, shared, now_ns) {
        Answer::Hold => {
            hold(
                scsi,
                serve,
                channel,
                number,
                shared,
                (ticket, request, len),
                now_ns,
            );
            None
        }
        Answer::Reply(answered) => {
            let _ = tairix_rt::call_reply(channel.endpoint, ticket, &reply[..answered]);
            after_reply(scsi, serve, number, shared, now_ns)
        }
    };
    if let Some(phase) = next {
        lun.phase = phase;
    }
}

/// Hold `call` while unit `number` comes ready: its endpoint leaves the
/// serve set, so the calls queued behind it wait in the kernel rather than
/// waking the loop, and the unit is tested on its timer.
fn hold<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &mut LunServe,
    channel: &mut Channel,
    number: u8,
    shared: &Shared,
    call: (u64, [u8; BLK_REQUEST_LEN], usize),
    now_ns: u64,
) {
    let (ticket, request, len) = call;
    let start = scsi.take_readiness(number) == Some(Readiness::NeedsStart);
    if !leave(shared.set, channel, number) {
        // An endpoint that cannot leave the set would wake the loop for
        // every call queued behind the held one: answer it reissuably.
        let mut reply = [0u8; BLK_COMPLETION_LEN];
        let len = encode_error_completion(&mut reply, Errno::WouldBlock).unwrap_or(0);
        let _ = tairix_rt::call_reply(channel.endpoint, ticket, &reply[..len]);
        return;
    }
    log_hex_event(
        MSD_LUN_COMING_READY,
        Level::Info,
        "usb-msd: unit coming ready, its request held",
        "node_hex",
        u64::from(serve.node_id),
    );
    serve.hold = Some(Hold {
        ticket,
        request,
        len,
        wait: ReadyWait::refused(now_ns, scsi.budget(number).ready_ns, start),
    });
}

/// Serve one request through the shared engine, under the unit's health and
/// the device's fault domain, logging each health edge it moves.
fn run_request<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    number: u8,
    serve: &mut LunServe,
    bufs: ServeBuffers<'_>,
    shared: &mut Shared,
    now_ns: u64,
) -> Answer {
    let before_health = serve.health.state();
    let domain_before = shared.domain.state();
    let answer = {
        let mut block = LunBlock::new(scsi, number, serve.state);
        let mut recovery = LunRecovery {
            health: &mut serve.health,
            domain: &mut shared.domain,
        };
        serve_lun_with_domain(
            &mut block,
            serve.publication,
            bufs,
            &mut recovery,
            now_ns,
            // Consulted only on the recovery path, so a healthy transfer
            // never asks.
            ancestor_status,
        )
    };
    note_health_edge(before_health, serve.health.state(), serve.node_id);
    note_domain_edge(domain_before, shared.domain.state(), shared.domain_owner);
    answer
}

/// After a request was answered: escalate the recovery ladder when the unit
/// is recovering, and answer the unit's next phase if its medium left.
fn after_reply<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &mut LunServe,
    number: u8,
    shared: &mut Shared,
    now_ns: u64,
) -> Option<Phase> {
    if let Some(readiness @ (Readiness::NoMedium | Readiness::MediumChanged)) =
        scsi.take_readiness(number)
    {
        return Some(medium_left(scsi, serve, number, readiness, now_ns));
    }
    // An answered request showed the medium there.
    if let Some(due) = serve.poll_ns.as_mut() {
        *due = now_ns.saturating_add(MEDIA_POLL_NS);
    }
    // A unit that answered re-arms the ladder; a recovering one escalates —
    // a retry, then a transport reset — bounded, and only for a unit
    // already answered reissuably, so no other unit waits on it.
    if serve.ladder.next_action(serve.health.state()) == RecoveryAction::Reset {
        // The reset is the shared transport's, so the one recovery window
        // opens over the whole device first.
        let domain_before = shared.domain.state();
        shared.domain.quiesce(now_ns);
        note_domain_edge(domain_before, shared.domain.state(), shared.domain_owner);
        let reset = scsi.reset_transport();
        log_hex_event(
            MSD_RECOVERY_RESET,
            Level::Warn,
            "usb-msd: escalating a transport reset to recover a stalling LUN",
            "lun_errno_hex",
            lun_errno(number, reset.err()),
        );
    }
    None
}

/// Unit `number`'s medium left (or changed, `readiness`): retract its node,
/// revoking the grants consumers inherited through it, and wait for the next
/// medium, which is published afresh.
fn medium_left<T: ScsiTransport>(
    scsi: &mut ScsiDevice<T>,
    serve: &LunServe,
    number: u8,
    readiness: Readiness,
    now_ns: u64,
) -> Phase {
    retract(serve.node_id);
    log_hex_fields(
        MSD_LUN_MEDIUM_LEFT,
        Level::Info,
        "usb-msd: unit's medium left or changed, its node retracted",
        &[
            ("node_hex", u64::from(serve.node_id)),
            (
                "changed_hex",
                u64::from(readiness == Readiness::MediumChanged),
            ),
        ],
    );
    scsi.set_medium(number, BlkMedium::of_transport(BlkTransport::Usb));
    if readiness == Readiness::MediumChanged {
        arriving(scsi, number, serve.inquiry, now_ns)
    } else {
        empty(number, serve.inquiry, now_ns)
    }
}

/// Make unit `number`'s endpoint a member of the serve set; whether it is.
fn join(set: u64, channel: &mut Channel, number: u8) -> bool {
    if !channel.joined {
        channel.joined = tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Endpoint,
            channel.endpoint,
            u64::from(number),
        ) == 0;
    }
    channel.joined
}

/// Take unit `number`'s endpoint out of the serve set; whether it left.
fn leave(set: u64, channel: &mut Channel, number: u8) -> bool {
    if channel.joined {
        channel.joined = tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Del,
            WaitSourceKind::Endpoint,
            channel.endpoint,
            u64::from(number),
        ) != 0;
    }
    !channel.joined
}

/// Return a released unit's endpoint to the serve set. A refusal leaves its
/// queued calls unanswered until its consumers' deadlines, so it is logged.
fn rejoin(set: u64, channel: &mut Channel, number: u8) {
    if !join(set, channel, number) {
        log_hex_event(
            MSD_ERROR,
            Level::Error,
            "usb-msd: a released unit's endpoint could not rejoin the serve set",
            "lun_hex",
            u64::from(number),
        );
    }
}

tairix_rt::entry!(main);
