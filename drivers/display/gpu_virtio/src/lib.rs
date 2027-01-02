//! TAIRiX virtio-gpu display driver.
//!
//! The 2D device of virtio 1.2 §5.7 (device type 16), driven as the seat's
//! display over the bus-agnostic split-virtqueue transport in `lib/virtio`.
//! The engine ([`VirtioGpu`]), [`BIND_KEYS`] and [`register`] are this
//! crate's `lib` target, co-located in the driver because a display adapter
//! has no charter-legal non-driver consumer; `src/main.rs` is the `Run`
//! binary the signed bundle installs.
//!
//! # What the device is given
//!
//! The output is the first scanout the device reports enabled, at the size
//! its display information states, or, where that names no size, the
//! preferred timing of the EDID it offers; its rate is the EDID's for a timing
//! of the size it shows. A presenter's frame is the backing of a 2D resource
//! the driver creates for it, carved in memory the device reads and granted to
//! the presenter, so a present copies no pixel:
//! it has the device transfer the damaged rectangles from the backing into
//! its copy and flush them to the scanout. The device answers every command,
//! and a present returns once it has, so the frame is the presenter's again
//! the moment the call does. The pointer is the device's cursor; the kernel
//! console the node hosts is a resource of its own backed by the memory the
//! kernel paints it in.
//!
//! # Ordering
//!
//! The device may run its control queue's commands in any order, and answer
//! one before it has run it (virtio 1.2 §2.6, §5.7.6). So every display
//! command is fenced, answered only once it has run, and a batch goes in
//! stages: the commands of a stage depend on no other in it, and a stage is
//! sent only once every command before it has been answered. A present's frame
//! is made and backed, then transferred, then switched to, then flushed beside
//! the unreference of the frame it replaced. 3D work has an order of its own
//! (`three_d`).
//!
//! # Capabilities
//!
//! Loading requires [`CapabilityId::DRV_LOAD`]. The process reaches its
//! hardware only through the grants its matched node requested.

#![no_std]
#![feature(allocator_api)]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

#[cfg(freestanding)]
pub mod program;
mod three_d;
mod venus;
pub mod wire;

pub use three_d::{Blob, Completion, Context, Done, NoVenus, Stream, SUBMIT_MAX};
#[cfg(any(test, feature = "test-support"))]
pub use venus::testing;
pub use venus::Venus;

use tairix_abi::display_ipc::DISPLAY_MAX_BUFFERS;
use tairix_abi::driver::display::{
    AllocatedBuffer, BufferId, CursorCaps, DamageRect, Display, DisplayFormat, DisplayMode,
    DisplayPower, HardwareCursor, HostedConsole, Presented, RefreshRate, Serviced,
    MAX_DAMAGE_RECTS,
};
use tairix_abi::driver::dma::DmaSlab;
use tairix_abi::driver::virtio::{VirtioHost, VIRTIO_GPU_DEVICE_ID};
use tairix_abi::seat::ReleaseSurface;
use tairix_abi::{
    CapabilityId, DriverBindKey, DriverError, DriverHandle, DriverHost, HwMatchKey,
    EXACT_BIND_PRIORITY, NANOS_PER_SEC_U64,
};
use tairix_display::{
    copy_rows, frames_budget, BufferIds, BufferMemory, DeviceBuffer, SharedBuffer,
};
use tairix_drvrt::Recorder;
use tairix_inline::ArrayVec;
use tairix_virtio::{
    ChainSegment, Direction, RequestQueue, SplitQueue, Status, Ticket, TicketQueue, Transport,
    VirtioError, TRANSPORT_FEATURES,
};

use three_d::ThreeD;
use wire::{Format, Request};

/// Per-driver `DriverHandle` marker returned by [`register`].
const REGISTER_HANDLE_MARKER: u64 = 0x5647_5055_0000_0001; // "VGPU"

/// The capabilities the driver runs with, which its signed manifest requests:
/// the transport's windows, the buffers and console its device reads, the
/// device interrupt, granting the buffers, the seat's display endpoint, the
/// decisions it records, and publishing its GPU's channel.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::MMIO_MAP,
    CapabilityId::MEM_DMA,
    CapabilityId::IRQ_BIND,
    CapabilityId::SHM,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::LOG_EMIT,
    CapabilityId::HW_EMIT,
];

/// This driver's hardware bind table: a virtio GPU on either transport.
pub const BIND_KEYS: &[DriverBindKey] = &[DriverBindKey::new(
    EXACT_BIND_PRIORITY,
    HwMatchKey::virtio(VIRTIO_GPU_DEVICE_ID),
)];

/// The widest and tallest output the driver drives: a bound on what a device
/// states, which keeps every backing addressable by one memory entry.
pub const SIDE_MAX: u32 = 8192;

/// The pointer image's side: the cursor resource a device shows is exactly
/// this size (virtio 1.2 §5.7.6: it "must be 64x64 in size").
pub const CURSOR_SIDE: u32 = 64;

const CURSOR_STRIDE: usize = CURSOR_SIDE as usize * 4;

const CURSOR_BYTES: u32 = CURSOR_SIDE * CURSOR_SIDE * 4;

/// How long one batch of commands may take before it is failed closed: far
/// past any 2D command, and short of a user noticing a hang.
const COMMAND_TIMEOUT_NS: u64 = NANOS_PER_SEC_U64;

/// Commands one batch carries at most: a fresh frame's creation and backing,
/// a transfer per damage rectangle, the scan-out switch, the unreference of
/// a frame it replaces, and a flush per damage rectangle.
const BATCH_MAX: usize = 2 * MAX_DAMAGE_RECTS + 4;

/// Stages one batch goes in at most: a fresh frame's creation, its backing,
/// its transfers, the scan-out switch, then its flushes.
const STAGES_MAX: usize = 5;

/// Bytes one command's request slot holds: the longest request.
const REQUEST_SLOT: usize = wire::REQUEST_MAX;

/// Bytes one command's answer slot holds: the longest answer that is not a
/// long one.
const RESPONSE_SLOT: usize = wire::CAPSET_INFO_LEN;

const _: () = assert!(wire::MAP_INFO_LEN <= RESPONSE_SLOT);

/// Bytes of one command slot: a request and its answer.
const SLOT_LEN: usize = REQUEST_SLOT + RESPONSE_SLOT;

/// The longest answer the driver reads: display information, an EDID or a
/// capset.
const LONG_LEN: usize = {
    let capset = wire::HEADER_LEN + wire::CAPSET_MAX;
    let mut longest = wire::EDID_LEN;
    if wire::DISPLAY_INFO_LEN > longest {
        longest = wire::DISPLAY_INFO_LEN;
    }
    if capset > longest {
        longest = capset;
    }
    longest
};

/// Descriptors the control queue is programmed with at most: as deep as a
/// device takes it, so many requests are carried at once.
const CONTROL_QUEUE_SIZE: u16 = 256;

/// Command slots at most: every request's chain takes two descriptors.
const SLOTS_MAX: usize = CONTROL_QUEUE_SIZE as usize / 2;

/// Descriptors the display path keeps, a batch's: no work in flight elsewhere
/// can take them, so none holds a display request back.
#[allow(clippy::cast_possible_truncation)] // A few dozen, asserted to fit below.
const DISPLAY_DESCRIPTORS: u16 = (2 * BATCH_MAX) as u16;

const _: () = assert!(2 * BATCH_MAX <= CONTROL_QUEUE_SIZE as usize);

