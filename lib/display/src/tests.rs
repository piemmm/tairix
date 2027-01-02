//! Host tests: the server engine against mock seams, and the client half
//! wired to a real [`DisplayServer`] through a loopback transport, so both
//! halves are proven against the one definition of the protocol.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::num::NonZeroU64;

use tairix_abi::display_ipc::{
    decode_buffer_reply, decode_configure_reply, decode_lent_reply, decode_mode_reply,
    decode_planes_reply, decode_present_reply, decode_stats_reply, ConfiguredFrames, DisplayEvent,
    DisplayRequest, GrantedBuffer, LayerList, LentFrames, Planes, PresentReply,
    DISPLAY_MAX_BUFFERS, DISPLAY_MAX_FRAMES,
};
use tairix_abi::driver::clock::ClockRate;
use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, AcceleratedDisplay, AllocatedBuffer, BufferId, CursorCaps, DamageList,
    DamageRect, Display, DisplayFormat, DisplayMemory, DisplayMode, DisplayPower, HardwareCursor,
    OutputMode, Presented, RefreshRate, Serviced, LENT_FRAMES,
};
use tairix_abi::ipc::IPC_MEMORY_RETRY_NS;
use tairix_abi::reply::decode_status_reply;
use tairix_abi::seat::{DisplayLease, ReleaseSurface};
use tairix_abi::time::MonotonicClock;
use tairix_abi::{CapabilityId, DriverError, Errno, ProcId, PROC_ID_LEN};
use tairix_geometry::{Rect, Region};

use crate::client::{
    BufferMapper, DisplayClient, DisplayTransport, MappedBuffer, OnScreen, RemoteDisplay,
};
use crate::driver_error_from_errno;
use crate::presenter::{Base, BaseFrame, Presenter};
use crate::server::{
    Delivery, DisplayServer, Latch, PeerFacts, DISPLAY_REPLY_MAX, PRESENT_LATCH_DEADLINE_NS,
};

/// 4×3 BGRA test mode, stride one scanline.
const MODE: DisplayMode = DisplayMode {
    width_px: 4,
    height_px: 3,
    stride_bytes: 16,
    format: DisplayFormat::Bgra8888,
};

/// Bytes one MODE frame occupies.
const FRAME_LEN: usize = 48;

/// A narrower mode the output moves to.
const NARROW: DisplayMode = DisplayMode {
    width_px: 2,
    height_px: 3,
    stride_bytes: 8,
    format: DisplayFormat::Bgra8888,
};

const SEAT: u64 = 0;
const TICKET: u64 = 7;
const PORT: u64 = 0x9047_0001;

/// The driver instance that grants the buffers.
const DRIVER: ProcId = ProcId::from_raw([0xD1; PROC_ID_LEN]);

/// What a grant handle adds to the region it names, so a test can tell the
/// two apart.
const GRANT_TAG: u64 = 0x1_0000;

const CAPS: AccelCaps = AccelCaps {
    max_layers: 3,
    max_width_px: 64,
    max_height_px: 64,
    per_layer_opacity: false,
    hw_scaling: false,
    band_free_blend: false,
};

const CURSOR: CursorCaps = CursorCaps {
    max_width_px: 8,
    max_height_px: 8,
};

/// Nanoseconds the rig's clock advances per reading.
const CLOCK_STEP_NS: u64 = 1_000;

/// A caller oracle scripted per test.
struct MockSeat {
    answer: Result<Option<NonZeroU64>, Errno>,
    holds: Result<bool, Errno>,
    owns_port: bool,
    asked: Vec<(u64, u64)>,
}

impl MockSeat {
    fn live(generation: u64) -> Self {
        Self {
            answer: Ok(NonZeroU64::new(generation)),
            holds: Ok(false),
            owns_port: true,
            asked: Vec::new(),
        }
    }
}

impl PeerFacts for MockSeat {
    fn standing(&mut self, ticket: u64, seat_id: u64) -> Result<Option<NonZeroU64>, Errno> {
        self.asked.push((ticket, seat_id));
        self.answer
    }

    fn holds_capability(&mut self, _ticket: u64, cap: CapabilityId) -> Result<bool, Errno> {
        assert_eq!(cap, CapabilityId::SYSINFO_HW);
        self.holds
    }

    fn owns_port(&mut self, _ticket: u64, port: u64) -> bool {
        self.owns_port && port == PORT
    }
}

/// The kernel's grants and posts, recorded.
#[derive(Default)]
struct MockDelivery {
    grants: Vec<(u64, u64)>,
    refuse_grant: Option<Errno>,
    /// The grants minted before the first [refused](Self::refuse_grant).
    spared: usize,
    posts: Vec<(u64, DisplayEvent)>,
    refuse_post: Option<Errno>,
    /// The driver instance answering, where [`DRIVER`] is it no more.
    replaced_by: Option<ProcId>,
}

impl Delivery for MockDelivery {
    fn grant(&mut self, region: u64, ticket: u64) -> Result<u64, Errno> {
        if let Some(err) = self.refuse_grant {
            self.spared = self.spared.checked_sub(1).ok_or(err)?;
        }
        self.grants.push((region, ticket));
        Ok(region + GRANT_TAG)
    }

    fn grantor(&self) -> ProcId {
        self.replaced_by.unwrap_or(DRIVER)
    }

    fn post(&mut self, port: u64, event: &DisplayEvent) -> Result<(), Errno> {
        if let Some(err) = self.refuse_post {
            return Err(err);
        }
        self.posts.push((port, *event));
        Ok(())
    }
}

/// A clock a test advances by hand; every reading also advances one step,
/// so bracketing a present costs exactly one step.
#[derive(Clone)]
struct StepClock {
    now: Rc<RefCell<u64>>,
}

impl StepClock {
    fn new() -> Self {
        Self {
            now: Rc::new(RefCell::new(0)),
        }
    }

    fn advance(&self, ns: u64) {
        *self.now.borrow_mut() += ns;
    }

    /// The next reading, without taking it.
    fn peek(&self) -> u64 {
        *self.now.borrow()
    }
}

impl MonotonicClock for StepClock {
    fn now_ns(&self) -> u64 {
        let mut now = self.now.borrow_mut();
        let reading = *now;
        *now = reading.saturating_add(CLOCK_STEP_NS);
        reading
    }
}

/// One buffer the mock driver allocated.
#[derive(Copy, Clone, Debug)]
struct MockBuffer {
    id: BufferId,
    width_px: u32,
    height_px: u32,
}

/// A display driver double: it allocates ids, shows what it is told, and
/// says what it was asked.
struct MockDisplay {
    output: Option<DisplayMode>,
    refresh: Option<RefreshRate>,
    frame_count: u32,
    /// Presents answer `Queued` rather than `Shown`.
    queues: bool,
    next: u32,
    live: Vec<MockBuffer>,
    /// Buffers allocated beyond which a further allocation is refused.
    room: usize,
    shown: Vec<(BufferId, Vec<DamageRect>)>,
    layers: Vec<Vec<AccelLayer>>,
    freed: Vec<BufferId>,
    released: Vec<ReleaseSurface>,
    powered: Vec<DisplayPower>,
    power_refusal: Option<DriverError>,
    present_refusal: Option<DriverError>,
    accel: Option<AccelCaps>,
    /// What its compositor answers when asked to lend frames: their stride, or a
    /// refusal; `None` for one that lends none.
    lends: Option<Result<u32, DriverError>>,
    cursor: Option<CursorCaps>,
    cursor_ops: Vec<CursorOp>,
    memory: DisplayMemory,
    /// Queued presents the server gave up on.
    abandoned: usize,
    /// The busy time the device's own compositor accounts, where it does.
    engine_busy_ns: Option<u64>,
    /// The clock that compositor runs at, where the driver knows it.
    engine_clock: Option<ClockRate>,
    /// Serving a request can take its event sources' wakes.
    takes_wakes: bool,
    /// What had been shown, lit and abandoned at each service of its event
    /// sources.
    serviced: Vec<(usize, usize, usize)>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum CursorOp {
    Set(BufferId, u32, u32),
    Move(i32, i32),
    Hide,
}

impl MockDisplay {
    fn new() -> Self {
        Self {
            output: Some(MODE),
            refresh: None,
            frame_count: 2,
            queues: false,
            next: 1,
            live: Vec::new(),
            room: usize::MAX,
            shown: Vec::new(),
            layers: Vec::new(),
            freed: Vec::new(),
            released: Vec::new(),
            powered: Vec::new(),
            power_refusal: None,
            present_refusal: None,
            accel: None,
            lends: None,
            cursor: None,
            cursor_ops: Vec::new(),
            memory: DisplayMemory::NONE,
            abandoned: 0,
            engine_busy_ns: None,
            engine_clock: None,
            takes_wakes: false,
            serviced: Vec::new(),
        }
    }

    fn buffer(&self, id: BufferId) -> Option<MockBuffer> {
        self.live.iter().copied().find(|buffer| buffer.id == id)
    }

    fn outcome(&self) -> Presented {
        if self.queues {
            Presented::Queued
        } else {
            Presented::Shown
        }
    }
}

impl Display for MockDisplay {
    fn output(&self) -> Option<DisplayMode> {
        self.output
    }

    fn refresh(&self) -> Option<RefreshRate> {
        self.refresh
    }

    fn abandon_queued(&mut self) {
        self.abandoned += 1;
    }

    fn service_events(&mut self) -> Result<Serviced, DriverError> {
        self.serviced
            .push((self.shown.len(), self.powered.len(), self.abandoned));
        Ok(Serviced::default())
    }

    fn requests_take_wakes(&self) -> bool {
        self.takes_wakes
    }

    fn memory(&self) -> DisplayMemory {
        self.memory
    }

    fn engine_busy_ns(&mut self) -> Option<u64> {
        self.engine_busy_ns
    }

    fn engine_clock(&mut self) -> Option<ClockRate> {
        self.engine_clock
    }

    fn frame_count(&self) -> u32 {
        self.frame_count
    }

    fn alloc_buffer(
        &mut self,
        width_px: u32,
        height_px: u32,
    ) -> Result<AllocatedBuffer, DriverError> {
        if self.live.len() >= self.room {
            return Err(DriverError::NoSpace);
        }
        let id = BufferId::new(self.next).ok_or(DriverError::NoSpace)?;
        self.next += 1;
        self.live.push(MockBuffer {
            id,
            width_px,
            height_px,
        });
        Ok(AllocatedBuffer {
            id,
            region: u64::from(id.get()) * 0x10,
            stride_bytes: width_px * 4,
        })
    }

    fn free_buffer(&mut self, id: BufferId) -> Result<(), DriverError> {
        let at = self
            .live
            .iter()
            .position(|buffer| buffer.id == id)
            .ok_or(DriverError::NotFound)?;
        self.live.remove(at);
        self.freed.push(id);
        Ok(())
    }

    fn present(&mut self, id: BufferId, damage: &[DamageRect]) -> Result<Presented, DriverError> {
        let mode = self.output.ok_or(DriverError::Stale)?;
        DamageRect::validate_list(damage, &mode)?;
        self.buffer(id).ok_or(DriverError::NotFound)?;
        if let Some(refusal) = self.present_refusal {
            return Err(refusal);
        }
        self.shown.push((id, damage.to_vec()));
        Ok(self.outcome())
    }