/// Times one service reads the output again for changes raised while it read
/// it: past that, a device raising them without end waits for the next.
const REREADS_PER_SERVICE: usize = 4;

/// Descriptors the cursor queue is programmed with: one command at a time.
const CURSOR_QUEUE_SIZE: u16 = 4;

/// What the driver logs once the console is on the device's screen, which a
/// harness keys a look at that screen on.
pub const CONSOLE_SHOWN_MESSAGE: &str = "display: the console is shown on the virtio GPU";

/// What the driver logs of the host-visible region its node was granted.
pub const HOST_VISIBLE_MESSAGE: &str = "display: the virtio GPU's host-visible region";

/// What the driver logs once it finds the device takes Venus work.
pub const VENUS_MESSAGE: &str = "display: the virtio GPU takes Venus work";

/// What the driver logs once it finds the device takes no Venus work.
pub const NO_VENUS_MESSAGE: &str = "display: the virtio GPU draws in 2D alone";

/// A decision the engine records.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// The kernel console is on the device's screen, hosted at this mode.
    ConsoleShown {
        /// Its width in pixels.
        width: u32,
        /// Its height in pixels.
        height: u32,
    },
    /// The kernel console could not be hosted at the output's mode.
    ConsoleUnhosted {
        /// Why.
        reason: DriverError,
    },
    /// What the seat shows — the console, nothing, or the pointer gone —
    /// could not be shown.
    ShowRefused {
        /// Why.
        reason: DriverError,
    },
    /// The console's newly painted rows could not be shown.
    ConsoleUnshown {
        /// Why.
        reason: DriverError,
    },
    /// The device takes Venus work.
    Venus {
        /// The version of the Venus capset it states.
        version: u32,
    },
    /// The device takes no Venus work: it draws in 2D alone.
    NoVenus {
        /// Why.
        why: NoVenus,
    },
}

/// The kernel console a node hosts, behind a seam.
pub trait ConsoleSource {
    /// Host the console at `width` × `height`, answering where the device
    /// reads it.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn adopt(&mut self, width: u32, height: u32) -> Result<HostedConsole, DriverError>;

    /// Give the console's memory back: the device no longer reads it.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn relinquish(&mut self) -> Result<(), DriverError>;

    /// The rows the console painted since last asked, or `None`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn damage(&mut self) -> Result<Option<DamageRect>, DriverError>;
}

/// The output the driver drives.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Output {
    scanout: u32,
    mode: DisplayMode,
    /// The rate its sink states for a timing of the size it shows.
    refresh: Option<RefreshRate>,
}

/// The resource memory the device reads backs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Backing {
    /// None yet.
    Unmade,
    /// This resource.
    Made(u32),
    /// This resource may exist: the batch that made it went unanswered. It
    /// is unreferenced before the memory is used again, and detached before
    /// the memory is given back.
    Doubtful(u32),
}

impl Backing {
    /// The resource the device may hold the buffer as a backing of.
    const fn resource(self) -> Option<u32> {
        match self {
            Self::Unmade => None,
            Self::Made(resource) | Self::Doubtful(resource) => Some(resource),
        }
    }
}

/// One buffer a presenter fills.
struct Buffer<R> {
    id: BufferId,
    memory: R,
    width: u32,
    height: u32,
    backing: Backing,
    /// The presenter gave it back, and the device has not yet let go of its
    /// backing: held, and counted, until it does.
    given_back: bool,
}

impl<R> Buffer<R> {
    fn len(&self) -> usize {
        self.width as usize * 4 * self.height as usize
    }
}

/// What the scanout shows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Shown {
    /// Nothing.
    Nothing,
    /// The hosted console.
    Console,
    /// A presenter's frame, by its resource and size; `buffer` is `None` once
    /// the presenter gave it back while it was still shown.
    Frame {
        resource: u32,
        size: (u32, u32),
        buffer: Option<BufferId>,
    },
}

/// The kernel console hosted on the device: its resource, and the mode it
/// is painted at.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Hosted {
    resource: u32,
    mode: DisplayMode,
}

/// The kernel console as the driver holds it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Hosting {
    /// Not held.
    Unheld,
    /// Held, and made a resource of.
    Hosted(Hosted),
    /// Held, but the batch that would have made this resource of it went
    /// unanswered: its memory goes back only once the resource is
    /// unreferenced.
    Doubtful(u32),
}

impl Hosting {
    /// The console, where it can be shown.
    const fn hosted(self) -> Option<Hosted> {
        match self {
            Self::Hosted(hosted) => Some(hosted),
            Self::Unheld | Self::Doubtful(_) => None,
        }
    }

    /// The resource the device may hold the console as the backing of.
    const fn resource(self) -> Option<u32> {
        match self {
            Self::Unheld => None,
            Self::Hosted(Hosted { resource, .. }) | Self::Doubtful(resource) => Some(resource),
        }
    }
}

/// The pointer: the driver's own image of it, the resource that image backs,
/// and where it is.
struct Pointer {
    image: DmaSlab,
    resource: Backing,
    at: (i32, i32),
    hot: (u32, u32),
    shown: bool,
}

/// The device's verdict on each command of one batch.
#[derive(Default)]
struct Answers {
    verdicts: ArrayVec<Result<(), DriverError>, BATCH_MAX>,
}

impl Answers {
    /// The answer to the command at `at`.
    fn answer(&self, at: usize) -> Result<(), DriverError> {
        self.verdicts
            .get(at)
            .copied()
            .unwrap_or(Err(DriverError::DeviceFault))
    }

    /// Whether the command at `at` was done.
    fn done(&self, at: usize) -> bool {
        self.answer(at).is_ok()
    }

    /// The first refusal among the answers. The unreference at `retire` of a
    /// resource already gone — a batch that answered late took it — counts
    /// as done.
    fn verdict(&self, retire: Option<usize>) -> Result<(), DriverError> {
        (0..self.verdicts.len()).try_for_each(|at| match self.answer(at) {
            Err(DriverError::NotFound) if retire == Some(at) => Ok(()),
            answer => answer,
        })
    }
}

/// A slot of the command area: a request and its answer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Slot(u16);

/// Where the command area holds each thing, with `slots` command slots.
#[derive(Copy, Clone, Debug)]
struct Layout {
    slots: u16,
}

impl Layout {
    const fn request_at(slot: Slot) -> usize {
        slot.0 as usize * SLOT_LEN
    }

    const fn response_at(slot: Slot) -> usize {
        Self::request_at(slot) + REQUEST_SLOT
    }

    /// Where the one long answer lands.
    const fn long_at(self) -> usize {
        self.slots as usize * SLOT_LEN
    }

    /// Where the cursor queue's one request lies.
    const fn cursor_at(self) -> usize {
        self.long_at() + LONG_LEN
    }

    /// Bytes of the command area.
    const fn len(self) -> usize {
        self.cursor_at() + REQUEST_SLOT
    }
}

/// The command slots no request holds.
struct Slots {
    free: ArrayVec<Slot, SLOTS_MAX>,
}

impl Slots {
    fn new(count: u16) -> Self {
        let mut free = ArrayVec::new();
        for slot in (0..count).rev() {
            let _ = free.try_push(Slot(slot));
        }
        Self { free }
    }

    fn take(&mut self) -> Result<Slot, DriverError> {
        self.free.pop().ok_or(DriverError::Busy)
    }

    fn put(&mut self, slot: Slot) {
        let _ = self.free.try_push(slot);
    }
}

/// A request with the device: its ticket, the slot it is written in, and the
/// fence its answer must carry.
#[derive(Copy, Clone, Debug)]
struct Sent {
    ticket: Ticket,
    slot: Slot,
    fence: u64,
}

/// Where a request's answer lands.
#[derive(Copy, Clone, Debug)]
enum AnswerIn {
    /// Its slot's answer.
    Slot,
    /// The first `len` bytes of the one long answer.
    Long(usize),
}

/// Commands for the device, in stages: a stage's commands depend on no other
/// in it, and each runs only once every command of the stages before it has.
struct Batch {
    requests: ArrayVec<Request, BATCH_MAX>,
    /// Where each stage after the first begins.
    breaks: ArrayVec<usize, { STAGES_MAX - 1 }>,
}

impl Batch {
    fn new() -> Self {
        Self {
            requests: ArrayVec::new(),
            breaks: ArrayVec::new(),
        }
    }

    /// `requests`, each run only once the one before it has.
    fn sequence<const N: usize>(requests: [Request; N]) -> Result<Self, DriverError> {
        let mut batch = Self::new();
        for request in requests {
            batch.then()?;
            batch.push(request)?;
        }
        Ok(batch)
    }

    /// Add `request` to the stage being built.
    fn push(&mut self, request: Request) -> Result<(), DriverError> {
        self.requests
            .try_push(request)
            .map_err(|_| DriverError::LengthOutOfRange)
    }

    /// End the stage being built: what is added next runs after it.
    fn then(&mut self) -> Result<(), DriverError> {
        let at = self.requests.len();
        if at == 0 || self.breaks.last() == Some(&at) {
            return Ok(());
        }
        self.breaks
            .try_push(at)
            .map_err(|_| DriverError::LengthOutOfRange)
    }

    fn len(&self) -> usize {
        self.requests.len()
    }

    fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    /// Each stage, as the range of the batch it holds.
    fn stages(&self) -> impl Iterator<Item = core::ops::Range<usize>> + '_ {
        let starts = core::iter::once(0).chain(self.breaks.iter().copied());
        let ends = self
            .breaks
            .iter()
            .copied()
            .chain(core::iter::once(self.len()));
        starts.zip(ends).map(|(start, end)| start..end)
    }
}

/// The display requests the device did not answer in time.
struct Late {
    /// Those it has yet to: no display request is sent until it has, so none
    /// runs beside one it may still run.
    held: ArrayVec<Sent, BATCH_MAX>,
    /// When it was last reminded of them, on the host's clock.
    reminded_ns: u64,
    /// Whether it has answered any since a frame was last refused for its
    /// silence.
    heard: bool,
}

/// The virtio-gpu engine.
pub struct VirtioGpu<'h, T: Transport, M: BufferMemory, C, L> {
    transport: T,
    host: &'h dyn VirtioHost,
    control: TicketQueue,
    cursor_queue: RequestQueue,
    commands: DmaSlab,
    layout: Layout,
    slots: Slots,
    late: Late,
    /// The device's 3D state, where it takes Venus work.
    three_d: Option<ThreeD>,
    /// The GPU's desk, where its orders are served.
    desk: Option<venus::display::DeskLink<'h, M::Region>>,
    memory: M,
    console: Option<C>,
    log: L,
    edid: bool,
    output: Option<Output>,
    /// The device said its displays changed, and the output has not been
    /// read since.
    reread_owed: bool,
    buffers: ArrayVec<Buffer<M::Region>, DISPLAY_MAX_BUFFERS>,
    held_bytes: usize,
    ids: BufferIds,
    next_resource: u32,
    shown: Shown,
    /// Whether the seat shows text, so the console is shown once hosted.
    text: bool,
    power: DisplayPower,
    hosting: Hosting,
    pointer: Pointer,
    /// The fence the next command carries. One counter serves the device's
    /// timeline and every context ring, so a fence numbered past a command's
    /// was sent after it: a host that compares fences across timelines, as
    /// QEMU's asynchronous fence path does, answers early only what has run.
    fence: u64,
}

/// Driver entry point.
///
/// # Errors
///
/// [`DriverError::PermissionDenied`] if the host did not grant
/// [`CapabilityId::DRV_LOAD`].
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(REGISTER_HANDLE_MARKER)
}

/// A rectangle covering `width` × `height` from the origin.
const fn whole(width: u32, height: u32) -> DamageRect {
    DamageRect {
        x: 0,
        y: 0,
        width_px: width,
        height_px: height,
    }
}

/// Where `rect`'s first pixel lies in a backing `width` pixels wide.
fn offset_of(rect: &DamageRect, width: u32) -> u64 {
    (u64::from(rect.y) * u64::from(width) + u64::from(rect.x)) * 4
}

/// The output a display-information response and the first enabled
/// scanout's `sink` timings name: that scanout, at the size the response
/// states or, failing one, the sink's preferred timing's, at the rate the sink
/// states for a timing of that size — its preferred timing's first.
fn output_of(
    scanouts: &[wire::Scanout; wire::SCANOUTS_MAX],
    sink: &[tairix_edid::Mode],
) -> Option<Output> {
    let (index, scanout) = scanouts
        .iter()
        .enumerate()
        .find(|(_, scanout)| scanout.enabled)?;
    let scanout_id = u32::try_from(index).ok()?;
    let preferred = sink
        .iter()
        .find(|mode| mode.preferred)
        .or_else(|| sink.first());
    let (width, height) = if scanout.width != 0 && scanout.height != 0 {
        (scanout.width, scanout.height)
    } else {
        preferred.map(|mode| mode.timing.active_size())?
    };
    if width == 0 || height == 0 || width > SIDE_MAX || height > SIDE_MAX {
        return None;
    }
    let refresh = preferred.into_iter().chain(sink).find_map(|mode| {
        (mode.timing.active_size() == (width, height))
            .then(|| RefreshRate::of(&mode.timing))
            .flatten()
    });
    Some(Output {
        scanout: scanout_id,
        mode: DisplayMode {
            width_px: width,
            height_px: height,
            stride_bytes: width * 4,
            format: DisplayFormat::Bgra8888,
        },
        refresh,
    })
}