    fn released(&mut self, surface: ReleaseSurface) {
        self.released.push(surface);
    }

    fn set_power(&mut self, power: DisplayPower) -> Result<(), DriverError> {
        if let Some(refusal) = self.power_refusal {
            return Err(refusal);
        }
        self.powered.push(power);
        Ok(())
    }

    fn as_accelerated(&mut self) -> Option<&mut dyn AcceleratedDisplay> {
        if self.accel.is_some() {
            Some(self)
        } else {
            None
        }
    }

    fn hardware_cursor(&mut self) -> Option<&mut dyn HardwareCursor> {
        if self.cursor.is_some() {
            Some(self)
        } else {
            None
        }
    }
}

impl AcceleratedDisplay for MockDisplay {
    fn accel_caps(&self) -> AccelCaps {
        self.accel.unwrap_or(CAPS)
    }

    fn present_layers(&mut self, layers: &[AccelLayer]) -> Result<Presented, DriverError> {
        self.layers.push(layers.to_vec());
        Ok(self.outcome())
    }

    fn lends(&self) -> bool {
        self.lends.is_some()
    }

    fn lend_frames(&mut self) -> Result<[AllocatedBuffer; LENT_FRAMES], DriverError> {
        let stride_bytes = self.lends.ok_or(DriverError::Unsupported)??;
        let (width, height) = (MODE.width_px, MODE.height_px);
        let mut lent = [self.alloc_buffer(width, height)?; LENT_FRAMES];
        for slot in &mut lent[1..] {
            *slot = self.alloc_buffer(width, height)?;
        }
        Ok(lent.map(|buffer| AllocatedBuffer {
            stride_bytes,
            ..buffer
        }))
    }
}

impl HardwareCursor for MockDisplay {
    fn cursor_caps(&self) -> CursorCaps {
        self.cursor.unwrap_or(CURSOR)
    }

    fn set_cursor(&mut self, id: BufferId, hot_x: u32, hot_y: u32) -> Result<(), DriverError> {
        self.cursor_ops.push(CursorOp::Set(id, hot_x, hot_y));
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> Result<(), DriverError> {
        self.cursor_ops.push(CursorOp::Move(x, y));
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), DriverError> {
        self.cursor_ops.push(CursorOp::Hide);
        Ok(())
    }
}

/// A server rig: the engine, the driver double, the caller oracle and the
/// kernel's deliveries.
struct Rig {
    server: DisplayServer<StepClock>,
    clock: StepClock,
    display: MockDisplay,
    seat: MockSeat,
    delivery: MockDelivery,
    memory: Rc<RefCell<Memory>>,
}

/// What the display's device reads of each buffer granted, by its grant, and every
/// run of bytes settled there: the grant, where, and how many.
#[derive(Default)]
struct Memory {
    buffers: BTreeMap<u64, Vec<u8>>,
    settled: Vec<(u64, usize, usize)>,
}

impl Rig {
    fn new() -> Self {
        let clock = StepClock::new();
        Self {
            server: DisplayServer::new(clock.clone()),
            clock,
            display: MockDisplay::new(),
            seat: MockSeat::live(1),
            delivery: MockDelivery::default(),
            memory: Rc::default(),
        }
    }

    /// The runs settled since last asked: where in its buffer each is, and its bytes.
    fn take_settled(&self) -> Vec<(usize, usize)> {
        let settled = core::mem::take(&mut self.memory.borrow_mut().settled);
        settled.into_iter().map(|(_, at, len)| (at, len)).collect()
    }

    /// What the device reads of buffer `id`.
    fn read_by_device(&self, id: BufferId) -> Vec<u8> {
        let grant = u64::from(id.get()) * 0x10 + GRANT_TAG;
        self.memory.borrow().buffers[&grant].clone()
    }

    fn serve(&mut self, request: &DisplayRequest) -> Vec<u8> {
        let mut reply = [0u8; DISPLAY_REPLY_MAX];
        let len = self.server.serve(
            &mut self.display,
            &mut self.seat,
            &mut self.delivery,
            TICKET,
            &request.to_le_bytes(),
            &mut reply,
        );
        reply[..len].to_vec()
    }

    fn status(&mut self, request: &DisplayRequest) -> Result<(), Errno> {
        decode_status_reply(&self.serve(request))
    }

    fn query(&mut self) -> Result<Option<OutputMode>, Errno> {
        decode_mode_reply(&self.serve(&DisplayRequest::Query { seat_id: SEAT }))
    }

    fn configure_for(&mut self, mode: DisplayMode) -> Result<ConfiguredFrames, Errno> {
        decode_configure_reply(&self.serve(&DisplayRequest::Configure {
            seat_id: SEAT,
            width_px: mode.width_px,
            height_px: mode.height_px,
            format: mode.format,
            events_port: PORT,
        }))
    }

    fn configure(&mut self) -> Result<ConfiguredFrames, Errno> {
        self.configure_for(MODE)
    }

    fn frames(&mut self) -> Vec<BufferId> {
        self.configure()
            .expect("configured")
            .frames()
            .map(|frame| frame.buffer)
            .collect()
    }

    fn present(&mut self, buffer: BufferId, damage: &[DamageRect]) -> Result<PresentReply, Errno> {
        decode_present_reply(&self.serve(&DisplayRequest::Present {
            seat_id: SEAT,
            buffer,
            damage: DamageList::new(damage)?,
        }))
    }

    fn present_layers(&mut self, layers: &[AccelLayer]) -> Result<PresentReply, Errno> {
        decode_present_reply(&self.serve(&DisplayRequest::PresentLayers {
            seat_id: SEAT,
            layers: LayerList::new(layers)?,
        }))
    }

    fn alloc(&mut self, width_px: u32, height_px: u32) -> Result<GrantedBuffer, Errno> {
        decode_buffer_reply(&self.serve(&DisplayRequest::AllocBuffer {
            seat_id: SEAT,
            width_px,
            height_px,
        }))
    }

    fn lend(&mut self) -> Result<LentFrames, Errno> {
        decode_lent_reply(&self.serve(&DisplayRequest::LendFrames { seat_id: SEAT }))
    }

    fn free(&mut self, buffer: BufferId) -> Result<(), Errno> {
        self.status(&DisplayRequest::FreeBuffer {
            seat_id: SEAT,
            buffer,
        })
    }

    fn planes(&mut self) -> Result<Planes, Errno> {
        decode_planes_reply(&self.serve(&DisplayRequest::QueryPlanes { seat_id: SEAT }))
    }

    fn set_power(&mut self, power: DisplayPower) -> Result<(), Errno> {
        self.status(&DisplayRequest::SetPower {
            seat_id: SEAT,
            power,
        })
    }

    fn latch(&mut self) -> Latch {
        self.server
            .serviced(Serviced { latched: true }, &mut self.delivery)
    }

    fn redeliver(&mut self) -> Latch {
        self.server.redeliver(&mut self.delivery)
    }

    fn lease_moved(&mut self, lease: DisplayLease) {
        self.server.lease_moved(&mut self.display, lease);
    }
}

fn full() -> DamageRect {
    DamageRect::full(&MODE)
}

fn rect(x: u32, y: u32, width_px: u32, height_px: u32) -> DamageRect {
    DamageRect {
        x,
        y,
        width_px,
        height_px,
    }
}

fn layer(buffer: BufferId, width_px: u32, height_px: u32) -> AccelLayer {
    AccelLayer {
        buffer,
        src: rect(0, 0, width_px, height_px),
        dst_x: 0,
        dst_y: 0,
        dst_width_px: width_px,
        dst_height_px: height_px,
        opacity: u8::MAX,
        opaque: false,
    }
}

#[test]
fn query_returns_the_mode_to_the_live_owner_only() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.query(),
        Ok(Some(OutputMode {
            mode: MODE,
            refresh: None
        }))
    );
    assert_eq!(rig.seat.asked, vec![(TICKET, SEAT)]);
    for refused in [Errno::SeatNotOwner, Errno::SeatRevoked, Errno::NotFound] {
        rig.seat.answer = Err(refused);
        assert_eq!(rig.query(), Err(refused));
    }
}

/// A party the seat is given to and has yet to take is told what its display
/// runs and is refused everything else, the driver never asked.
#[test]
fn a_party_waiting_for_its_seat_learns_its_screen_and_nothing_more() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.cursor = Some(CURSOR);
    rig.seat.answer = Ok(None);
    assert_eq!(
        rig.query(),
        Ok(Some(OutputMode {
            mode: MODE,
            refresh: None
        }))
    );
    let refused = Some(Errno::SeatNotOwner);
    let buffer = BufferId::new(1).expect("an id");
    assert_eq!(rig.configure().err(), refused);
    assert_eq!(rig.planes().err(), refused);
    assert_eq!(rig.alloc(2, 2).err(), refused);
    assert_eq!(rig.lend().err(), refused);
    assert_eq!(rig.free(buffer).err(), refused);
    assert_eq!(rig.present(buffer, &[full()]).err(), refused);
    assert_eq!(rig.present_layers(&[layer(buffer, 1, 1)]).err(), refused);
    assert_eq!(rig.set_power(DisplayPower::Off).err(), refused);
    for request in [
        DisplayRequest::SetCursor {
            seat_id: SEAT,
            buffer,
            hot_x: 0,
            hot_y: 0,
        },
        DisplayRequest::MoveCursor {
            seat_id: SEAT,
            x: 0,
            y: 0,
        },
        DisplayRequest::HideCursor { seat_id: SEAT },
    ] {
        assert_eq!(rig.status(&request).err(), refused, "{request:?}");
    }
    assert!(!rig.server.is_configured());
    assert!(rig.display.live.is_empty() && rig.display.powered.is_empty());
    assert!(rig.display.cursor_ops.is_empty() && rig.delivery.grants.is_empty());
}

#[test]
fn a_query_carries_the_rate_the_device_states_and_none_without_an_output() {
    let mut rig = Rig::new();
    let rate = RefreshRate::from_mhz(144_000);
    rig.display.refresh = rate;
    assert_eq!(
        rig.query(),
        Ok(Some(OutputMode {
            mode: MODE,
            refresh: rate
        }))
    );
    rig.display.output = None;
    assert_eq!(rig.query(), Ok(None), "a rate without an output is nothing");
}

#[test]
fn a_device_read_is_gated_on_hardware_authority_not_on_a_lease() {
    let mut rig = Rig::new();
    rig.seat.answer = Err(Errno::SeatNotOwner);
    rig.display.accel = Some(CAPS);
    rig.display.cursor = Some(CURSOR);
    rig.display.memory = DisplayMemory {
        resident_bytes: 4096,
        total_bytes: 1 << 20,
    };
    let stats = |rig: &mut Rig| decode_stats_reply(&rig.serve(&DisplayRequest::QueryStats));
    assert_eq!(stats(&mut rig).err(), Some(Errno::PermissionDenied));
    rig.seat.holds = Err(Errno::NotFound);
    assert_eq!(stats(&mut rig).err(), Some(Errno::NotFound));
    rig.seat.holds = Ok(true);
    let read = stats(&mut rig).expect("the device read");
    assert!(rig.seat.asked.is_empty(), "no lease was asked about");
    assert_eq!(read.device.accel, Some(CAPS));
    assert_eq!(read.device.cursor, Some(CURSOR));
    assert_eq!(read.device.mem_total_bytes, 1 << 20);
    assert_eq!(read.mode, Some(MODE));
    assert_eq!((read.busy_ns, read.idle_ns, read.seat_id), (0, 0, 0));
}

#[test]
fn device_busy_time_counts_only_the_drivers_own_present() {
    let mut rig = Rig::new();
    rig.seat.holds = Ok(true);
    let frames = rig.frames();
    assert_eq!(
        rig.present(frames[0], &[full()]).map(|r| r.presented),
        Ok(Presented::Shown)
    );
    rig.clock.advance(50_000);
    let read = decode_stats_reply(&rig.serve(&DisplayRequest::QueryStats)).expect("read");
    assert_eq!(read.busy_ns, CLOCK_STEP_NS, "one bracketed present");
    assert!(!read.engine_load);
    assert_eq!(read.clock, None, "none its driver knows");
    assert_eq!(read.seat_id, SEAT);
    assert!(
        read.idle_ns >= 50_000,
        "the window partitions into busy and idle"
    );
}

#[test]
fn a_device_accounting_its_compositors_load_reports_that_as_its_busy_time() {
    let mut rig = Rig::new();
    rig.seat.holds = Ok(true);
    // Accounted since the driver opened, before anything was presented: the
    // window opens at the first present, and the load is counted from there.
    rig.display.engine_busy_ns = Some(5_000);
    let frames = rig.frames();
    assert_eq!(
        rig.present(frames[0], &[full()]).map(|r| r.presented),
        Ok(Presented::Shown)
    );
    rig.clock.advance(50_000);
    rig.display.engine_busy_ns = Some(25_000);
    let clock = ClockRate {
        hz: 200_000_000,
        max_hz: 500_000_000,
    };
    rig.display.engine_clock = Some(clock);
    let read = decode_stats_reply(&rig.serve(&DisplayRequest::QueryStats)).expect("read");
    assert!(read.engine_load);
    assert_eq!(read.clock, Some(clock), "the clock that load is a share of");
    assert_eq!(
        read.busy_ns, 20_000,
        "the compositor's load, not the present's time"
    );
    assert!(
        read.idle_ns < 50_000 && read.busy_ns + read.idle_ns >= 50_000,
        "the window partitions into that load and idle: {} + {}",
        read.busy_ns,
        read.idle_ns
    );
}

#[test]
fn a_malformed_request_is_refused_before_the_seat_is_asked() {
    let mut rig = Rig::new();
    let mut reply = [0u8; DISPLAY_REPLY_MAX];
    let len = rig.server.serve(
        &mut rig.display,
        &mut rig.seat,
        &mut rig.delivery,
        TICKET,
        &[0u8; 8],
        &mut reply,
    );
    assert_eq!(
        decode_status_reply(&reply[..len]),
        Err(Errno::BufferTooSmall)
    );
    assert!(rig.seat.asked.is_empty());
}

#[test]
fn configure_allocates_the_drivers_frames_and_grants_each_to_the_caller() {
    let mut rig = Rig::new();
    rig.display.frame_count = 3;
    let configured = rig.configure().expect("configured");
    assert_eq!(configured.grantor, DRIVER);
    assert_eq!(configured.stride_bytes, MODE.stride_bytes);
    let frames: Vec<_> = configured.frames().collect();
    assert_eq!(frames.len(), 3);
    for (frame, &(region, ticket)) in frames.iter().zip(&rig.delivery.grants) {
        assert_eq!(ticket, TICKET, "granted to the caller in service");
        assert_eq!(frame.grant, region + GRANT_TAG);
    }
    assert!(rig
        .display
        .live
        .iter()
        .all(|b| (b.width_px, b.height_px) == (4, 3)));
    assert!(rig.server.is_configured());
}

#[test]
fn configure_refuses_another_mode_no_output_and_a_port_the_caller_does_not_own() {
    let mut rig = Rig::new();
    assert_eq!(rig.configure_for(NARROW).err(), Some(Errno::Stale));
    rig.display.output = None;
    assert_eq!(rig.configure().err(), Some(Errno::Stale));
    rig.display.output = Some(MODE);
    rig.seat.owns_port = false;
    assert_eq!(rig.configure().err(), Some(Errno::PermissionDenied));
    assert!(rig.display.live.is_empty(), "nothing was allocated");
    assert!(!rig.server.is_configured());
}

#[test]
fn a_configure_that_cannot_finish_frees_what_it_allocated() {
    let mut rig = Rig::new();
    rig.delivery.refuse_grant = Some(Errno::OutOfMemory);
    assert_eq!(rig.configure().err(), Some(Errno::OutOfMemory));
    assert!(rig.display.live.is_empty());
    rig.delivery.refuse_grant = None;
    rig.display.room = 1;
    assert_eq!(rig.configure().err(), Some(Errno::NoSpace));
    assert!(rig.display.live.is_empty());
    rig.display.frame_count = DISPLAY_MAX_FRAMES + 1;
    rig.display.room = usize::MAX;
    assert_eq!(rig.configure().err(), Some(Errno::DeviceFault));
    assert!(!rig.server.is_configured());
}

#[test]
fn a_present_shows_only_a_frame_of_the_live_configuration() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    let extra = rig.alloc(2, 2).expect("an extra buffer").grant.buffer;
    assert_eq!(rig.present(extra, &[full()]).err(), Some(Errno::NotFound));
    let stranger = BufferId::new(99).expect("an id");
    assert_eq!(
        rig.present(stranger, &[full()]).err(),
        Some(Errno::NotFound)
    );
    assert_eq!(
        rig.present(frames[1], &[rect(3, 0, 2, 1)]).err(),
        Some(Errno::LengthOutOfRange),
        "damage outside the mode"
    );
    let before = rig.clock.peek();
    let reply = rig.present(frames[1], &[rect(1, 1, 2, 1)]).expect("shown");
    assert_eq!((reply.presented, reply.seq), (Presented::Shown, 1));
    assert!(
        (before..rig.clock.peek()).contains(&reply.at_ns),
        "a shown present is timed within its call"
    );
    assert_eq!(rig.display.shown, vec![(frames[1], vec![rect(1, 1, 2, 1)])]);
    assert_eq!(rig.present(frames[0], &[full()]).map(|r| r.seq), Ok(2));
}

#[test]
fn frames_go_stale_while_the_output_runs_another_mode_and_serve_again_after() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    rig.display.output = Some(NARROW);
    assert_eq!(
        rig.present(frames[0], &[rect(0, 0, 1, 1)]).err(),
        Some(Errno::Stale)
    );
    rig.display.output = Some(MODE);
    assert!(
        rig.present(frames[0], &[full()]).is_ok(),
        "the configuration stood"
    );
}

#[test]
fn frames_are_bound_to_the_lease_that_configured_them() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    rig.seat.answer = Ok(NonZeroU64::new(2));
    assert_eq!(
        rig.present(frames[0], &[full()]).err(),
        Some(Errno::NotFound)
    );
    rig.seat.answer = Err(Errno::SeatRevoked);
    assert_eq!(
        rig.present(frames[0], &[full()]).err(),
        Some(Errno::SeatRevoked)
    );
    rig.seat.answer = Err(Errno::SeatNotOwner);
    assert_eq!(rig.alloc(2, 2).err(), Some(Errno::SeatNotOwner));
    rig.seat.answer = Ok(NonZeroU64::new(1));
    assert!(
        rig.present(frames[0], &[full()]).is_ok(),
        "refusing a stranger left the owner presenting"
    );
}

#[test]
fn a_queued_present_holds_the_next_until_its_latch_is_posted() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    let first = rig.present(frames[0], &[full()]).expect("queued");
    assert_eq!(first.presented, Presented::Queued);
    assert_eq!(
        rig.present(frames[1], &[full()]).err(),
        Some(Errno::WouldBlock),
        "the frame it replaces is still being read"
    );
    assert!(rig.server.deadline_ns().is_some());
    assert_eq!(
        rig.server.serviced(Serviced::default(), &mut rig.delivery),
        Latch::Idle
    );
    let at_ns = rig.clock.peek();
    assert_eq!(rig.latch(), Latch::Posted);
    assert_eq!(
        rig.delivery.posts,
        vec![(
            PORT,
            DisplayEvent::Presented {
                seq: first.seq,
                at_ns
            }
        )],
        "timed when the latch was taken from the device"
    );
    assert_eq!(rig.server.deadline_ns(), None);
    assert!(rig.present(frames[1], &[full()]).is_ok());
}

#[test]
fn a_present_that_never_latches_is_released_at_its_deadline() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    let queued = rig.present(frames[0], &[full()]).expect("queued");
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Idle,
        "not yet due"
    );
    assert_eq!(rig.display.abandoned, 0);
    rig.clock.advance(PRESENT_LATCH_DEADLINE_NS);
    let due = rig.clock.peek();
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Overdue
    );
    assert_eq!(
        rig.display.abandoned, 1,
        "the display stops waiting on it too, so the next present is not refused"
    );
    let [(port, DisplayEvent::Presented { seq, at_ns })] = rig.delivery.posts[..] else {
        panic!("one latch posted: {:?}", rig.delivery.posts);
    };
    assert_eq!((port, seq), (PORT, queued.seq));
    assert!(
        (due..rig.clock.peek()).contains(&at_ns),
        "timed when it was abandoned"
    );
    assert_eq!(rig.latch(), Latch::Idle, "nothing is queued any more");
}

#[test]
fn a_latch_its_port_refuses_still_releases_the_presenter() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    assert!(rig.present(frames[0], &[full()]).is_ok());
    rig.delivery.refuse_post = Some(Errno::NoSpace);
    assert_eq!(rig.latch(), Latch::Undelivered(Errno::NoSpace));
    assert!(rig.present(frames[1], &[full()]).is_ok());
}

/// A latch the kernel had no memory for arms no room member, which would
/// report room at once for a post refused again, and is posted once its
/// retry falls due. Regression: it was recorded undelivered and dropped.
#[test]
fn a_latch_the_kernel_had_no_memory_for_is_posted_once_its_retry_falls_due() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    let queued = rig.present(frames[0], &[full()]).expect("queued");
    rig.delivery.refuse_post = Some(Errno::OutOfMemory);
    let at_ns = rig.clock.peek();
    assert_eq!(rig.latch(), Latch::Owed);
    assert_eq!(rig.server.room_port(), None);
    assert!(rig.server.deadline_ns().is_some(), "the retry is timed");
    rig.delivery.refuse_post = None;
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Idle,
        "not yet due"
    );
    assert!(rig.delivery.posts.is_empty());
    rig.clock.advance(IPC_MEMORY_RETRY_NS);
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Posted
    );
    assert_eq!(
        rig.delivery.posts,
        vec![(
            PORT,
            DisplayEvent::Presented {
                seq: queued.seq,
                at_ns
            }
        )],
        "posted late, timed when it latched"
    );
    assert_eq!(rig.server.deadline_ns(), None);
    assert_eq!(rig.display.abandoned, 0, "it had latched");
}