impl<'h, T, M, C, L> VirtioGpu<'h, T, M, C, L>
where
    T: Transport,
    M: BufferMemory,
    M::Region: DeviceBuffer,
    C: ConsoleSource,
    L: Recorder<Record>,
{
    /// Bring the device up: features negotiated, both queues programmed, the
    /// output read, the console, where the node hosts one, shown on it, and
    /// what 3D work the device takes learnt — Venus where it offers it and
    /// the node holds its `host_visible` region of that many bytes.
    ///
    /// # Errors
    ///
    /// The transport's refusal, a device missing a queue, no memory for the
    /// commands, or a device that refused to describe its output.
    pub fn open(
        mut transport: T,
        host: &'h dyn VirtioHost,
        memory: M,
        console: Option<C>,
        log: L,
        host_visible: Option<u64>,
    ) -> Result<Self, DriverError> {
        let negotiated = tairix_virtio::negotiate::<_, DriverError>(
            &mut transport,
            || host.device_quiesced(),
            |offered| Ok(offered & (TRANSPORT_FEATURES | wire::FEATURE_EDID | three_d::FEATURES)),
        )?;
        if transport.num_queues() <= wire::CURSOR_QUEUE {
            return Err(DriverError::DeviceFault);
        }
        let program = |transport: &mut T, index, size, needed| {
            SplitQueue::new(transport, host, index, size, needed)
                .map_err(VirtioError::as_driver_error)
        };
        let control = program(
            &mut transport,
            wire::CONTROL_QUEUE,
            CONTROL_QUEUE_SIZE,
            DISPLAY_DESCRIPTORS,
        )?;
        let layout = Layout {
            slots: control.size() / 2,
        };
        let control = TicketQueue::new(control).map_err(VirtioError::as_driver_error)?;
        let cursor_queue = RequestQueue::new(program(
            &mut transport,
            wire::CURSOR_QUEUE,
            CURSOR_QUEUE_SIZE,
            1,
        )?);
        let commands = host.alloc_dma_zeroed(layout.len())?;
        let image = host.alloc_dma_zeroed(CURSOR_BYTES as usize)?;
        transport.set_status(negotiated.status.with(Status::DRIVER_OK));
        let mut gpu = Self {
            transport,
            host,
            control,
            cursor_queue,
            commands,
            layout,
            slots: Slots::new(layout.slots),
            late: Late {
                held: ArrayVec::new(),
                reminded_ns: 0,
                heard: false,
            },
            three_d: None,
            desk: None,
            memory,
            console,
            log,
            edid: negotiated.features & wire::FEATURE_EDID != 0,
            output: None,
            reread_owed: false,
            buffers: ArrayVec::new(),
            held_bytes: 0,
            ids: BufferIds::new(),
            next_resource: 0,
            shown: Shown::Nothing,
            text: true,
            power: DisplayPower::On,
            hosting: Hosting::Unheld,
            pointer: Pointer {
                image,
                resource: Backing::Unmade,
                at: (0, 0),
                hot: (0, 0),
                shown: false,
            },
            fence: 1,
        };
        gpu.take_display_events();
        gpu.output = gpu.read_output()?;
        gpu.host_console();
        if gpu.hosting.hosted().is_some() {
            gpu.show_or_record(Shown::Console);
        }
        gpu.offer_venus(negotiated.features, host_visible);
        Ok(gpu)
    }

    /// Show `what`, recording a refusal, and that the console is shown.
    fn show_or_record(&mut self, what: Shown) {
        match self.show(what) {
            Ok(()) => self.note_console_shown(),
            Err(reason) => self.log.record(Record::ShowRefused { reason }),
        }
    }

    /// Record that the console is on the screen, where it is.
    fn note_console_shown(&mut self) {
        if let (Shown::Console, Some(hosted), DisplayPower::On) =
            (self.shown, self.hosting.hosted(), self.power)
        {
            self.log.record(Record::ConsoleShown {
                width: hosted.mode.width_px,
                height: hosted.mode.height_px,
            });
        }
    }

    /// Clear the display events the device has raised, answering whether it
    /// had.
    fn take_display_events(&mut self) -> bool {
        let raised = self.transport.read_config_u32(wire::CONFIG_EVENTS_READ) & wire::EVENT_DISPLAY;
        if raised != 0 {
            self.transport
                .write_config_u32(wire::CONFIG_EVENTS_CLEAR, raised);
        }
        raised != 0
    }

    /// Publish `batch`, each command fenced in a slot of its own, a stage at
    /// a time, waiting for each stage's own answers.
    ///
    /// A command the device refuses does not stop the stages after it: the
    /// answers say what was done. A command the device does not answer in
    /// time keeps its slot, and no display request is sent until the device
    /// answers it; no other work waits on it.
    ///
    /// # Errors
    ///
    /// A display request still unanswered from before, the queue's refusal,
    /// or a device that did not answer in time. [`DriverError::DeviceFault`]
    /// for an answer without its command's fence.
    fn submit(&mut self, batch: &Batch) -> Result<Answers, DriverError> {
        self.settle_display()?;
        let first = self.take_fences(batch.len());
        let mut answers = Answers::default();
        for stage in batch.stages() {
            let mut sent: ArrayVec<Sent, BATCH_MAX> = ArrayVec::new();
            let mut tickets: ArrayVec<Ticket, BATCH_MAX> = ArrayVec::new();
            let mut published = Ok(());
            for at in stage {
                match self.send(
                    &batch.requests[at],
                    first.wrapping_add(at as u64),
                    AnswerIn::Slot,
                ) {
                    Ok(one) => {
                        let _ = sent.try_push(one);
                        let _ = tickets.try_push(one.ticket);
                    }
                    Err(refused) => {
                        published = Err(refused);
                        break;
                    }
                }
            }
            if !sent.is_empty() {
                self.control.kick(&mut self.transport);
            }
            let waited = published.and_then(|()| {
                self.control
                    .wait(&mut self.transport, self.host, &tickets, COMMAND_TIMEOUT_NS)
            });
            let mut unfenced = false;
            for one in sent {
                let Some(written) = self.answered(one) else {
                    continue;
                };
                let at = Layout::response_at(one.slot);
                let response = &self.commands.as_bytes()[at..at + said(written, RESPONSE_SLOT)];
                unfenced |= wire::fenced(response, one.fence).is_err();
                let _ = answers.verdicts.try_push(wire::ok_nodata(response));
                self.slots.put(one.slot);
            }
            waited?;
            if unfenced {
                return Err(DriverError::DeviceFault);
            }
        }
        self.take_3d_answers();
        Ok(answers)
    }

    /// Run `batch` and read the device's verdict on it.
    fn run(&mut self, batch: &Batch) -> Result<(), DriverError> {
        self.submit(batch)?.verdict(None)
    }

    /// Take the fences the next `count` commands carry, answering the first.
    fn take_fences(&mut self, count: usize) -> u64 {
        let first = self.fence;
        self.fence = first.wrapping_add(count as u64);
        first
    }

    /// The fence a command carries next, taken.
    fn take_fence(&mut self) -> u64 {
        self.take_fences(1)
    }

    /// Write `request`, fenced with `fence`, into a free slot and publish it,
    /// its answer landing `answer_in`; the device is not yet notified.
    ///
    /// # Errors
    ///
    /// [`DriverError::Busy`] for no free slot or descriptors, else the
    /// queue's refusal.
    fn send(
        &mut self,
        request: &Request,
        fence: u64,
        answer_in: AnswerIn,
    ) -> Result<Sent, DriverError> {
        let slot = self.slots.take()?;
        let ticket = self.publish(
            slot,
            request,
            |header| wire::fence(header, fence),
            None,
            answer_in,
        );
        match ticket {
            Ok(ticket) => Ok(Sent {
                ticket,
                slot,
                fence,
            }),
            Err(refused) => {
                self.slots.put(slot);
                Err(refused)
            }
        }
    }

    /// Write `request` into `slot`, fence it with `fence`, and publish it with
    /// `stream` between it and its answer, which lands `answer_in`.
    ///
    /// # Errors
    ///
    /// The queue's refusal.
    fn publish(
        &mut self,
        slot: Slot,
        request: &Request,
        fence: impl FnOnce(&mut [u8; wire::HEADER_LEN]),
        stream: Option<ChainSegment>,
        answer_in: AnswerIn,
    ) -> Result<Ticket, DriverError> {
        let bytes = request.as_bytes();
        let at = Layout::request_at(slot);
        let (answer_at, answer_len) = match answer_in {
            AnswerIn::Slot => (Layout::response_at(slot), RESPONSE_SLOT),
            AnswerIn::Long(len) => (self.layout.long_at(), len),
        };
        let area = self.commands.as_bytes_mut();
        let written = &mut area[at..at + REQUEST_SLOT];
        written[..bytes.len()].copy_from_slice(bytes);
        fence(header_of(written)?);
        area[answer_at..answer_at + answer_len].fill(0);
        let mut chain: ArrayVec<ChainSegment, 3> = ArrayVec::new();
        let _ = chain.try_push(self.segment(at, bytes.len(), Direction::DeviceRead)?);
        if let Some(stream) = stream {
            let _ = chain.try_push(stream);
        }
        let _ = chain.try_push(self.segment(answer_at, answer_len, Direction::DeviceWrite)?);
        self.control.publish(&chain)
    }

    /// The bytes the device says it wrote into display request `sent`'s answer
    /// once it has answered, the answer then the caller's to read and the slot
    /// the caller's to free; one the device still holds is kept with it until
    /// it answers.
    fn answered(&mut self, sent: Sent) -> Option<u32> {
        match self.control.retire(sent.ticket) {
            Ok(written) => Some(written),
            Err(DriverError::Busy) => {
                if self.late.held.is_empty() {
                    self.late.reminded_ns = self.host.now_ns();
                }
                let _ = self.late.held.try_push(sent);
                None
            }
            // A ticket the queue no longer carries names nothing to take back.
            Err(_) => None,
        }
    }

    /// Take back the display requests the device has answered since a batch
    /// left them with it; while one is still out, no display request is
    /// sent.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceOffline`] while one is still with the device,
    /// which is reminded of them at most once a command's budget; the queue's
    /// refusal of an answer it had no right to post.
    fn settle_display(&mut self) -> Result<(), DriverError> {
        if self.late.held.is_empty() {
            return Ok(());
        }
        self.control.drain()?;
        let mut at = 0;
        while let Some(&sent) = self.late.held.get(at) {
            match self.control.retire(sent.ticket) {
                Ok(_) => {
                    self.slots.put(sent.slot);
                    self.late.held.swap_remove(at);
                    self.late.heard = true;
                }
                Err(DriverError::Busy) => at += 1,
                Err(_) => {
                    self.late.held.swap_remove(at);
                }
            }
        }
        self.take_3d_answers();
        if self.late.held.is_empty() {
            return Ok(());
        }
        let now = self.host.now_ns();
        if now.saturating_sub(self.late.reminded_ns) >= COMMAND_TIMEOUT_NS {
            self.late.reminded_ns = now;
            self.control.kick(&mut self.transport);
        }
        Err(DriverError::DeviceOffline)
    }

    /// `backing` with any doubt settled: a resource an unanswered batch may
    /// have made is unreferenced, and an answer of any kind means it no
    /// longer exists.
    ///
    /// # Errors
    ///
    /// A device that does not answer: the doubt stands.
    fn settled(&mut self, backing: Backing) -> Result<Backing, DriverError> {
        match backing {
            Backing::Doubtful(resource) => {
                self.submit(&Batch::sequence([wire::resource_unref(resource)])?)?;
                Ok(Backing::Unmade)
            }
            known => Ok(known),
        }
    }

    /// The segment over `len` bytes of the command area at `offset`.
    fn segment(
        &self,
        offset: usize,
        len: usize,
        direction: Direction,
    ) -> Result<ChainSegment, DriverError> {
        Ok(ChainSegment {
            device_addr: self
                .commands
                .device_addr_at(offset, len)
                .ok_or(DriverError::LengthOutOfRange)?,
            len: u32::try_from(len).map_err(|_| DriverError::LengthOutOfRange)?,
            direction,
        })
    }

    /// Send `request`, whose answer is up to `len` bytes, and answer those
    /// bytes.
    fn ask(&mut self, request: &Request, len: usize) -> Result<&[u8], DriverError> {
        self.settle_display()?;
        let fence = self.take_fence();
        let sent = self.send(request, fence, AnswerIn::Long(len))?;
        self.control.kick(&mut self.transport);
        let waited = self.control.wait(
            &mut self.transport,
            self.host,
            &[sent.ticket],
            COMMAND_TIMEOUT_NS,
        );
        let Some(written) = self.answered(sent) else {
            return Err(waited.err().unwrap_or(DriverError::DeviceOffline));
        };
        self.slots.put(sent.slot);
        let long = self.layout.long_at();
        let answer = &self.commands.as_bytes()[long..long + said(written, len)];
        wire::fenced(answer, fence)?;
        Ok(answer)
    }

    /// The output the device describes now.
    fn read_output(&mut self) -> Result<Option<Output>, DriverError> {
        let scanouts =
            wire::display_info(self.ask(&wire::get_display_info(), wire::DISPLAY_INFO_LEN)?)?;
        let sink = match scanouts.iter().position(|scanout| scanout.enabled) {
            Some(index) if self.edid => {
                self.sink(u32::try_from(index).map_err(|_| DriverError::DeviceFault)?)
            }
            _ => None,
        };
        Ok(output_of(
            &scanouts,
            sink.as_ref().map_or(&[], |edid| edid.modes.as_slice()),
        ))
    }

    /// Scanout `scanout`'s sink as its EDID describes it, or `None` where it
    /// offers none the driver can read.
    fn sink(&mut self, scanout: u32) -> Option<tairix_edid::Edid> {
        let response = self.ask(&wire::get_edid(scanout), wire::EDID_LEN).ok()?;
        tairix_edid::Edid::parse(wire::edid(response).ok()?).ok()
    }

    /// A resource id no live resource carries.
    fn fresh_resource(&mut self) -> u32 {
        loop {
            // A presenter's resources keep below the blobs'.
            self.next_resource = match self.next_resource.checked_add(1) {
                Some(next) if next < three_d::BLOB_RESOURCES => next,
                _ => 1,
            };
            let id = self.next_resource;
            let in_use = self
                .buffers
                .iter()
                .any(|buffer| buffer.backing.resource() == Some(id))
                || self.hosting.resource() == Some(id)
                || self.pointer.resource.resource() == Some(id)
                || matches!(self.shown, Shown::Frame { resource, .. } if resource == id);
            if !in_use {
                return id;
            }
        }
    }

    /// Host the console at the output's mode where it is not, recording a
    /// refusal.
    fn host_console(&mut self) {
        if self.hosting.hosted().is_some() {
            return;
        }
        // A resource an unanswered batch may have made of it goes first.
        if let Err(reason) = self.unhost_console() {
            self.log.record(Record::ConsoleUnhosted { reason });
            return;
        }
        let (Some(output), Some(console)) = (self.output, self.console.as_mut()) else {
            return;
        };
        let (width, height) = (output.mode.width_px, output.mode.height_px);
        let adopted = match console.adopt(width, height) {
            Ok(adopted) => adopted,
            Err(reason) => {
                self.log.record(Record::ConsoleUnhosted { reason });
                return;
            }
        };
        // The device reads a backing's rows a resource's width apart.
        let len = u32::try_from(u64::from(adopted.stride_bytes) * u64::from(height))
            .ok()
            .filter(|_| adopted.stride_bytes == width * 4);
        let Some(len) = len else {
            // The device was never told of it, so it goes straight back.
            let _ = console.relinquish();
            self.log.record(Record::ConsoleUnhosted {
                reason: DriverError::LengthOutOfRange,
            });
            return;
        };
        let resource = self.fresh_resource();
        let made = Batch::sequence([
            wire::resource_create_2d(resource, Format::B8G8R8X8, width, height),
            wire::attach_backing(resource, adopted.device_addr, len),
        ])
        .and_then(|batch| self.run(&batch));
        if let Err(reason) = made {
            self.hosting = Hosting::Doubtful(resource);
            // Settled now if the device answers, else before it is next hosted.
            let _ = self.unhost_console();
            self.log.record(Record::ConsoleUnhosted { reason });
            return;
        }
        self.hosting = Hosting::Hosted(Hosted {
            resource,
            mode: DisplayMode {
                stride_bytes: adopted.stride_bytes,
                ..output.mode
            },
        });
    }

    /// Take the console off the device and give its memory back, once the
    /// device has let it go.
    fn unhost_console(&mut self) -> Result<(), DriverError> {
        let resource = match self.hosting {
            Hosting::Unheld => return Ok(()),
            Hosting::Hosted(hosted) => {
                if self.shown == Shown::Console {
                    self.show(Shown::Nothing)?;
                }
                hosted.resource
            }
            Hosting::Doubtful(resource) => resource,
        };
        // An answer of any kind means the device has let the backing go.
        self.submit(&Batch::sequence([
            wire::detach_backing(resource),
            wire::resource_unref(resource),
        ])?)?;
        self.hosting = Hosting::Unheld;
        self.console
            .as_mut()
            .map_or(Ok(()), ConsoleSource::relinquish)
    }

    /// Have the scanout show `what`: the console brought up to date first, a
    /// frame as its resource last held it, and a frame given back and no
    /// longer shown unreferenced.
    fn show(&mut self, what: Shown) -> Result<(), DriverError> {
        let mut batch = Batch::new();
        if let Some(output) = self.output.filter(|_| self.power == DisplayPower::On) {
            self.scan_out(&mut batch, output, what)?;
        }
        let retire = self.retire_shown(&mut batch, what)?;
        if !batch.is_empty() {
            self.submit(&batch)?.verdict(retire)?;
        }
        self.shown = what;
        Ok(())
    }

    /// Add to `batch` what has `output`'s scanout show `what`, each at its
    /// own size: a frame of an output that has since moved stays shown until
    /// its presenter presents one of the new size. The batch is left in the
    /// stage after the switch.
    fn scan_out(&self, batch: &mut Batch, output: Output, what: Shown) -> Result<(), DriverError> {
        match what {
            Shown::Nothing => {
                batch.push(wire::set_scanout(output.scanout, 0, &whole(0, 0)))?;
                batch.then()
            }
            Shown::Console => {
                let hosted = self.hosting.hosted().ok_or(DriverError::NotFound)?;
                let area = whole(hosted.mode.width_px, hosted.mode.height_px);
                batch.push(wire::transfer_to_host_2d(hosted.resource, &area, 0))?;
                batch.then()?;
                batch.push(wire::set_scanout(output.scanout, hosted.resource, &area))?;
                batch.then()?;
                batch.push(wire::resource_flush(hosted.resource, &area))
            }
            Shown::Frame {
                resource,
                size: (width, height),
                ..
            } => {
                let area = whole(width, height);
                batch.push(wire::set_scanout(output.scanout, resource, &area))?;
                batch.then()?;
                batch.push(wire::resource_flush(resource, &area))
            }
        }
    }

    /// Add to `batch` the unreference of a given-back frame `next` replaces,
    /// answering where in the batch it lies.
    fn retire_shown(&self, batch: &mut Batch, next: Shown) -> Result<Option<usize>, DriverError> {
        if let Shown::Frame {
            resource,
            buffer: None,
            ..
        } = self.shown
        {
            if next != self.shown {
                batch.push(wire::resource_unref(resource))?;
                return Ok(Some(batch.len() - 1));
            }
        }
        Ok(None)
    }

    /// Read the output again after the device said its displays changed,
    /// and follow it.
    fn reread_output(&mut self) -> Result<(), DriverError> {
        let before = self.output;
        match self.read_output() {
            Ok(output) => {
                self.output = output;
                // A rate alone is the display service's to read; the device
                // is told nothing new.
                let shown = |output: Option<Output>| output.map(|o| (o.scanout, o.mode));
                if shown(output) == shown(before) {
                    return Ok(());
                }
                self.follow(before)
            }
            Err(err) => {
                self.output = None;
                Err(err)
            }
        }
    }

    /// Take the scanout the output left dark, and bring the console to the
    /// output's new mode.
    fn follow(&mut self, before: Option<Output>) -> Result<(), DriverError> {
        let lit = self.power == DisplayPower::On;
        let left =
            before.filter(|old| lit && self.output.is_none_or(|new| new.scanout != old.scanout));
        if let Some(old) = left {
            self.run(&Batch::sequence([wire::set_scanout(
                old.scanout,
                0,
                &whole(0, 0),
            )])?)?;
        }
        let Some(output) = self.output else {
            return Ok(());
        };
        let moved = self.hosting.hosted().is_some_and(|hosted| {
            (hosted.mode.width_px, hosted.mode.height_px)
                != (output.mode.width_px, output.mode.height_px)
        });
        if moved {
            self.unhost_console()?;
        }
        self.host_console();
        let hosted = self.hosting.hosted().is_some();
        let next = match self.shown {
            Shown::Nothing if self.text && hosted => Shown::Console,
            Shown::Console if !hosted => Shown::Nothing,
            shown => shown,
        };
        self.show(next)?;
        self.note_console_shown();
        Ok(())
    }

    /// Show the console's newly painted rows, if it is shown.
    fn show_console_rows(&mut self) {
        // Only a console this driver holds owes it rows. One held at all is
        // drained whether or not it can be shown: its rows wake the driver
        // for as long as they are owed.
        if self.hosting == Hosting::Unheld {
            return;
        }
        let Some(console) = self.console.as_mut() else {
            return;
        };
        let rows = match console.damage() {
            Ok(Some(rows)) => rows,
            Ok(None) => return,
            Err(reason) => {
                self.log.record(Record::ConsoleUnshown { reason });
                return;
            }
        };
        // Rows painted while the console is hidden are brought up when it is
        // shown again, whole.
        let (Some(hosted), Shown::Console, DisplayPower::On) =
            (self.hosting.hosted(), self.shown, self.power)
        else {
            return;
        };
        if let Err(reason) = DamageRect::validate_list(core::slice::from_ref(&rows), &hosted.mode) {
            self.log.record(Record::ConsoleUnshown { reason });
            return;
        }
        let offset = offset_of(&rows, hosted.mode.width_px);
        let shown = Batch::sequence([
            wire::transfer_to_host_2d(hosted.resource, &rows, offset),
            wire::resource_flush(hosted.resource, &rows),
        ])
        .and_then(|batch| self.run(&batch));
        if let Err(reason) = shown {
            self.log.record(Record::ConsoleUnshown { reason });
        }
    }

    fn buffer_at(&self, id: BufferId) -> Result<usize, DriverError> {
        self.buffers
            .iter()
            .position(|buffer| buffer.id == id && !buffer.given_back)
            .ok_or(DriverError::NotFound)
    }

    /// Let go of every buffer given back whose backing the device has let go
    /// of; one that does not answer stays held, since the device may read it.
    fn release_given_back(&mut self) {
        let mut at = 0;
        while let Some((given_back, backing)) = self
            .buffers
            .get(at)
            .map(|buffer| (buffer.given_back, buffer.backing))
        {
            if given_back && self.release_backing(backing) {
                if let Some(buffer) = self.buffers.swap_remove(at) {
                    self.held_bytes = self.held_bytes.saturating_sub(buffer.len());
                }
            } else {
                at += 1;
            }
        }
    }

    /// Have the device let go of the resource `backing` names, answering
    /// whether it has: an answer of any kind means it no longer reads the
    /// memory. A shown frame keeps its resource, detached.
    fn release_backing(&mut self, backing: Backing) -> bool {
        let Some(resource) = backing.resource() else {
            return true;
        };
        let shown = matches!(self.shown, Shown::Frame { resource: on, .. } if on == resource);
        let batch = if shown {
            Batch::sequence([wire::detach_backing(resource)])
        } else {
            Batch::sequence([
                wire::detach_backing(resource),
                wire::resource_unref(resource),
            ])
        };
        batch.is_ok_and(|batch| self.submit(&batch).is_ok())
    }

    /// Send `request` on the cursor queue.
    fn cursor_command(&mut self, request: &Request) -> Result<(), DriverError> {
        self.cursor_queue.settle(&mut self.transport, self.host)?;
        let bytes = request.as_bytes();
        let at = self.layout.cursor_at();
        self.commands.as_bytes_mut()[at..at + bytes.len()].copy_from_slice(bytes);
        let chain = [self.segment(at, bytes.len(), Direction::DeviceRead)?];
        self.cursor_queue
            .submit_and_wait(&mut self.transport, self.host, &chain, COMMAND_TIMEOUT_NS)
            .map(|_| ())
    }

    /// The pointer's position as the device takes it: the hot spot's, its
    /// coordinates two's-complement words, which QEMU's device reads as signed.
    const fn position(&self) -> (u32, u32) {
        (
            self.pointer.at.0.cast_unsigned(),
            self.pointer.at.1.cast_unsigned(),
        )
    }

    /// The scanout the pointer is drawn on.
    fn pointer_scanout(&self) -> u32 {
        self.output.map_or(0, |output| output.scanout)
    }

    /// The resource the pointer image backs, made the first time it is
    /// needed.
    fn pointer_resource(&mut self) -> Result<u32, DriverError> {
        self.pointer.resource = self.settled(self.pointer.resource)?;
        if let Backing::Made(resource) = self.pointer.resource {
            return Ok(resource);
        }
        let resource = self.fresh_resource();
        let image = self.pointer.image.device_addr();
        let made = Batch::sequence([
            wire::resource_create_2d(resource, Format::B8G8R8A8, CURSOR_SIDE, CURSOR_SIDE),
            wire::attach_backing(resource, image, CURSOR_BYTES),
        ])
        .and_then(|batch| self.run(&batch));
        if let Err(reason) = made {
            let doubt = Backing::Doubtful(resource);
            self.pointer.resource = self.settled(doubt).unwrap_or(doubt);
            return Err(reason);
        }
        self.pointer.resource = Backing::Made(resource);
        Ok(resource)
    }

    /// Show frame `id`, of which `damage` changed, as [`Display::present`].
    ///
    /// # Errors
    ///
    /// Its own, but [`DriverError::DeviceOffline`] for every command the device
    /// did not answer in time, whether or not it has answered any since.
    fn show_buffer(
        &mut self,
        id: BufferId,
        damage: &[DamageRect],
    ) -> Result<Presented, DriverError> {
        let output = self.output.ok_or(DriverError::Stale)?;
        DamageRect::validate_list(damage, &output.mode)?;
        let at = self.buffer_at(id)?;
        let buffer = &self.buffers[at];
        if (buffer.width, buffer.height) != (output.mode.width_px, output.mode.height_px) {
            return Err(DriverError::Stale);
        }
        let (width, height, held) = (buffer.width, buffer.height, buffer.backing);
        let backing = self.settled(held)?;
        self.buffers[at].backing = backing;
        let full = whole(width, height);
        let (fresh, resource) = match backing {
            Backing::Made(resource) => (false, resource),
            Backing::Unmade | Backing::Doubtful(_) => (true, self.fresh_resource()),
        };
        let buffer = &self.buffers[at];
        let next = Shown::Frame {
            resource,
            size: (width, height),
            buffer: Some(id),
        };
        let switching = self.shown != next;
        let lit = self.power == DisplayPower::On;
        let mut batch = Batch::new();
        let whole_frame = [full];
        let rects = if fresh { &whole_frame[..] } else { damage };
        let made_at = fresh.then_some(batch.len());
        if fresh {
            let len = u32::try_from(buffer.len()).map_err(|_| DriverError::LengthOutOfRange)?;
            batch.push(wire::resource_create_2d(
                resource,
                Format::B8G8R8X8,
                width,
                height,
            ))?;
            batch.then()?;
            batch.push(wire::attach_backing(
                resource,
                buffer.memory.device_addr(),
                len,
            ))?;
            batch.then()?;
        }
        for rect in rects {
            batch.push(wire::transfer_to_host_2d(
                resource,
                rect,
                offset_of(rect, width),
            ))?;
        }
        batch.then()?;
        let scanned_at = (lit && switching).then_some(batch.len());
        if lit && switching {
            batch.push(wire::set_scanout(output.scanout, resource, &full))?;
            batch.then()?;
        }
        let retire = if switching {
            self.retire_shown(&mut batch, next)?
        } else {
            None
        };
        if lit {
            for rect in if switching { &whole_frame[..] } else { rects } {
                batch.push(wire::resource_flush(resource, rect))?;
            }
        }
        // Each command is taken at its own answer, so what the device did is
        // what is kept: a resource made is kept, and a frame put on the scanout
        // is the one shown, whatever else the batch refused.
        let (made, scanned, verdict) = match self.submit(&batch) {
            Ok(answers) => (
                made_at.is_none_or(|at| answers.done(at) && answers.done(at + 1)),
                scanned_at.is_none_or(|at| answers.done(at)),
                answers.verdict(retire),
            ),
            Err(unanswered) => (false, false, Err(unanswered)),
        };
        if made {
            self.buffers[at].backing = Backing::Made(resource);
        } else if fresh {
            // The batch may have made the resource and attached the backing.
            let doubt = Backing::Doubtful(resource);
            self.buffers[at].backing = self.settled(doubt).unwrap_or(doubt);
        }
        if switching && scanned && (made || !fresh) {
            self.shown = next;
            self.text = false;
        }
        verdict.map(|()| Presented::Shown)
    }
}