/// A latch refused for good is given up once, never posted again, and
/// counted, the count recorded each time it doubles.
#[test]
fn a_latch_refused_for_good_is_given_up_once_and_counted() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    rig.delivery.refuse_post = Some(Errno::NoSpace);
    let mut totals = Vec::new();
    for present in 0..4 {
        assert!(rig.present(frames[present % 2], &[full()]).is_ok());
        assert_eq!(rig.latch(), Latch::Undelivered(Errno::NoSpace));
        assert_eq!(rig.server.room_port(), None);
        assert_eq!(rig.server.deadline_ns(), None, "nothing is owed");
        if let Some((total, refusal)) = rig.server.undelivered_to_report() {
            assert_eq!(refusal, Errno::NoSpace);
            totals.push(total);
        }
    }
    assert_eq!(rig.redeliver(), Latch::Idle, "nor offered again");
    assert!(rig.delivery.posts.is_empty());
    assert_eq!(totals, [1, 2, 4], "a record each time the count doubles");
}

/// A latch to a port gone with its presenter is dropped: nobody waits on it,
/// so nothing is owed, posted again or recorded. Regression: it was recorded
/// as a latch the presenter could not be told.
#[test]
fn a_latch_to_a_port_gone_with_its_presenter_is_dropped_unrecorded() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    assert!(rig.present(frames[0], &[full()]).is_ok());
    rig.delivery.refuse_post = Some(Errno::NotFound);
    assert_eq!(rig.latch(), Latch::Gone);
    assert_eq!(rig.server.room_port(), None);
    assert_eq!(rig.server.deadline_ns(), None);
    assert_eq!(rig.server.undelivered_to_report(), None);
    assert_eq!(rig.redeliver(), Latch::Idle);
}

/// At most one latch is owed: a later one answers for every present before
/// it, so it takes the place of one still owed.
#[test]
fn a_later_latch_takes_the_place_of_one_still_owed() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    assert!(rig.present(frames[0], &[full()]).is_ok());
    rig.delivery.refuse_post = Some(Errno::WouldBlock);
    assert_eq!(rig.latch(), Latch::Owed);
    let later = rig.present(frames[1], &[full()]).expect("queued");
    let at_ns = rig.clock.peek();
    assert_eq!(rig.latch(), Latch::Owed);
    rig.delivery.refuse_post = None;
    assert_eq!(rig.redeliver(), Latch::Posted);
    assert_eq!(
        rig.delivery.posts,
        vec![(
            PORT,
            DisplayEvent::Presented {
                seq: later.seq,
                at_ns
            }
        )]
    );
    assert_eq!(rig.redeliver(), Latch::Idle, "nothing more is owed");
}

/// A screen cleared for a presenter that never comes goes back to the text
/// console when the seat says it has, once, so what was cleared never stays dark
/// over a text login; and a presenter that does come is not disturbed by it.
#[test]
fn a_screen_cleared_for_a_presenter_that_never_comes_goes_back_to_text() {
    let mut rig = Rig::new();
    let text = DisplayLease::ended(1, ReleaseSurface::Text);
    rig.lease_moved(text);
    assert!(rig.display.released.is_empty(), "it was never cleared");

    let _ = rig.frames();
    rig.lease_moved(DisplayLease::ended(1, ReleaseSurface::Handover));
    rig.lease_moved(DisplayLease::ended(1, ReleaseSurface::Handover));
    assert_eq!(rig.display.released, [ReleaseSurface::Handover]);
    rig.lease_moved(text);
    rig.lease_moved(text);
    assert_eq!(
        rig.display.released,
        [ReleaseSurface::Handover, ReleaseSurface::Text]
    );
}

/// A present released at its deadline is overdue however its latch fares; an
/// owed latch whose port's room cannot be watched is posted on the retry
/// instead, and one owed to a presenter whose lease ended is owed no more.
#[test]
fn an_owed_latch_is_posted_on_the_retry_when_its_room_cannot_be_watched() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let frames = rig.frames();
    assert!(rig.present(frames[0], &[full()]).is_ok());
    rig.delivery.refuse_post = Some(Errno::WouldBlock);
    rig.clock.advance(PRESENT_LATCH_DEADLINE_NS);
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Overdue
    );
    assert_eq!(rig.server.room_port(), Some(PORT));
    rig.server.room_unwatched();
    assert_eq!(rig.server.room_port(), None);
    rig.delivery.refuse_post = None;
    rig.clock.advance(IPC_MEMORY_RETRY_NS);
    assert_eq!(
        rig.server.expire(&mut rig.display, &mut rig.delivery),
        Latch::Posted
    );
    assert!(rig.present(frames[1], &[full()]).is_ok());
    rig.delivery.refuse_post = Some(Errno::WouldBlock);
    assert_eq!(rig.latch(), Latch::Owed);
    rig.lease_moved(DisplayLease::ended(1, ReleaseSurface::Text));
    assert_eq!(rig.server.room_port(), None);
    assert_eq!(rig.redeliver(), Latch::Idle);
}

#[test]
fn buffers_beyond_the_frames_are_the_configurations_to_free() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.alloc(2, 2).err(),
        Some(Errno::NotFound),
        "nothing configured"
    );
    let frames = rig.frames();
    let granted = rig.alloc(5, 2).expect("allocated");
    assert_eq!((granted.stride_bytes, granted.grantor), (20, DRIVER));
    assert_eq!(
        rig.free(frames[0]).err(),
        Some(Errno::OutOfRange),
        "a frame stays"
    );
    assert_eq!(rig.free(granted.grant.buffer), Ok(()));
    assert_eq!(rig.free(granted.grant.buffer).err(), Some(Errno::NotFound));
    assert!(rig.display.freed.contains(&granted.grant.buffer));
}

/// Frames are lent to the live configuration alone, each granted to the caller
/// with the region it passes on, and are its buffers from then on: shown in a
/// layer, freed one by one, and freed with it.
#[test]
fn frames_are_lent_to_the_configuration_as_buffers_of_its_own() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.lends = Some(Ok(20));
    assert_eq!(
        rig.lend().err(),
        Some(Errno::NotFound),
        "nothing configured"
    );
    let _ = rig.frames();
    rig.seat.answer = Err(Errno::SeatNotOwner);
    assert_eq!(rig.lend().err(), Some(Errno::SeatNotOwner));
    rig.seat.answer = Ok(NonZeroU64::new(1));
    let before = rig.delivery.grants.len();
    let lent = rig.lend().expect("lent");
    assert_eq!((lent.stride_bytes, lent.grantor), (20, DRIVER));
    let granted: Vec<(u64, u64)> = lent
        .frames
        .iter()
        .map(|frame| (frame.region, TICKET))
        .collect();
    assert_eq!(rig.delivery.grants[before..], granted);
    for frame in &lent.frames {
        assert_eq!(frame.grant.grant, frame.region + GRANT_TAG);
    }
    let [first, second, third] = lent.frames.map(|frame| frame.grant.buffer);
    assert!(first != second && second != third && third != first);
    let shown = AccelLayer {
        opaque: true,
        ..layer(first, MODE.width_px, MODE.height_px)
    };
    assert!(rig.present_layers(&[shown]).is_ok());
    assert_eq!(rig.display.layers, vec![vec![shown]]);
    assert_eq!(rig.free(second), Ok(()));
    assert_eq!(rig.free(second).err(), Some(Errno::NotFound));
    rig.lease_moved(DisplayLease::ended(1, ReleaseSurface::Text));
    assert!(rig.display.live.is_empty(), "the rest go with the lease");
}

/// A set is lent whole or not at all: whatever refuses, nothing of it stays
/// allocated, and a buffer more is still the configuration's to have.
#[test]
fn a_set_that_cannot_be_lent_whole_leaves_nothing_allocated() {
    let mut rig = Rig::new();
    let _ = rig.frames();
    assert_eq!(rig.lend().err(), Some(Errno::NotSupported), "no compositor");
    rig.display.accel = Some(CAPS);
    assert_eq!(
        rig.lend().err(),
        Some(Errno::NotSupported),
        "one that lends none"
    );
    let live = rig.display.live.len();
    rig.display.lends = Some(Err(DriverError::Busy));
    assert_eq!(rig.lend().err(), Some(Errno::WouldBlock));
    rig.display.lends = Some(Ok(16));
    rig.delivery.refuse_grant = Some(Errno::OutOfMemory);
    for spared in 0..LENT_FRAMES {
        rig.delivery.spared = spared;
        assert_eq!(rig.lend().err(), Some(Errno::OutOfMemory));
    }
    rig.delivery.refuse_grant = None;
    rig.display.output = Some(NARROW);
    assert_eq!(rig.lend().err(), Some(Errno::Stale), "the output moved");
    rig.display.output = Some(MODE);
    assert_eq!(rig.display.live.len(), live);
    while rig.display.live.len() + LENT_FRAMES <= DISPLAY_MAX_BUFFERS {
        assert!(rig.alloc(1, 1).is_ok());
    }
    let freed = rig.display.freed.len();
    assert_eq!(rig.lend().err(), Some(Errno::NoSpace), "no room for a set");
    assert_eq!(rig.display.freed.len(), freed, "none was allocated");
    assert!(rig.alloc(1, 1).is_ok(), "one buffer more there is room for");
}

#[test]
fn a_configuration_holds_no_more_buffers_than_its_table() {
    let mut rig = Rig::new();
    let frames = rig.frames().len();
    for _ in frames..DISPLAY_MAX_BUFFERS {
        assert!(rig.alloc(1, 1).is_ok());
    }
    let live = rig.display.live.len();
    assert_eq!(rig.alloc(1, 1).err(), Some(Errno::NoSpace));
    assert_eq!(
        rig.display.live.len(),
        live,
        "refused before the driver allocated"
    );
}

#[test]
fn layers_reach_only_a_compositor_and_only_buffers_it_can_show() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    assert_eq!(
        rig.present_layers(&[layer(frames[0], 4, 3)]).err(),
        Some(Errno::NotSupported)
    );
    rig.display.accel = Some(CAPS);
    let window = rig.alloc(16, 16).expect("a layer").grant.buffer;
    let stack = [layer(frames[0], 4, 3), layer(window, 16, 16)];
    let reply = rig.present_layers(&stack).expect("shown");
    assert_eq!(reply.presented, Presented::Shown);
    assert_eq!(rig.display.layers, vec![stack.to_vec()]);
    for refused in [
        (layer(window, 17, 16), Errno::LengthOutOfRange),
        (layer(BufferId::new(99).expect("id"), 1, 1), Errno::NotFound),
        (
            AccelLayer {
                opacity: 9,
                ..layer(window, 1, 1)
            },
            Errno::NotImplemented,
        ),
    ] {
        assert_eq!(rig.present_layers(&[refused.0]).err(), Some(refused.1));
    }
    let deep = [layer(window, 1, 1); 4];
    assert_eq!(
        rig.present_layers(&deep).err(),
        Some(Errno::LengthOutOfRange)
    );
    assert_eq!(
        rig.display.layers.len(),
        1,
        "no refused stack reached the device"
    );
}

/// No layer at all is a stack like any other, through the service and through
/// a remote presenter alike: the device shows its black.
#[test]
fn no_layer_reaches_the_compositor_as_an_empty_stack() {
    let mut served = Rig::new();
    served.display.accel = Some(CAPS);
    let _ = served.frames();
    let reply = served.present_layers(&[]).expect("shown");
    assert_eq!(reply.presented, Presented::Shown);
    assert_eq!(served.display.layers, vec![Vec::new()]);

    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (rig, mut remote) = remote(rig);
    remote
        .layers()
        .expect("a compositor")
        .present_layers(None, &[])
        .expect("shown");
    assert_eq!(rig.borrow().display.layers, vec![Vec::new()]);
}

#[test]
fn the_pointer_is_drawn_by_a_cursor_plane_from_a_buffer_it_fits() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    let set = |rig: &mut Rig, buffer, hot_x, hot_y| {
        rig.status(&DisplayRequest::SetCursor {
            seat_id: SEAT,
            buffer,
            hot_x,
            hot_y,
        })
    };
    let image = rig.alloc(8, 8).expect("an image").grant.buffer;
    assert_eq!(set(&mut rig, image, 1, 1), Err(Errno::NotSupported));
    rig.display.cursor = Some(CURSOR);
    assert_eq!(
        rig.status(&DisplayRequest::MoveCursor {
            seat_id: SEAT,
            x: 1,
            y: 1
        }),
        Err(Errno::NotFound),
        "no pointer is shown"
    );
    assert_eq!(
        set(&mut rig, frames[0], 0, 0),
        Err(Errno::NotFound),
        "a frame"
    );
    assert_eq!(
        set(&mut rig, image, 8, 0),
        Err(Errno::LengthOutOfRange),
        "hot spot"
    );
    let big = rig.alloc(9, 1).expect("a big image").grant.buffer;
    assert_eq!(set(&mut rig, big, 0, 0), Err(Errno::LengthOutOfRange));
    assert_eq!(set(&mut rig, image, 3, 4), Ok(()));
    assert_eq!(
        rig.status(&DisplayRequest::MoveCursor {
            seat_id: SEAT,
            x: -2,
            y: 7
        }),
        Ok(())
    );
    assert_eq!(
        rig.free(image),
        Ok(()),
        "freeing the pointer's buffer hides it"
    );
    assert_eq!(
        rig.display.cursor_ops,
        vec![
            CursorOp::Set(image, 3, 4),
            CursorOp::Move(-2, 7),
            CursorOp::Hide
        ]
    );
}

#[test]
fn planes_report_what_the_device_draws_in_hardware() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.planes(),
        Ok(Planes {
            accel: None,
            cursor: None,
            lends: false
        })
    );
    rig.display.accel = Some(CAPS);
    rig.display.cursor = Some(CURSOR);
    for lends in [None, Some(Err(DriverError::Busy)), Some(Ok(16))] {
        rig.display.lends = lends;
        assert_eq!(
            rig.planes(),
            Ok(Planes {
                accel: Some(CAPS),
                cursor: Some(CURSOR),
                lends: lends.is_some()
            })
        );
    }
    rig.seat.answer = Err(Errno::SeatNotOwner);
    assert_eq!(rig.planes().err(), Some(Errno::SeatNotOwner));
}

#[test]
fn the_configured_owner_switches_its_display_off_and_on() {
    let mut rig = Rig::new();
    assert_eq!(rig.set_power(DisplayPower::Off), Err(Errno::NotFound));
    rig.frames();
    assert_eq!(rig.set_power(DisplayPower::Off), Ok(()));
    assert_eq!(rig.set_power(DisplayPower::On), Ok(()));
    rig.seat.answer = Ok(NonZeroU64::new(5));
    assert_eq!(rig.set_power(DisplayPower::Off), Err(Errno::NotFound));
    rig.display.power_refusal = Some(DriverError::Unsupported);
    rig.seat.answer = Ok(NonZeroU64::new(1));
    assert_eq!(rig.set_power(DisplayPower::Off), Err(Errno::NotImplemented));
}

#[test]
fn the_display_is_lit_before_the_first_presenters_first_frame() {
    let mut rig = Rig::new();
    rig.frames();
    assert_eq!(rig.display.powered, vec![DisplayPower::On]);
}

#[test]
fn an_ended_lease_releases_its_configuration_and_lights_the_display() {
    let mut rig = Rig::new();
    let frames = rig.frames();
    let extra = rig.alloc(2, 2).expect("allocated").grant.buffer;
    rig.display.cursor = Some(CURSOR);
    assert_eq!(
        rig.status(&DisplayRequest::SetCursor {
            seat_id: SEAT,
            buffer: extra,
            hot_x: 0,
            hot_y: 0
        }),
        Ok(())
    );
    assert_eq!(rig.set_power(DisplayPower::Off), Ok(()));
    rig.lease_moved(DisplayLease::ended(1, ReleaseSurface::Text));
    assert!(!rig.server.is_configured());
    assert_eq!(rig.display.released, vec![ReleaseSurface::Text]);
    assert!(rig.display.live.is_empty(), "every buffer freed");
    for buffer in frames.iter().chain([&extra]) {
        assert!(rig.display.freed.contains(buffer));
    }
    assert_eq!(rig.display.cursor_ops.last(), Some(&CursorOp::Hide));
    assert_eq!(rig.display.powered.last(), Some(&DisplayPower::On));
}

#[test]
fn the_same_presenter_reconfiguring_keeps_its_screen_and_a_new_one_takes_it_over() {
    let mut rig = Rig::new();
    let first = rig.frames();
    let second = rig.frames();
    assert!(rig.display.released.is_empty(), "the screen stayed its own");
    assert!(first.iter().all(|frame| rig.display.freed.contains(frame)));
    assert!(second
        .iter()
        .all(|frame| !rig.display.freed.contains(frame)));
    rig.seat.answer = Ok(NonZeroU64::new(2));
    rig.frames();
    assert_eq!(rig.display.released, vec![ReleaseSurface::Handover]);
}

#[test]
fn a_display_that_will_not_light_again_is_refused_to_the_next_presenter() {
    let mut rig = Rig::new();
    rig.frames();
    assert_eq!(rig.set_power(DisplayPower::Off), Ok(()));
    rig.display.power_refusal = Some(DriverError::DeviceFault);
    assert_eq!(rig.configure().err(), Some(Errno::DeviceFault));
    assert!(!rig.server.is_configured());
}

#[test]
fn error_conversions_preserve_the_seat_busy_and_fault_vocabulary() {
    assert_eq!(
        driver_error_from_errno(Errno::SeatRevoked),
        DriverError::SeatRevoked
    );
    assert_eq!(
        driver_error_from_errno(Errno::SeatNotOwner),
        DriverError::PermissionDenied
    );
    assert_eq!(
        driver_error_from_errno(Errno::WouldBlock),
        DriverError::Busy
    );
    assert_eq!(driver_error_from_errno(Errno::Busy), DriverError::Busy);
    assert_eq!(driver_error_from_errno(Errno::Stale), DriverError::Stale);
    assert_eq!(
        driver_error_from_errno(Errno::DeviceOffline),
        DriverError::DeviceOffline
    );
    assert_eq!(
        driver_error_from_errno(Errno::NotSupported),
        DriverError::Unsupported
    );
    assert_eq!(
        driver_error_from_errno(Errno::OutOfMemory),
        DriverError::OutOfMemory
    );
    assert_eq!(
        driver_error_from_errno(Errno::TimedOut),
        DriverError::DeviceFault
    );
}

// --- client + server end to end --------------------------------------

/// A loopback transport: each call runs one serve pass of a real
/// [`DisplayServer`] over the shared rig.
struct Loopback {
    rig: Rc<RefCell<Rig>>,
}

impl DisplayTransport for Loopback {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let mut rig = self.rig.borrow_mut();
        let mut buf = [0u8; DISPLAY_REPLY_MAX];
        let Rig {
            server,
            display,
            seat,
            delivery,
            ..
        } = &mut *rig;
        let len = server.serve(display, seat, delivery, TICKET, request, &mut buf);
        reply[..len].copy_from_slice(&buf[..len]);
        Ok(len)
    }
}

/// Maps a grant to a buffer of the presenter's own, recording what it was
/// asked for.
#[derive(Default)]
struct MockMapper {
    mapped: Rc<RefCell<Vec<(ProcId, u64, usize)>>>,
    memory: Rc<RefCell<Memory>>,
}

/// A buffer as its presenter maps it, through caches the device goes past.
struct Mapped {
    grant: u64,
    bytes: Vec<u8>,
    memory: Rc<RefCell<Memory>>,
}

impl AsMut<[u8]> for Mapped {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl MappedBuffer for Mapped {
    fn settle(&mut self, at: usize, len: usize) -> Result<(), Errno> {
        let drawn = self.bytes.get(at..at + len);
        let drawn = drawn.ok_or(Errno::LengthOutOfRange)?;
        let mut memory = self.memory.borrow_mut();
        memory.settled.push((self.grant, at, len));
        let held = memory.buffers.get_mut(&self.grant).expect("mapped");
        held[at..at + len].copy_from_slice(drawn);
        Ok(())
    }
}

impl BufferMapper for MockMapper {
    type Mapping = Mapped;

    fn map(&mut self, grantor: ProcId, grant: u64, least: usize) -> Result<Mapped, Errno> {
        if grant < GRANT_TAG {
            return Err(Errno::NotFound);
        }
        self.mapped.borrow_mut().push((grantor, grant, least));
        let bytes = vec![0u8; least];
        let buffers = &mut self.memory.borrow_mut().buffers;
        buffers.insert(grant, bytes.clone());
        Ok(Mapped {
            grant,
            bytes,
            memory: Rc::clone(&self.memory),
        })
    }
}

type Remote = RemoteDisplay<MockMapper, Loopback>;

fn remote(rig: Rig) -> (Rc<RefCell<Rig>>, Remote) {
    let mapper = MockMapper {
        memory: Rc::clone(&rig.memory),
        ..MockMapper::default()
    };
    let rig = Rc::new(RefCell::new(rig));
    let client = DisplayClient::new(
        Loopback {
            rig: Rc::clone(&rig),
        },
        SEAT,
    );
    let remote = RemoteDisplay::configure(client, mapper, MODE, PORT).expect("configured");
    (rig, remote)
}

/// A frame whose every byte names its own offset.
fn numbered() -> Vec<u8> {
    (0..FRAME_LEN)
        .map(|at| u8::try_from(at).expect("small"))
        .collect()
}

#[test]
fn a_remote_display_copies_the_frame_into_the_drivers_frame_and_names_it() {
    let (rig, mut remote) = remote(Rig::new());
    let frame = numbered();
    remote.present(&frame, &[full()]).expect("shown");
    assert_eq!(remote.frame(0), &frame[..]);
    let shown = rig.borrow().display.shown.clone();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].1, vec![full()]);
    assert_eq!(Presenter::mode(&remote), MODE);
}

#[test]
fn a_remote_display_refreshes_what_each_frame_missed_across_the_ring() {
    let (_rig, mut remote) = remote(Rig::new());
    let mut frame = vec![0u8; FRAME_LEN];
    remote.present(&frame, &[full()]).expect("frame 0");
    remote.present(&frame, &[full()]).expect("frame 1");
    frame[16..20].fill(0xAB);
    remote
        .present(&frame, &[rect(0, 1, 1, 1)])
        .expect("frame 0 again");
    assert_eq!(remote.frame(0)[16..20], [0xAB; 4]);
    frame[44..48].fill(0xCD);
    remote
        .present(&frame, &[rect(3, 2, 1, 1)])
        .expect("frame 1 again");
    assert_eq!(
        remote.frame(1),
        &frame[..],
        "the frame-0 change was owed to it"
    );
}