/// Bytes of an answer of up to `len` the device says it wrote `written` of:
/// none past what it wrote is read as its answer.
fn said(written: u32, len: usize) -> usize {
    usize::try_from(written).map_or(len, |written| written.min(len))
}

/// The header of the request written at the start of `slot`.
fn header_of(slot: &mut [u8]) -> Result<&mut [u8; wire::HEADER_LEN], DriverError> {
    slot.get_mut(..wire::HEADER_LEN)
        .and_then(|header| <&mut [u8; wire::HEADER_LEN]>::try_from(header).ok())
        .ok_or(DriverError::LengthOutOfRange)
}

impl<T, M, C, L> Display for VirtioGpu<'_, T, M, C, L>
where
    T: Transport,
    M: BufferMemory,
    M::Region: DeviceBuffer,
    C: ConsoleSource,
    L: Recorder<Record>,
{
    fn output(&self) -> Option<DisplayMode> {
        self.output.map(|output| output.mode)
    }

    fn refresh(&self) -> Option<RefreshRate> {
        self.output.and_then(|output| output.refresh)
    }

    fn service_events(&mut self) -> Result<Serviced, DriverError> {
        self.transport.ack_interrupt();
        // Taking the cursor queue's last answer clears the one interrupt, so
        // the control queue's are taken after it.
        let _ = self.cursor_queue.settle(&mut self.transport, self.host);
        let _ = self.control.drain();
        let _ = self.settle_display();
        self.release_given_back();
        self.show_console_rows();
        // Once nothing else waits: a wait may have taken the interrupt of a
        // change. One raised while the output is read is read again; a read
        // that failed is owed to the next service.
        let mut moved = Ok(());
        for _ in 0..REREADS_PER_SERVICE {
            self.reread_owed |= self.take_display_events();
            if !self.reread_owed {
                break;
            }
            moved = self.reread_output();
            if moved.is_err() {
                break;
            }
            self.reread_owed = false;
        }
        // Last: each wait above may have taken the interrupt a 3D answer
        // raised, and the loop parks on that interrupt next.
        self.take_3d_answers();
        self.serve_desk();
        moved.map(|()| Serviced::default())
    }

    fn requests_take_wakes(&self) -> bool {
        // Every command waits on the one interrupt a display event raises too.
        true
    }

    fn frame_count(&self) -> u32 {
        // The device copies each present out of the frame before the call
        // returns.
        1
    }

    fn alloc_buffer(
        &mut self,
        width_px: u32,
        height_px: u32,
    ) -> Result<AllocatedBuffer, DriverError> {
        let mode = self.output.ok_or(DriverError::Stale)?.mode;
        if width_px == 0 || height_px == 0 || width_px > mode.width_px || height_px > mode.height_px
        {
            return Err(DriverError::LengthOutOfRange);
        }
        let stride_bytes = width_px * 4;
        let len = stride_bytes as usize * height_px as usize;
        let held = self
            .held_bytes
            .checked_add(len)
            .ok_or(DriverError::NoSpace)?;
        if self.buffers.is_full() || held > frames_budget(&mode).unwrap_or(0) {
            return Err(DriverError::NoSpace);
        }
        let taken = &self.buffers;
        let id = self
            .ids
            .mint(|id| taken.iter().any(|buffer| buffer.id == id))
            .ok_or(DriverError::NoSpace)?;
        let memory = self.memory.create(len)?;
        let region = memory.id();
        self.buffers
            .try_push(Buffer {
                id,
                memory,
                width: width_px,
                height: height_px,
                backing: Backing::Unmade,
                given_back: false,
            })
            .map_err(|_| DriverError::NoSpace)?;
        self.held_bytes = held;
        Ok(AllocatedBuffer {
            id,
            region,
            stride_bytes,
        })
    }

    fn free_buffer(&mut self, id: BufferId) -> Result<(), DriverError> {
        let at = self.buffer_at(id)?;
        // A shown frame keeps its resource, and the device its copy, until
        // something else is shown.
        if let Shown::Frame { buffer, .. } = &mut self.shown {
            if *buffer == Some(id) {
                *buffer = None;
            }
        }
        self.buffers[at].given_back = true;
        self.release_given_back();
        Ok(())
    }

    fn present(&mut self, id: BufferId, damage: &[DamageRect]) -> Result<Presented, DriverError> {
        let shown = self.show_buffer(id, damage);
        let heard = core::mem::take(&mut self.late.heard);
        match shown {
            Err(DriverError::DeviceOffline) if heard => Err(DriverError::Busy),
            shown => shown,
        }
    }

    fn released(&mut self, surface: ReleaseSurface) {
        if self.pointer.shown {
            self.pointer.shown = false;
            let hide = wire::update_cursor(self.pointer_scanout(), self.position(), 0, (0, 0));
            if let Err(reason) = self.cursor_command(&hide) {
                self.log.record(Record::ShowRefused { reason });
            }
        }
        self.text = surface == ReleaseSurface::Text;
        let next = if self.text && self.hosting.hosted().is_some() {
            Shown::Console
        } else {
            Shown::Nothing
        };
        self.show_or_record(next);
    }

    fn set_power(&mut self, power: DisplayPower) -> Result<(), DriverError> {
        if power == self.power {
            return Ok(());
        }
        let Some(output) = self.output else {
            self.power = power;
            return Ok(());
        };
        match power {
            DisplayPower::Off => {
                self.run(&Batch::sequence([wire::set_scanout(
                    output.scanout,
                    0,
                    &whole(0, 0),
                )])?)?;
                self.power = power;
                Ok(())
            }
            DisplayPower::On => {
                self.power = power;
                let shown = self.shown;
                self.show(shown)
                    .inspect_err(|_| self.power = DisplayPower::Off)
            }
        }
    }

    fn hardware_cursor(&mut self) -> Option<&mut dyn HardwareCursor> {
        Some(self)
    }
}