/// A frame drawn in place is handed the back frame and what it owes: the
/// damage, and what that frame missed while the other was shown, and is then
/// shown with the damage it named.
#[test]
fn a_frame_drawn_in_place_is_handed_what_the_back_frame_owes() {
    let (rig, mut remote) = remote(Rig::new());
    let mut owed = alloc::vec::Vec::new();
    let mut draw = |memory: &mut [u8], stride: u32, refresh: &Region| {
        owed.push((refresh.rects().to_vec(), stride));
        for rect in refresh.rects() {
            for row in rect.top()..rect.bottom() {
                let at = usize::try_from(row).expect("on screen") * stride as usize
                    + usize::try_from(rect.left()).expect("on screen") * 4;
                memory[at..at + rect.width as usize * 4].fill(0x5A);
            }
        }
        Ok(())
    };
    let whole = Region::from(Rect::new(0, 0, 4, 3));
    remote.present_drawn(&whole, &mut draw).expect("frame 0");
    let corner = Region::from(Rect::new(1, 1, 2, 1));
    remote.present_drawn(&corner, &mut draw).expect("frame 1");
    remote
        .present_drawn(&corner, &mut draw)
        .expect("frame 0 again");
    assert_eq!(owed[0], (whole.rects().to_vec(), 16));
    assert_eq!(
        owed[1],
        (whole.rects().to_vec(), 16),
        "frame 1 missed frame 0's"
    );
    assert_eq!(
        owed[2],
        (corner.rects().to_vec(), 16),
        "frame 0 missed frame 1's"
    );
    assert!(remote.frame(1).iter().all(|byte| *byte == 0x5A));
    let shown = rig.borrow().display.shown.clone();
    assert_eq!(shown.len(), 3);
    assert_eq!(shown[2].1, vec![rect(1, 1, 2, 1)]);
}

/// A draw that refuses shows nothing and hands its refusal back, and the
/// frame it was handed owes the whole region still, where no other frame owes
/// what was never shown.
#[test]
fn a_refused_draw_shows_nothing_and_its_frame_stays_owed() {
    let (rig, mut remote) = remote(Rig::new());
    let mut owed = Vec::new();
    let refusing = core::cell::Cell::new(false);
    let mut draw = |_: &mut [u8], _: u32, refresh: &Region| {
        owed.push(refresh.rects().to_vec());
        if refusing.get() {
            Err(DriverError::OutOfRange)
        } else {
            Ok(())
        }
    };
    let whole = Region::from(Rect::new(0, 0, 4, 3));
    let (a, b, c) = (
        Region::from(Rect::new(0, 0, 1, 1)),
        Region::from(Rect::new(2, 1, 1, 1)),
        Region::from(Rect::new(3, 2, 1, 1)),
    );
    for damage in [&whole, &whole, &a, &a] {
        remote.present_drawn(damage, &mut draw).expect("shown");
    }
    refusing.set(true);
    assert_eq!(
        remote.present_drawn(&b, &mut draw).err(),
        Some(DriverError::OutOfRange)
    );
    refusing.set(false);
    assert_eq!(
        rig.borrow().display.shown.len(),
        4,
        "the refused frame never shown"
    );
    remote.present_drawn(&c, &mut draw).expect("frame 0");
    remote.present_drawn(&c, &mut draw).expect("frame 1");
    let mut kept = a.clone();
    kept.add_region(&b);
    kept.add_region(&c);
    assert_eq!(owed[5], kept.rects(), "frame 0 still owes what it refused");
    assert_eq!(owed[6], c.rects(), "frame 1 owes nothing never shown");
    let shown = rig.borrow().display.shown.clone();
    assert_eq!(shown.len(), 6);
    assert_eq!(shown[4].1, vec![rect(3, 2, 1, 1)]);
}

/// A present still waiting for its latch refuses one drawn in place without
/// handing out a frame the display may yet be reading, and nothing changed
/// shows nothing.
#[test]
fn a_frame_drawn_in_place_waits_for_the_latch_and_nothing_shows_nothing() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let (rig, mut remote) = remote(rig);
    let mut drawn = 0;
    let mut draw = |_: &mut [u8], _: u32, _: &Region| {
        drawn += 1;
        Ok(())
    };
    remote
        .present_drawn(&Region::new(), &mut draw)
        .expect("nothing to show");
    assert_eq!(rig.borrow().display.shown.len(), 0);
    let whole = Region::from(Rect::new(0, 0, 4, 3));
    remote.present_drawn(&whole, &mut draw).expect("queued");
    assert_eq!(
        remote.present_drawn(&whole, &mut draw).err(),
        Some(DriverError::Busy)
    );
    assert_eq!(drawn, 1, "the frame being read is never handed out");
}

#[test]
fn a_scattered_frame_copies_its_rectangles_not_the_box_between_them() {
    let mut rig = Rig::new();
    rig.display.frame_count = 1;
    let (_rig, mut remote) = remote(rig);
    remote
        .present(&[0u8; FRAME_LEN], &[full()])
        .expect("the frame, whole");
    let marked = vec![0x99u8; FRAME_LEN];
    remote
        .present(&marked, &[rect(0, 0, 1, 1), rect(3, 2, 1, 1)])
        .expect("two corners");
    let target = remote.frame(0);
    assert_eq!(target[0..4], [0x99; 4]);
    assert_eq!(target[44..48], [0x99; 4]);
    assert_eq!(target[20..24], [0; 4], "the middle was never copied");
}

#[test]
fn damage_from_a_refused_present_is_still_owed_to_the_other_frames() {
    let (rig, mut remote) = remote(Rig::new());
    remote
        .present(&[0u8; FRAME_LEN], &[full()])
        .expect("frame 0");
    remote
        .present(&[0u8; FRAME_LEN], &[full()])
        .expect("frame 1");
    rig.borrow_mut().display.output = Some(NARROW);
    let changed = vec![0x77u8; FRAME_LEN];
    assert_eq!(
        remote.present(&changed, &[rect(0, 0, 1, 1)]),
        Err(DriverError::Stale)
    );
    rig.borrow_mut().display.output = Some(MODE);
    remote
        .present(&changed, &[rect(3, 2, 1, 1)])
        .expect("frame 0");
    remote
        .present(&changed, &[rect(3, 2, 1, 1)])
        .expect("frame 1");
    assert_eq!(
        remote.frame(1)[0..4],
        [0x77; 4],
        "the refused rectangle reached it"
    );
}

#[test]
fn a_frame_the_device_did_not_answer_is_refused_as_that_and_may_be_sent_again() {
    let (rig, mut remote) = remote(Rig::new());
    rig.borrow_mut().display.present_refusal = Some(DriverError::DeviceOffline);
    assert_eq!(
        remote.present(&[7u8; FRAME_LEN], &[full()]),
        Err(DriverError::DeviceOffline)
    );
    rig.borrow_mut().display.present_refusal = None;
    remote
        .present(&[7u8; FRAME_LEN], &[full()])
        .expect("taken once it answers");
    assert_eq!(rig.borrow().display.shown.len(), 1);
}

#[test]
fn a_remote_display_waits_for_a_queued_frames_latch() {
    let mut rig = Rig::new();
    rig.display.queues = true;
    let (rig, mut remote) = remote(rig);
    remote
        .present(&[0u8; FRAME_LEN], &[full()])
        .expect("queued");
    assert!(!remote.ready(), "the next waits for its latch");
    assert_eq!(
        remote.present(&[1u8; FRAME_LEN], &[full()]),
        Err(DriverError::Busy)
    );
    assert_eq!(rig.borrow().display.shown.len(), 1, "nothing was sent");
    assert!(
        !remote.latched(DisplayEvent::Presented { seq: 9, at_ns: 1 }),
        "another present's"
    );
    assert_eq!(remote.on_screen(), None, "nothing reached the screen yet");
    let latch = rig.borrow_mut().latch();
    assert_eq!(latch, Latch::Posted);
    let event = rig.borrow().delivery.posts[0].1;
    assert!(remote.latched(event));
    let DisplayEvent::Presented { seq, at_ns } = event;
    assert_eq!(
        remote.on_screen(),
        Some(OnScreen { seq, at_ns }),
        "the latch is on screen, at its moment"
    );
    assert!(remote.present(&[1u8; FRAME_LEN], &[full()]).is_ok());
}

/// A latch its presenter's port refused for room, or for the service's own
/// IPC budget, is owed and posted on the port's room wake, so its presenter
/// presents again. Regression: the latch was recorded undelivered and
/// dropped, and its presenter waited for it for ever.
#[test]
fn a_latch_refused_for_room_or_budget_reaches_its_presenter_on_the_room_wake() {
    for refused in [Errno::WouldBlock, Errno::LimitExceeded] {
        let mut rig = Rig::new();
        rig.display.queues = true;
        let (rig, mut remote) = remote(rig);
        remote
            .present(&[0u8; FRAME_LEN], &[full()])
            .expect("queued");
        rig.borrow_mut().delivery.refuse_post = Some(refused);
        assert_eq!(rig.borrow_mut().latch(), Latch::Owed, "{refused:?}");
        assert_eq!(rig.borrow().server.room_port(), Some(PORT), "{refused:?}");
        assert_eq!(rig.borrow().server.deadline_ns(), None, "{refused:?}");
        assert!(!remote.ready(), "{refused:?}");
        rig.borrow_mut().delivery.refuse_post = None;
        assert_eq!(rig.borrow_mut().redeliver(), Latch::Posted, "{refused:?}");
        assert_eq!(rig.borrow().server.room_port(), None, "{refused:?}");
        let event = rig.borrow().delivery.posts[0].1;
        assert!(remote.latched(event), "{refused:?}");
        assert!(remote.present(&[1u8; FRAME_LEN], &[full()]).is_ok());
    }
}

/// Whatever of a frame changed, and however it is drawn, the frame the device shows
/// holds the whole of it in memory: nothing waits in a cache for a later present.
#[test]
fn the_device_reads_every_frame_whole_as_it_is_shown() {
    let (rig, mut remote) = remote(Rig::new());
    let mut frame = vec![0u8; FRAME_LEN];
    remote.present(&frame, &[full()]).expect("shown");
    let corners =
        |end: u32| (0..end).flat_map(move |from| (from + 1..=end).map(move |to| (from, to)));
    let mut shade = 0u8;
    for (left, right) in corners(MODE.width_px) {
        for (top, bottom) in corners(MODE.height_px) {
            shade = shade.wrapping_add(7);
            for y in top..bottom {
                let row = (y * MODE.stride_bytes) as usize;
                frame[row + left as usize * 4..row + right as usize * 4].fill(shade);
            }
            let changed = DamageRect {
                x: left,
                y: top,
                width_px: right - left,
                height_px: bottom - top,
            };
            if shade.is_multiple_of(2) {
                remote.present(&frame, &[changed]).expect("shown");
            } else {
                let damage = Region::from(Rect::new(
                    i32::try_from(left).expect("small"),
                    i32::try_from(top).expect("small"),
                    right - left,
                    bottom - top,
                ));
                let mut draw = |bytes: &mut [u8], _: u32, lacks: &Region| {
                    for rect in lacks.rects() {
                        let at = |x: i32, y: i32| usize::try_from(y * 16 + x * 4).expect("in it");
                        for y in rect.top()..rect.bottom() {
                            let row = at(rect.left(), y)..at(rect.right(), y);
                            bytes[row.clone()].copy_from_slice(&frame[row]);
                        }
                    }
                    Ok(())
                };
                remote.present_drawn(&damage, &mut draw).expect("shown");
            }
            let shown = rig.borrow().display.shown.last().expect("one").0;
            assert_eq!(rig.borrow().read_by_device(shown), frame, "{changed:?}");
        }
    }
}

/// What is drawn in a layer reaches the device a run of rows at a time, and no other
/// row with it.
#[test]
fn a_layer_is_settled_by_the_rows_drawn() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (rig, mut remote) = remote(rig);
    let layers = remote.layers().expect("a compositor");
    let buffer = layers.alloc(4, 8).expect("a layer");
    let (pixels, stride) = layers.pixels(buffer).expect("mapped");
    assert_eq!(stride, 16);
    pixels.fill(0x5A);
    let mut drawn = Region::new();
    // Two bands that touch, and one the rows between them and it part from both.
    for (x, y, width, height) in [(0, 1, 1, 2), (3, 3, 1, 1), (1, 6, 2, 1)] {
        drawn.add(Rect::new(x, y, width, height));
    }
    rig.borrow().take_settled();
    layers.settle(buffer, drawn.rects()).expect("settled");
    let rows = |rows: core::ops::Range<usize>| (rows.start * 16, rows.len() * 16);
    assert_eq!(rig.borrow().take_settled(), [rows(1..4), rows(6..7)]);
    let read = rig.borrow().read_by_device(buffer);
    for (y, row) in read.chunks(16).enumerate() {
        let drawn = (1..4).contains(&y) || y == 6;
        assert_eq!(row, [if drawn { 0x5A } else { 0 }; 16], "row {y}");
    }
    let unknown = BufferId::new(99).expect("an id");
    let refused = layers.settle(unknown, drawn.rects());
    assert_eq!(refused, Err(DriverError::NotFound));
    assert_eq!(layers.settle(buffer, &[]), Ok(()));
    // One further up than the last starts a run of its own.
    let up = [Rect::new(0, 6, 1, 1), Rect::new(0, 2, 1, 2)];
    layers.settle(buffer, &up).expect("settled");
    assert_eq!(rig.borrow().take_settled(), [rows(6..7), rows(2..4)]);
}

/// A pointer image is in memory before the driver is told of it.
#[test]
fn a_pointer_s_image_is_settled_before_it_is_set() {
    let mut rig = Rig::new();
    rig.display.cursor = Some(CURSOR);
    let (rig, mut remote) = remote(rig);
    let cursor = remote.cursor().expect("a cursor plane");
    cursor
        .show(&[0xFF; 2 * 2 * 4], 2, 2, 8, 0, 0)
        .expect("shown");
    let CursorOp::Set(buffer, ..) = rig.borrow().display.cursor_ops[0] else {
        panic!("no image set");
    };
    let read = rig.borrow().read_by_device(buffer);
    let stride = read.len() / CURSOR.max_height_px as usize;
    for (y, row) in read.chunks(stride).enumerate() {
        let (image, clear) = row.split_at(if y < 2 { 2 * 4 } else { 0 });
        assert!(image.iter().all(|byte| *byte == 0xFF), "row {y}");
        assert!(clear.iter().all(|byte| *byte == 0), "row {y}");
    }
}

#[test]
fn a_remote_display_reaches_layers_and_the_pointer_only_where_the_device_has_them() {
    let (_rig, mut plain) = remote(Rig::new());
    assert!(plain.layers().is_none());
    assert!(plain.cursor().is_none());

    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.cursor = Some(CURSOR);
    let (rig, mut remote) = remote(rig);
    let layers = remote.layers().expect("a compositor");
    assert_eq!(layers.caps(), CAPS);
    let window = layers.alloc(2, 2).expect("a layer");
    let (pixels, stride) = layers.pixels(window).expect("mapped");
    assert_eq!((pixels.len(), stride), (16, 8));
    pixels.fill(0x42);
    layers
        .present_layers(None, &[layer(window, 2, 2)])
        .expect("shown");
    assert_eq!(rig.borrow().display.layers, vec![vec![layer(window, 2, 2)]]);
    layers.free(window).expect("freed");
    assert_eq!(layers.free(window), Err(DriverError::NotFound));

    let cursor = remote.cursor().expect("a cursor plane");
    let image = [0xFFu8; 4 * 4 * 4];
    cursor.show(&image, 4, 4, 16, 1, 1).expect("shown");
    cursor.show(&image, 4, 4, 16, 2, 2).expect("shown again");
    assert_eq!(
        cursor.show(&image, 9, 1, 36, 0, 0),
        Err(DriverError::LengthOutOfRange),
        "larger than the plane"
    );
    cursor.move_to(5, 6).expect("moved");
    cursor.hide().expect("hidden");
    let ops = rig.borrow().display.cursor_ops.clone();
    let (CursorOp::Set(first, 1, 1), CursorOp::Set(second, 2, 2)) = (ops[0], ops[1]) else {
        panic!("two images set: {ops:?}");
    };
    assert_eq!(
        first, second,
        "the device took the first image, so its buffer is rewritten"
    );
    assert_eq!(&ops[2..], [CursorOp::Move(5, 6), CursorOp::Hide]);
}

#[test]
fn a_pointer_of_any_size_is_drawn_into_the_one_buffer_the_plane_s_largest_fits() {
    let mut rig = Rig::new();
    rig.display.cursor = Some(CURSOR);
    let (rig, mut remote) = remote(rig);
    let cursor = remote.cursor().expect("a cursor plane");
    cursor
        .show(&[0xFF; 4 * 4 * 4], 4, 4, 16, 0, 0)
        .expect("shown");
    cursor
        .show(&[0xFF; 2 * 2 * 4], 2, 2, 8, 1, 1)
        .expect("smaller");
    let display = &rig.borrow().display;
    let (CursorOp::Set(first, ..), CursorOp::Set(second, 1, 1)) =
        (display.cursor_ops[0], display.cursor_ops[1])
    else {
        panic!("two images set: {:?}", display.cursor_ops);
    };
    assert_eq!(first, second, "one buffer for both");
    assert!(display.freed.is_empty());
    let held = display
        .live
        .iter()
        .find(|buffer| buffer.id == first)
        .expect("the pointer's buffer");
    assert_eq!(
        (held.width_px, held.height_px),
        (CURSOR.max_width_px, CURSOR.max_height_px)
    );
}

#[test]
fn a_layered_present_lays_the_output_frame_beneath_its_layers() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (rig, mut remote) = remote(rig);
    let frames: Vec<BufferId> = rig
        .borrow()
        .display
        .live
        .iter()
        .map(|held| held.id)
        .collect();
    let window = remote
        .layers()
        .expect("a compositor")
        .alloc(2, 2)
        .expect("a layer");
    let mut frame = vec![0u8; FRAME_LEN];
    frame[0..4].fill(0x11);
    let base = Base {
        frame: BaseFrame::Copied {
            frame: &frame,
            damage: &[rect(0, 0, 1, 1)],
        },
        opacity: u8::MAX,
    };
    remote
        .layers()
        .expect("a compositor")
        .present_layers(Some(base), &[layer(window, 2, 2)])
        .expect("shown");
    let stack = rig.borrow().display.layers[0].clone();
    assert_eq!(stack.len(), 2);
    assert_eq!(
        (
            stack[0].buffer,
            stack[0].src,
            stack[0].dst_x,
            stack[0].dst_y,
            stack[0].opacity
        ),
        (frames[0], full(), 0, 0, u8::MAX),
        "the frame is the whole output, opaque"
    );
    assert_eq!(stack[1], layer(window, 2, 2));
    assert_eq!(
        remote.frame(0)[0..4],
        [0x11; 4],
        "the base damage reached the frame"
    );
    frame[44..48].fill(0x22);
    remote
        .present(&frame, &[rect(3, 2, 1, 1)])
        .expect("the next frame");
    assert_eq!(
        remote.frame(1)[0..4],
        [0x11; 4],
        "the layered frame's damage was owed to it"
    );
    assert_eq!(rig.borrow().display.shown[0].0, frames[1]);
}

#[test]
fn a_layered_present_waits_for_a_queued_frames_latch_as_a_frame_does() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.queues = true;
    let (rig, mut remote) = remote(rig);
    assert!(remote.ready());
    let window = remote
        .layers()
        .expect("a compositor")
        .alloc(2, 2)
        .expect("a layer");
    remote
        .layers()
        .expect("a compositor")
        .present_layers(None, &[layer(window, 2, 2)])
        .expect("queued");
    assert!(!remote.ready());
    assert_eq!(
        remote
            .layers()
            .expect("a compositor")
            .present_layers(None, &[layer(window, 2, 2)]),
        Err(DriverError::Busy)
    );
    assert_eq!(rig.borrow_mut().latch(), Latch::Posted);
    let event = rig.borrow().delivery.posts[0].1;
    assert!(remote.latched(event));
    assert!(remote.ready());
}

#[test]
fn a_layered_present_with_nothing_new_in_the_base_names_the_frame_on_screen() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (rig, mut remote) = remote(rig);
    let frames: Vec<BufferId> = rig
        .borrow()
        .display
        .live
        .iter()
        .map(|held| held.id)
        .collect();
    let window = remote
        .layers()
        .expect("a compositor")
        .alloc(2, 2)
        .expect("a layer");
    let frame = vec![0x33u8; FRAME_LEN];
    let whole = [full()];
    let engine = remote.layers().expect("a compositor");
    for damage in [&whole[..], &[]] {
        let base = Base {
            frame: BaseFrame::Copied {
                frame: &frame,
                damage,
            },
            opacity: u8::MAX,
        };
        engine
            .present_layers(Some(base), &[layer(window, 2, 2)])
            .expect("shown");
    }
    let stacks = rig.borrow().display.layers.clone();
    assert_eq!(stacks[0][0].buffer, frames[0]);
    assert_eq!(
        stacks[1][0].buffer, frames[0],
        "an unchanged frame is named again, never copied into another"
    );
}

/// A base is laid at its opacity, and a change of opacity alone names the frame
/// on screen again at the new one: a fade step moves no pixel.
#[test]
fn a_base_is_laid_at_its_opacity_and_a_new_opacity_moves_no_pixel() {
    let mut rig = Rig::new();
    rig.display.accel = Some(AccelCaps {
        per_layer_opacity: true,
        ..CAPS
    });
    let (rig, mut remote) = remote(rig);
    let frames: Vec<BufferId> = rig
        .borrow()
        .display
        .live
        .iter()
        .map(|held| held.id)
        .collect();
    let frame = vec![0x44u8; FRAME_LEN];
    let whole = [full()];
    let engine = remote.layers().expect("a compositor");
    for (damage, opacity) in [(&whole[..], u8::MAX), (&[][..], 128), (&[][..], 0)] {
        let base = Base {
            frame: BaseFrame::Copied {
                frame: &frame,
                damage,
            },
            opacity,
        };
        engine.present_layers(Some(base), &[]).expect("shown");
    }
    let stacks = rig.borrow().display.layers.clone();
    let laid: Vec<(BufferId, u8)> = stacks
        .iter()
        .map(|stack| (stack[0].buffer, stack[0].opacity))
        .collect();
    assert_eq!(
        laid,
        [(frames[0], u8::MAX), (frames[0], 128), (frames[0], 0)]
    );
    assert!(
        remote.frame(1).iter().all(|byte| *byte == 0),
        "no fade step copied the frame into the other"
    );
}