impl<T, M, C, L> HardwareCursor for VirtioGpu<'_, T, M, C, L>
where
    T: Transport,
    M: BufferMemory,
    M::Region: DeviceBuffer,
    C: ConsoleSource,
    L: Recorder<Record>,
{
    fn cursor_caps(&self) -> CursorCaps {
        CursorCaps {
            max_width_px: CURSOR_SIDE,
            max_height_px: CURSOR_SIDE,
        }
    }

    fn set_cursor(&mut self, id: BufferId, hot_x: u32, hot_y: u32) -> Result<(), DriverError> {
        let at = self.buffer_at(id)?;
        let buffer = &self.buffers[at];
        let (width, height) = (buffer.width, buffer.height);
        if width > CURSOR_SIDE || height > CURSOR_SIDE || hot_x >= width || hot_y >= height {
            return Err(DriverError::LengthOutOfRange);
        }
        // A transfer the device has not answered may still be reading the
        // image.
        self.settle_display()?;
        let buffer = &self.buffers[at];
        // The image is the driver's own once copied, so the presenter may
        // draw the next into its buffer at once.
        let image = self.pointer.image.as_bytes_mut();
        image.fill(0);
        buffer.memory.with_bytes(|source| {
            copy_rows(
                source,
                width as usize * 4,
                image,
                CURSOR_STRIDE,
                width as usize * 4,
                height as usize,
            )
        })?;
        let resource = self.pointer_resource()?;
        // Fenced, so the image is in the resource before the cursor queue
        // names it.
        self.run(&Batch::sequence([wire::transfer_to_host_2d(
            resource,
            &whole(CURSOR_SIDE, CURSOR_SIDE),
            0,
        )])?)?;
        let show = wire::update_cursor(
            self.pointer_scanout(),
            self.position(),
            resource,
            (hot_x, hot_y),
        );
        self.cursor_command(&show)?;
        self.pointer.hot = (hot_x, hot_y);
        self.pointer.shown = true;
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> Result<(), DriverError> {
        self.pointer.at = (x, y);
        if !self.pointer.shown {
            return Ok(());
        }
        let moved = wire::move_cursor(
            self.pointer_scanout(),
            self.position(),
            self.pointer.resource.resource().unwrap_or(0),
            self.pointer.hot,
        );
        self.cursor_command(&moved)
    }

    fn hide_cursor(&mut self) -> Result<(), DriverError> {
        if !self.pointer.shown {
            return Ok(());
        }
        let hide =
            wire::update_cursor(self.pointer_scanout(), self.position(), 0, self.pointer.hot);
        self.cursor_command(&hide)?;
        self.pointer.shown = false;
        Ok(())
    }
}

impl<T: Transport, M: BufferMemory, C, L> Drop for VirtioGpu<'_, T, M, C, L> {
    /// Reset the device before its memory goes: a device that will not
    /// confirm may still read its rings, its commands and every backing,
    /// which are then held for the kernel to reclaim when the driver exits.
    fn drop(&mut self) {
        if self.transport.reset().is_err() {
            self.control.withhold();
            self.cursor_queue.withhold();
            self.commands.withhold();
            self.pointer.image.withhold();
            while let Some(buffer) = self.buffers.pop() {
                core::mem::forget(buffer.memory);
            }
        }
    }
}

#[cfg(test)]
mod tests;