/// A base drawn in place beneath the layers is handed the back frame and what
/// that frame owes, and the stack names the frame it was drawn into; a draw
/// that refuses shows nothing and leaves its frame owed, and a base with
/// nothing new names the frame on screen without drawing.
#[test]
fn a_layered_base_drawn_in_place_is_handed_what_the_back_frame_owes() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (rig, mut remote) = remote(rig);
    let frames: Vec<BufferId> = rig
        .borrow()
        .display
        .live
        .iter()
        .map(|held| held.id)
        .collect();
    let window = remote
        .layers()
        .expect("a compositor")
        .alloc(2, 2)
        .expect("a layer");
    let (whole, corner) = (
        Region::from(Rect::new(0, 0, 4, 3)),
        Region::from(Rect::new(1, 1, 2, 1)),
    );
    let mut owed = Vec::new();
    let refusing = core::cell::Cell::new(false);
    {
        let mut draw = |memory: &mut [u8], stride: u32, refresh: &Region| {
            owed.push(refresh.rects().to_vec());
            if refusing.get() {
                return Err(DriverError::OutOfRange);
            }
            for rect in refresh.rects() {
                for row in rect.top()..rect.bottom() {
                    let at = usize::try_from(row).expect("on screen") * stride as usize
                        + usize::try_from(rect.left()).expect("on screen") * 4;
                    memory[at..at + rect.width as usize * 4].fill(0x5A);
                }
            }
            Ok(())
        };
        let engine = remote.layers().expect("a compositor");
        let stack = [layer(window, 2, 2)];
        for damage in [&whole, &corner] {
            let base = Base {
                frame: BaseFrame::Drawn {
                    damage,
                    draw: &mut draw,
                },
                opacity: u8::MAX,
            };
            engine.present_layers(Some(base), &stack).expect("shown");
        }
        refusing.set(true);
        let base = Base {
            frame: BaseFrame::Drawn {
                damage: &corner,
                draw: &mut draw,
            },
            opacity: u8::MAX,
        };
        assert_eq!(
            engine.present_layers(Some(base), &stack).err(),
            Some(DriverError::OutOfRange)
        );
        refusing.set(false);
        let nothing = Region::new();
        let base = Base {
            frame: BaseFrame::Drawn {
                damage: &nothing,
                draw: &mut draw,
            },
            opacity: u8::MAX,
        };
        engine
            .present_layers(Some(base), &stack)
            .expect("named again");
    }
    assert_eq!(owed[0], whole.rects(), "the first frame is drawn whole");
    assert_eq!(owed[1], whole.rects(), "frame 1 missed frame 0's");
    assert_eq!(owed[2], corner.rects(), "frame 0 missed frame 1's");
    assert_eq!(owed.len(), 3, "a base with nothing new is never drawn");
    assert!(remote.frame(1).iter().all(|byte| *byte == 0x5A));
    let stacks = rig.borrow().display.layers.clone();
    let named: Vec<BufferId> = stacks.iter().map(|stack| stack[0].buffer).collect();
    assert_eq!(
        named,
        [frames[0], frames[1], frames[1]],
        "the refused frame is never shown, and the unchanged one named again"
    );
}

#[test]
fn a_remote_display_holds_only_the_layers_it_allocated_and_knows_its_pointer() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.cursor = Some(CURSOR);
    let (_rig, mut remote) = remote(rig);
    let engine = remote.layers().expect("a compositor");
    let window = engine.alloc(2, 2).expect("a layer");
    assert!(engine.holds(window));
    assert!(
        !engine.holds(BufferId::new(999).expect("an id")),
        "a buffer from another display"
    );
    let cursor = remote.cursor().expect("a cursor plane");
    assert!(!cursor.showing(), "nothing shown yet");
    cursor
        .show(&[0xFF; 4 * 4 * 4], 4, 4, 16, 0, 0)
        .expect("shown");
    assert!(cursor.showing());
    cursor.hide().expect("hidden");
    assert!(!cursor.showing());
}

/// A presenter holds the frames it was lent as buffers of its own until it frees
/// them, mapping none, and one set at a time.
#[test]
fn a_remote_display_holds_the_frames_it_was_lent() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    let (none, mut lending_none) = remote(rig);
    let engine = lending_none.layers().expect("a compositor");
    assert!(!engine.lends());
    let asked = none.borrow().seat.asked.len();
    assert_eq!(engine.lend().err(), Some(DriverError::Unsupported));
    assert_eq!(none.borrow().seat.asked.len(), asked, "nor is it asked");
    let live = none.borrow().display.live.len();

    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.lends = Some(Ok(16));
    let (rig, mut remote) = remote(rig);
    let engine = remote.layers().expect("a compositor");
    assert!(engine.lends());
    let lent = engine.lend().expect("lent");
    let ids = lent.frames.map(|frame| frame.grant.buffer);
    for id in ids {
        assert!(engine.holds(id) && !engine.reads(id));
        assert!(engine.pixels(id).is_none(), "nothing here maps it");
    }
    assert_eq!(engine.lend().err(), Some(DriverError::Busy), "one set");
    for id in ids {
        engine.free(id).expect("freed");
        assert!(!engine.holds(id));
        assert_eq!(engine.free(id), Err(DriverError::NotFound));
    }
    assert_eq!(rig.borrow().display.live.len(), live);
    assert!(engine.lend().is_ok(), "another once the last is freed");
}

/// Frames laid out as no frame of the output's can be are given back unused.
#[test]
fn a_remote_display_gives_back_frames_it_cannot_show() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.lends = Some(Ok(MODE.width_px * 4 - 1));
    let (rig, mut remote) = remote(rig);
    let live = rig.borrow().display.live.len();
    let engine = remote.layers().expect("a compositor");
    assert_eq!(engine.lend().err(), Some(DriverError::LengthOutOfRange));
    assert_eq!(rig.borrow().display.live.len(), live);
}

/// What another instance of the driver granted is no buffer of this configuration's,
/// and goes back unused.
#[test]
fn a_remote_display_takes_nothing_another_instance_granted() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.lends = Some(Ok(MODE.stride_bytes));
    let (rig, mut remote) = remote(rig);
    let live = rig.borrow().display.live.len();
    rig.borrow_mut().delivery.replaced_by = Some(ProcId::from_raw([0xEE; 16]));
    let engine = remote.layers().expect("a compositor");
    assert_eq!(engine.alloc(2, 2), Err(DriverError::LengthOutOfRange));
    assert_eq!(engine.lend().err(), Some(DriverError::LengthOutOfRange));
    assert_eq!(rig.borrow().display.live.len(), live);
}

/// What the display reads is what the newest present named, and what the one
/// before it did until the newest latches: a buffer is free to be drawn in only
/// once neither names it.
#[test]
fn a_buffer_is_read_until_a_present_without_it_has_latched() {
    let mut rig = Rig::new();
    rig.display.accel = Some(CAPS);
    rig.display.queues = true;
    let (rig, mut remote) = remote(rig);
    let latch = |rig: &Rc<RefCell<Rig>>, remote: &mut Remote| {
        assert_eq!(rig.borrow_mut().latch(), Latch::Posted);
        let event = rig.borrow().delivery.posts.last().expect("posted").1;
        assert!(remote.latched(event));
    };
    let engine = remote.layers().expect("a compositor");
    let [one, two] = [(); 2].map(|()| engine.alloc(2, 2).expect("a layer"));
    let show = |remote: &mut Remote, id| {
        let engine = remote.layers().expect("a compositor");
        engine
            .present_layers(None, &[layer(id, 2, 2)])
            .expect("queued");
    };
    let reads = |remote: &mut Remote| {
        let engine = remote.layers().expect("a compositor");
        [engine.reads(one), engine.reads(two)]
    };
    assert_eq!(reads(&mut remote), [false, false]);
    show(&mut remote, one);
    assert_eq!(reads(&mut remote), [true, false]);
    latch(&rig, &mut remote);
    assert_eq!(reads(&mut remote), [true, false], "it is on screen");
    show(&mut remote, two);
    assert_eq!(reads(&mut remote), [true, true], "one is on screen still");
    latch(&rig, &mut remote);
    assert_eq!(reads(&mut remote), [false, true]);
    // A frame presented alone names neither, and one laid beneath a layer names
    // both itself and the layer.
    remote
        .present(&[0u8; FRAME_LEN], &[full()])
        .expect("queued");
    assert_eq!(reads(&mut remote), [false, true]);
    latch(&rig, &mut remote);
    assert_eq!(reads(&mut remote), [false, false]);
    let frame = [0u8; FRAME_LEN];
    let base = Base {
        frame: BaseFrame::Copied {
            frame: &frame,
            damage: &[full()],
        },
        opacity: u8::MAX,
    };
    remote
        .layers()
        .expect("a compositor")
        .present_layers(Some(base), &[layer(one, 2, 2)])
        .expect("queued");
    let based = rig.borrow().display.layers.last().expect("shown")[0].buffer;
    assert_eq!(reads(&mut remote), [true, false]);
    assert!(remote.layers().expect("a compositor").reads(based));
    // One shown at once leaves nothing else read, and a refused one changes
    // nothing.
    latch(&rig, &mut remote);
    rig.borrow_mut().display.queues = false;
    show(&mut remote, two);
    assert_eq!(reads(&mut remote), [false, true]);
    rig.borrow_mut().seat.answer = Err(Errno::SeatRevoked);
    let refused = remote
        .layers()
        .expect("a compositor")
        .present_layers(None, &[layer(one, 2, 2)]);
    assert_eq!(refused, Err(DriverError::SeatRevoked));
    assert_eq!(reads(&mut remote), [false, true]);
}

#[test]
fn a_remote_display_validates_its_construction_and_inputs() {
    let rig = Rc::new(RefCell::new(Rig::new()));
    let client = |rig: &Rc<RefCell<Rig>>| {
        DisplayClient::new(
            Loopback {
                rig: Rc::clone(rig),
            },
            SEAT,
        )
    };
    let thin = DisplayMode {
        stride_bytes: 15,
        ..MODE
    };
    assert_eq!(
        RemoteDisplay::configure(client(&rig), MockMapper::default(), thin, PORT).err(),
        Some(Errno::LengthOutOfRange)
    );
    assert_eq!(
        RemoteDisplay::configure(client(&rig), MockMapper::default(), NARROW, PORT).err(),
        Some(Errno::Stale)
    );
    let mut remote =
        RemoteDisplay::configure(client(&rig), MockMapper::default(), MODE, PORT).expect("ok");
    assert_eq!(
        remote.present(&[0u8; FRAME_LEN - 1], &[full()]),
        Err(DriverError::BufferTooSmall)
    );
    assert_eq!(
        remote.present(&[0u8; FRAME_LEN], &[rect(4, 0, 1, 1)]),
        Err(DriverError::LengthOutOfRange)
    );
}

#[test]
fn a_revoked_client_sees_the_typed_teardown_signal() {
    let (rig, mut remote) = remote(Rig::new());
    rig.borrow_mut().seat.answer = Err(Errno::SeatRevoked);
    assert_eq!(
        remote.present(&[0u8; FRAME_LEN], &[full()]),
        Err(DriverError::SeatRevoked)
    );
    assert_eq!(
        remote.set_power(DisplayPower::Off),
        Err(DriverError::SeatRevoked)
    );
}

#[path = "serving_tests.rs"]
mod serving;
