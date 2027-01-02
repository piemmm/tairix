//! A window whose frames a [`tairix_gpu`] device draws (`plans/GPU.md` GP6.3).
//!
//! The renderer draws the swapchain's image. A present copies the rows the
//! window's next frame lacks out of the image, on the renderer's queue after
//! the work queued before it. Where the device maps a client's own memory
//! ([`Context::map_client`]) that copy lands in the frame itself, and no CPU
//! moves a byte of it. On any other it lands in a staging buffer, whose rows
//! the device's driver, or this process where the device is in it, reads
//! straight into the frame. The application's worker owns the window's frames:
//! it waits on the copy and does what is left, and the loop presents the frame
//! once the worker answers, so no wait on the device runs on the loop.
//!
//! The worker makes a window's frames too, and what they are drawn from, as the
//! window takes another size or comes back once its frames were let go: each part
//! waits for the device's driver, or for the kernel to find the memory. The window
//! keeps the frames it has until the next are made, and the worker lets the old go.
//!
//! The next frame may be drawn into the image as soon as that copy is queued,
//! which comes before it on the same queue, so a device has the next to draw
//! while the last is filled and shown: two are under way at once.
//!
//! The frames go through the ring every window presents through
//! ([`FrameRing`]): a frame the session still reads is never filled, and what
//! a frame lacks is filled with it.
//!
//! While the window has the screen to itself the display may lend it frames of its
//! own ([`WindowEvent::FramesOffered`]), where the device maps a client's memory. The
//! worker takes them and has the device reach them; presents' copies then land in
//! those, in a ring of their own, and the display shows them where they lie. Taken
//! back, they are let go and the window presents its own again, which lack all of
//! the picture. The image is drawn in as ever throughout.

use alloc::sync::Arc;

use tairix_abi::driver::display::{DamageList, DisplayFormat, DisplayMode, LENT_FRAMES};
use tairix_abi::window_ipc::{WindowEvent, WindowSizing};
use tairix_abi::{Duration64, Errno};
use tairix_geometry::{Rect, Region};
use tairix_gpu::kit::{flat, Picture};
use tairix_gpu::{
    Allocation, AllocationDesc, Aspects, Attachable, Attachment, Buffer, BufferDesc,
    BufferImageCopy, BufferUsage, ClientMemory, Context, Device, Error, Extent3d, Fence, Format,
    FormatFeatures, Image, ImageDesc, ImageSubresource, ImageUsage, ImageView, Origin3d, Queue,
    Submission,
};
use tairix_inline::ArrayVec;
use tairix_rt::sync::WorkerWake;
use tairix_rt::work::Worker;
use tairix_util::defer::{Admit, JobQueue};

use crate::client::{
    Answer, PostedRequest, PresentState, RegionSource, WindowClient, WindowTransport,
};
use crate::frames::{region_bytes, FrameRing, FRAME_COUNT};

/// The frames a swapchain has under way at most: one on its way to the screen,
/// and the next drawn behind it. The session reads one more, which makes
/// [`FRAME_COUNT`].
const UNDER_WAY: usize = 2;
const _: () = assert!(UNDER_WAY < FRAME_COUNT as usize);
/// The display lends as many as a window has of its own, so one ring's pacing is the
/// other's.
const _: () = assert!(LENT_FRAMES == FRAME_COUNT as usize);

/// The jobs the worker holds at once at most. One geometry is made at a time, and
/// is taken up only once made, when whatever was asked before it is done: so
/// besides it there are the fills of the frames before and after one is taken up,
/// of those the window was lent before either, that taking up, and one letting go.
/// Beside those are one taking of lent frames and the letting go of those had
/// before.
const WORKER_JOBS: usize = 3 * UNDER_WAY + 5;

/// How a swapchain paces the frames it hands out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentMode {
    /// The vsync flip: every frame is shown, in turn, and the next is drawn
    /// while the last is still on its way to the screen.
    Fifo,
    /// The newest frame wins: one is handed out whenever the session has a
    /// frame to give and holds the last drawn, and a renderer faster than the
    /// display has its intermediate frames shown to nobody, for the least
    /// latency.
    Mailbox,
}

/// Why a swapchain refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refused {
    /// The window channel's refusal, [`Errno::WouldBlock`] while no frame may
    /// be presented.
    Window(Errno),
    /// The device's.
    Device(Error),
}

impl core::fmt::Display for Refused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Window(errno) => write!(f, "the window was refused ({errno})"),
            Self::Device(error) => write!(f, "the device refused ({error})"),
        }
    }
}

impl From<Errno> for Refused {
    fn from(errno: Errno) -> Self {
        Self::Window(errno)
    }
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

/// Where a swapchain's fills are answered: the application, for what it
/// reports, and the wait-set and token its fill wake is added under. The loop
/// tells [`Swapchain::service`] whether its wait reported that token.
#[derive(Clone, Copy, Debug)]
pub struct Waits<'a> {
    /// The application's name.
    pub name: &'a str,
    /// Its loop's wait-set.
    pub set: u64,
    /// The token the fill wake fires under.
    pub token: u64,
}

/// How a renderer's frames are encoded: as a screen's are, so a display may show them where
/// they lie.
pub const FRAMES: DisplayFormat = DisplayFormat::Bgra8888;

/// The window a swapchain opens.
#[derive(Clone, Copy, Debug)]
pub struct WindowSpec<'a> {
    /// The endpoint its events go to.
    pub event_endpoint: u64,
    /// Its title.
    pub title: &'a str,
    /// What the window manager may make of its size.
    pub sizing: WindowSizing,
    /// Its client size, in pixels.
    pub size: (u32, u32),
    /// Its frames' encoding.
    pub format: DisplayFormat,
}

/// The window's frames, as presents' copies reach them.
enum Frames<B: Attachable> {
    /// Memory of the context's: a copy lands in the frame itself.
    Mapped(ClientMemory<B>),
    /// Attached to the device: filled from the staging memory a copy lands in.
    Staged {
        frames: Attachment<B>,
        staging: Allocation,
    },
}

impl<B: Attachable> Frames<B> {
    /// Whether copies land in them.
    const fn mapped(&self) -> bool {
        matches!(self, Self::Mapped(_))
    }
}

/// What the worker owns: what makes the window's frames, and those it has.
struct Filler<R: RegionSource<Region: Attachable>> {
    maker: Maker<R>,
    /// Those the window shows; `None` while they are let go.
    frames: Option<Frames<R::Region>>,
    /// Those last made, for the window's next geometry.
    next: Option<Frames<R::Region>>,
}

/// What makes a window's frames, on whichever thread has it.
struct Maker<R> {
    device: Device,
    context: Arc<Context>,
    regions: R,
}

/// Frames of the display's own the window was lent, as the device reaches them.
struct Lent {
    set: u64,
    /// Bytes from one row to the next.
    stride_bytes: u32,
    /// A buffer over each, which keeps it for as long as it is there.
    frames: [Buffer; LENT_FRAMES],
}

/// The lent frames presents land in, and what each lacks.
struct Lending {
    lent: Lent,
    ring: FrameRing,
}

/// Whether the worker is taking frames the window was offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Taking {
    /// No.
    No,
    /// It is.
    Wanted,
    /// It is, and the window has lost them since, by a change of its own.
    Unwanted,
}

/// The display's own frames, as the window is offered them, lent them and has them
/// taken back.
struct Loan {
    /// Those it has, while it has any.
    lending: Option<Lending>,
    /// It was offered some since the worker was last sent for any.
    offered: bool,
    taking: Taking,
    /// The newest set taken back.
    taken_back: u64,
    /// Whether the newest present named one.
    shown: bool,
}

impl Loan {
    /// Neither offered nor lent any.
    const NONE: Self = Self {
        lending: None,
        offered: false,
        taking: Taking::No,
        taken_back: 0,
        shown: false,
    };
}

/// A job for the worker.
enum Job {
    /// Have the frames hold the `len` bytes at `at`, which a copy landed at
    /// `landed` of the buffer copies land in, once `fence` signals: given up
    /// past `deadline`, and the frame drawn again whole.
    Fill {
        fence: Fence,
        deadline: Duration64,
        landed: u64,
        at: usize,
        len: usize,
    },
    /// Wait for a copy landing in a lent frame: until `fence` signals, given up past
    /// `deadline` as a [`Self::Fill`] is. No CPU reads such a frame, so nothing is
    /// left to do.
    Land { fence: Fence, deadline: Duration64 },
    /// Take the frames window `window` was offered, shaped as `mode`, and have the
    /// device reach them.
    Take { window: u64, mode: DisplayMode },
    /// Let lent frames go, the window having them no more; and tell the session so,
    /// for window `of`, where it is not the session's own doing.
    GiveBack { gone: Option<Lent>, of: Option<u64> },
    /// Make the frames of a geometry, beside those the window has.
    Make(DisplayMode),
    /// Fill the frames last made from here on, letting the last go with what they
    /// were drawn from.
    TakeUp(Option<Target>),
    /// Let the window's frames go, with what they are drawn from.
    LetGo(Option<Target>),
    /// Let the frames last made go: no one wants them.
    Discard(Option<Target>),
}

/// What a job came to.
enum Done {
    /// A fill, and when its copy landed.
    Filled(Result<u64, Error>),
    /// A geometry made.
    Made(Result<Made, Refused>),
    /// The frames offered, taken: none where they were refused, or the device cannot
    /// draw in them.
    Taken(Option<Lent>),
    /// Frames taken up or let go.
    Settled,
}

/// A geometry made: what its frames are drawn from, and the grant of the region
/// they lie in.
struct Made {
    target: Target,
    grant: u64,
}

/// The worker the frames are made and filled on.
type Filling<R> = Worker<Filler<R>, Job, Done, JobQueue<Job, Done>>;

/// The worker's whole job.
fn work<R: RegionSource<Region: Attachable>>(filler: &mut Filler<R>, job: &mut Job) -> Done {
    match job {
        Job::Fill {
            fence,
            deadline,
            landed,
            at,
            len,
        } => Done::Filled(fill(filler, (fence, *deadline), *landed, (*at, *len))),
        Job::Land { fence, deadline } => Done::Filled(landed((fence, *deadline))),
        Job::Take { window, mode } => Done::Taken(filler.maker.take(*window, mode)),
        Job::GiveBack { gone, of } => {
            let set = gone.take().map(|lent| lent.set);
            if let Some((window, set)) = of.zip(set) {
                let _ = filler.maker.regions.return_frames(window, set);
            }
            Done::Settled
        }
        Job::Make(mode) => Done::Made(filler.maker.make(mode).map(|(frames, made)| {
            filler.next = Some(frames);
            made
        })),
        Job::TakeUp(gone) => {
            filler.frames = filler.next.take();
            *gone = None;
            Done::Settled
        }
        Job::LetGo(gone) => {
            filler.frames = None;
            *gone = None;
            Done::Settled
        }
        Job::Discard(gone) => {
            filler.next = None;
            *gone = None;
            Done::Settled
        }
    }
}

/// Wait on `fence` up to `deadline`, then have the frames hold the bytes of
/// `span`, which landed at `landed`: read out of the staging memory, or, landed
/// where they lie, settled for the session to read. When they landed.
fn fill<R: RegionSource<Region: Attachable>>(
    filler: &mut Filler<R>,
    waited: (&Fence, Duration64),
    landed: u64,
    span: (usize, usize),
) -> Result<u64, Error> {
    let at = self::landed(waited)?;
    match filler.frames.as_mut().ok_or(Error::Stale)? {
        Frames::Mapped(frames) => frames.settle(span.0, span.1),
        Frames::Staged { frames, staging } => staging.read_into(landed, frames, span),
    }?;
    Ok(at)
}

/// Wait on a copy's fence up to a deadline: when it landed.
fn landed((fence, deadline): (&Fence, Duration64)) -> Result<u64, Error> {
    fence.wait(deadline)?;
    Ok(tairix_rt::clock_get())
}

/// What a geometry's frames are drawn from: the image, and the buffer presents'
/// copies land in.
struct Target {
    picture: Picture,
    landing: Landing,
}

/// The buffer presents' copies land in.
struct Landing {
    buffer: Buffer,
    /// Whether it is the window's frames themselves, rather than a frame's room
    /// for each under way.
    in_place: bool,
}

/// A frame drawn and not yet presented.
struct Drawn {
    /// Which it is of all that were drawn, from 1 on.
    number: u64,
    /// Whether it is one the window was lent.
    lent: bool,
    /// Its place among those, or among the window's own.
    index: usize,
    /// What it changes.
    damage: DamageList,
    /// Whether it holds what was drawn: the worker has filled it, or it lacked
    /// nothing.
    filled: bool,
    /// When it was drawn and its copy queued.
    queued_ns: u64,
}

/// The frames the window is to have next.
struct Next {
    mode: DisplayMode,
    /// `None` while the worker is making them, and then until the window is told.
    made: Option<Made>,
}

/// The image the next frame is drawn into.
#[derive(Debug)]
pub struct Canvas<'c> {
    /// It, as large as [`Swapchain::mode`] says.
    pub image: &'c Image,
    /// All of it, as a pass draws into it.
    pub view: &'c ImageView,
    /// Whether it holds nothing that was drawn: it was made since the last
    /// present, at a size that may be another.
    pub fresh: bool,
}

/// A window whose frames a device draws.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a fact of its frames that stands by itself"
)]
pub struct Swapchain<R: RegionSource<Region: Attachable>> {
    window: u64,
    context: Arc<Context>,
    /// The geometry the window has, or last had.
    mode: DisplayMode,
    /// The one it was last asked to have.
    asked: DisplayMode,
    next: Option<Next>,
    present_mode: PresentMode,
    /// How long a present's copy may run, and its fill wait: the longest the
    /// device lets a job run.
    deadline: Duration64,
    /// `None` while the window has no frames.
    target: Option<Target>,
    /// Whether the session let the window's frames go, and has not asked for them
    /// back.
    released: bool,
    /// The geometry whose frames the window was refused with none to go on with: not
    /// asked for again until the window is, or has had others.
    barred: Option<DisplayMode>,
    /// Whether nothing was presented of `target` yet.
    fresh: bool,
    /// Whether the last look for an image to draw in found one, or what may have freed
    /// one has come since.
    supplied: bool,
    worker: Arc<Filling<R>>,
    ring: FrameRing,
    loan: Loan,
    /// The frames drawn and not yet presented, the oldest first.
    drawn: ArrayVec<Drawn, UNDER_WAY>,
    /// Which frame's room in the staging buffer the next copy lands in.
    staging: usize,
    /// Fills asked for whose frames were dropped since, owed no present.
    discarded: usize,
    /// The serial of the newest present the session has yet to finish.
    unfinished: Option<u64>,
    /// Whether the session reads no frame but the newest presented, if any: it
    /// is on screen.
    settled: bool,
    /// The newest present finished.
    finished: u64,
    /// How many frames were drawn, which of them was presented last, and which is the
    /// newest known to have come on screen.
    count: u64,
    sent: u64,
    seen: u64,
    /// When the device was last done with a frame, and how long it took over it.
    done_ns: u64,
    took_ns: Option<u64>,
}

impl<R: RegionSource<Region: Attachable>> Swapchain<R> {
    /// Open a window as `spec` asks, its frames drawn on `device` in
    /// `context`, paced as `present_mode` says, and start the worker that makes
    /// and fills them, its answers waking `waits`. The window's first frames are
    /// made here, as it is made of them. A machine that grants no worker has each
    /// job done where it is asked: slower, never wrong.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a frame encoding no image format draws, the
    /// device's refusal of the image, the staging memory or the attachment,
    /// and the window channel's of the region or the window.
    pub fn open<T: WindowTransport<Regions = R>>(
        client: &mut WindowClient<T>,
        on: (&Device, &Arc<Context>),
        (spec, present_mode, waits): (&WindowSpec<'_>, PresentMode, Waits<'_>),
    ) -> Result<Self, Refused> {
        let chain = Self::opened(client, on, (spec, present_mode))?;
        start_filling(&chain.worker, waits);
        Ok(chain)
    }

    /// [`Self::open`], its worker given no thread yet.
    fn opened<T: WindowTransport<Regions = R>>(
        client: &mut WindowClient<T>,
        (device, context): (&Device, &Arc<Context>),
        (spec, present_mode): (&WindowSpec<'_>, PresentMode),
    ) -> Result<Self, Refused> {
        let mode = frames_mode(spec.size, spec.format)?;
        let mut maker = Maker {
            device: device.clone(),
            context: Arc::clone(context),
            regions: client.regions(),
        };
        let (frames, Made { target, grant }) = maker.make(&mode)?;
        let filler = Filler {
            maker,
            frames: Some(frames),
            next: None,
        };
        let worker = Worker::queued(work::<R>, filler, WorkerWake::create(), WORKER_JOBS)
            .map_err(|_| Error::OutOfMemory)?;
        // Last, as no window is left behind where anything else is refused.
        let window = client.create(
            grant,
            spec.event_endpoint,
            FRAME_COUNT,
            &mode,
            spec.title,
            spec.sizing,
        )?;
        Ok(Self {
            window,
            context: Arc::clone(context),
            mode,
            asked: mode,
            next: None,
            present_mode,
            deadline: device.info().limits.max_job_time,
            target: Some(target),
            released: false,
            barred: None,
            fresh: true,
            supplied: true,
            worker: Arc::new(worker),
            ring: FrameRing::new(&mode, None),
            loan: Loan::NONE,
            drawn: ArrayVec::new(),
            staging: 0,
            discarded: 0,
            unfinished: None,
            settled: true,
            finished: 0,
            count: 0,
            sent: 0,
            seen: 0,
            done_ns: 0,
            took_ns: None,
        })
    }

    /// The window.
    #[must_use]
    pub const fn window(&self) -> u64 {
        self.window
    }

    /// The wake its worker's fills are answered under, which [`Self::open`] put
    /// on the loop's wait-set: for a loop that goes on once the window has not,
    /// to take off again.
    #[must_use]
    pub fn wake(&self) -> &WorkerWake {
        self.worker.wake()
    }

    /// Whether the window has frames: none once it let them go, until those made
    /// anew are taken up, nor where those were refused it.
    #[must_use]
    pub const fn has_frames(&self) -> bool {
        self.target.is_some()
    }

    /// Whether the session let the window's frames go and has not asked for them back.
    #[must_use]
    pub const fn released(&self) -> bool {
        self.released
    }

    /// The shape of the frames being made for the window, which it takes up as they come.
    #[must_use]
    pub fn coming(&self) -> Option<DisplayMode> {
        self.next.as_ref().map(|next| next.mode)
    }

    /// The frames' shape: the window's size, stride and encoding. It changes as
    /// [`Self::service`] has the window take up those a [`Self::resize`] asked for.
    #[must_use]
    pub const fn mode(&self) -> DisplayMode {
        self.mode
    }

    /// Whether the last frame drawn is known to have come on screen: not while it is on
    /// its way, nor where it was dropped, set aside or let go of.
    #[must_use]
    pub const fn shows_newest(&self) -> bool {
        self.count > 0 && self.seen == self.count
    }

    /// Whether nothing was drawn yet in the frames the window has: they were made since, and
    /// it lacks the whole of its picture.
    #[must_use]
    pub const fn fresh(&self) -> bool {
        self.fresh
    }

    /// Whether the last frame drawn in the frames the window has went to nobody, dropped or
    /// set aside: a picture that does not change is seen only once it is drawn again.
    #[must_use]
    pub const fn unseen(&self) -> bool {
        self.has_frames() && !self.fresh && self.idle() && !self.shows_newest()
    }

    /// How long the device took over the newest frame it was done with, its drawing
    /// and its copy: from when it was queued or, where the device was still at the
    /// one before, from when that was done.
    #[must_use]
    pub const fn took_ns(&self) -> Option<u64> {
        self.took_ns
    }

    /// Whether every present made has been finished: none is being filled,
    /// waits to go, or awaits its fate.
    #[must_use]
    pub const fn idle(&self) -> bool {
        self.drawn.is_empty() && self.unfinished.is_none()
    }

    /// The image to draw the next frame into, when one may be drawn now: never
    /// while as many are under way as the present mode allows, while the window
    /// is hidden or has no frames, or while the session may still read the frame
    /// it would be filled into.
    pub fn acquire<T: WindowTransport>(
        &mut self,
        client: &mut WindowClient<T>,
    ) -> Option<Canvas<'_>> {
        self.supplied = self.free(client).is_some();
        let target = self.target.as_ref().filter(|_| self.supplied)?;
        Some(Canvas {
            image: target.picture.image(),
            view: target.picture.view(),
            fresh: self.fresh,
        })
    }

    /// Whether [`Self::acquire`] is worth asking: it found an image last time, or what may
    /// have freed one has come since. Until it is, an event, an answer or the fill wake
    /// says when.
    #[must_use]
    pub const fn supplied(&self) -> bool {
        self.supplied
    }

    /// What the next frame is drawn from and which it is filled into, of the
    /// frames the window was lent while it has them or else of its own, where one may
    /// be drawn. Where the last present's answer alone holds it back, the window is
    /// owed an [`Answer::FrameReturned`] as it lands.
    fn free<T: WindowTransport>(
        &self,
        client: &mut WindowClient<T>,
    ) -> Option<(&Target, bool, usize)> {
        let target = self.target.as_ref()?;
        let drawn = self.drawn.len();
        let room = match self.present_mode {
            PresentMode::Fifo => drawn + usize::from(self.unfinished.is_some()) < UNDER_WAY,
            PresentMode::Mailbox => drawn == 0,
        };
        if !room || client.is_hidden(self.window) {
            return None;
        }
        // The last present's answer hands over the frame after it; the one after
        // that is free only while the session reads the newest presented alone.
        let free = if drawn == 0 {
            let answered = client.present_state(self.window) == PresentState::Idle;
            if !answered {
                client.owe_frame(self.window);
            }
            answered
        } else {
            self.settled
        };
        let (lent, ring) = match &self.loan.lending {
            Some(lending) => (true, &lending.ring),
            None => (false, &self.ring),
        };
        let ahead = self.drawn.iter().filter(|frame| frame.lent == lent);
        free.then(|| (target, lent, ring.after(ahead.count())))
    }

    /// Whether the newest frame presented was drawn in memory the display lent the
    /// window, to be shown where it lies.
    #[must_use]
    pub const fn shown_in_place(&self) -> bool {
        self.loan.shown
    }

    /// Whether the device copies its frames straight into the window's own
    /// memory, no CPU moving a byte of them.
    #[must_use]
    pub fn writes_in_place(&self) -> bool {
        let target = self.target.as_ref();
        target.is_some_and(|target| target.landing.in_place)
    }

    /// Present `damage` of the image, drawn by work queued on `queue`, a
    /// queue of its context, before this: the rows the window's next frame
    /// lacks are copied out of it after that work, and
    /// [`Self::service`] presents the frame once the worker has filled it and
    /// its turn comes. Answers whether a frame was presented here instead: one
    /// lacking no rows, or one filled on this thread, there being no worker to
    /// wake the loop.
    ///
    /// # Errors
    ///
    /// [`Errno::WouldBlock`] where [`Self::acquire`] would hand nothing out,
    /// and the device's refusal of the copy, which leaves the image to be
    /// presented again whole.
    pub fn present<T: WindowTransport>(
        &mut self,
        client: &mut WindowClient<T>,
        queue: &Queue,
        damage: DamageList,
    ) -> Result<bool, Refused> {
        let queued_ns = tairix_rt::clock_get();
        let (_, lent, index) = self.free(client).ok_or(Errno::WouldBlock)?;
        let bounds = Rect::new(0, 0, self.mode.width_px, self.mode.height_px);
        let mut rows = None;
        self.ring_of(lent)
            .bring_up_to_date(index, (damage.rects(), bounds), |refresh| {
                rows = row_span(refresh);
                Ok(())
            })?;
        let landed = match rows {
            None => true,
            Some(rows) => match self.fill((lent, index, rows), queue) {
                Ok(filled_here) => filled_here,
                Err(refused) => {
                    self.lacks_all(lent);
                    return Err(refused);
                }
            },
        };
        self.count += 1;
        let drawn = Drawn {
            number: self.count,
            lent,
            index,
            damage,
            filled: rows.is_none(),
            queued_ns,
        };
        self.drawn.try_push(drawn).map_err(|_| Errno::OutOfRange)?;
        self.fresh = false;
        if landed {
            self.service(client, false)
        } else {
            Ok(false)
        }
    }

    /// The ring of the frames the window was `lent`, or of its own.
    fn ring_of(&mut self, lent: bool) -> &mut FrameRing {
        match &mut self.loan.lending {
            Some(lending) if lent => &mut lending.ring,
            _ => &mut self.ring,
        }
    }

    /// Every frame of [`Self::ring_of`] `lent` lacks all of the picture.
    fn lacks_all(&mut self, lent: bool) {
        let mode = self.mode;
        self.ring_of(lent).invalidate(&mode, None);
    }

    /// Have the worker fill rows `rows` of frame `index`, a `lent` one or the
    /// window's own, once a copy of them out of the image, queued here on `queue`,
    /// lands: whether it is filled already, there being no worker.
    fn fill(
        &mut self,
        (lent, index, rows): (bool, usize, (u32, u32)),
        queue: &Queue,
    ) -> Result<bool, Refused> {
        let target = self.target.as_ref().ok_or(Errno::WouldBlock)?;
        let on = (&*self.context, queue, self.deadline);
        let job = match self.loan.lending.as_ref().filter(|_| lent) {
            Some(lending) => land_job((target, &self.mode), (&lending.lent, index), rows, on)?,
            None => fill_job((target, &self.mode), ((index, rows), self.staging), on)?,
        };
        let filled_here = self
            .worker
            .submit(job)
            .map_err(|_| Refused::Window(Errno::WouldBlock))?;
        self.staging = (self.staging + 1) % UNDER_WAY;
        Ok(filled_here)
    }

    /// Take what the worker answered: have the window take up the frames made for
    /// it, and present the oldest frame drawn once it is filled, answering whether
    /// one was. On every turn of the loop, `woken` saying whether its wait reported
    /// the fill wake's token, whose nudge is taken then and only then. A frame the
    /// worker could not fill goes to nobody, nor does one drawn after it, and the
    /// image is presented again whole; one whose present finds the last unanswered
    /// waits for it, and under [`PresentMode::Fifo`] for the last to be shown.
    ///
    /// # Errors
    ///
    /// The device's refusal of a fill, the refusal of the frames last asked for —
    /// the window keeps those it had, if any — and the window channel's of a
    /// present. What was filled goes all the same.
    pub fn service<T: WindowTransport>(
        &mut self,
        client: &mut WindowClient<T>,
        woken: bool,
    ) -> Result<bool, Refused> {
        // The wake's read blocks on an empty pipe, so it is taken only once
        // the wait reported it readable.
        if woken {
            self.worker.wake().drain();
        }
        let mut outcome = Ok(());
        loop {
            // Each is taken in whatever another came to: the nudge for them all
            // has been.
            while let Some(done) = self.worker.collect() {
                self.supplied = true;
                outcome = outcome.and(self.take(done));
            }
            outcome = outcome.and(self.take_up(client));
            // Made here, there is no one to wake the loop for it.
            if !self.make_next() {
                break;
            }
        }
        // Whatever else was refused, a frame that is filled goes now: nothing wakes the
        // loop for it again.
        let sent = self.send(client);
        outcome.and(sent)
    }

    /// Take in what a job came to.
    fn take(&mut self, done: Done) -> Result<(), Refused> {
        match done {
            Done::Settled => Ok(()),
            Done::Filled(filled) => self.filled(filled).map_err(Refused::Device),
            Done::Taken(lent) => {
                let taking = core::mem::replace(&mut self.loan.taking, Taking::No);
                // Asked for as another shape than it has now, it would take others.
                self.loan.offered |= taking == Taking::Unwanted;
                if let Some(lent) = lent {
                    if taking == Taking::Wanted && lent.set > self.loan.taken_back {
                        let ring = FrameRing::of_lent(&self.mode);
                        self.loan.lending = Some(Lending { lent, ring });
                    } else {
                        self.hand(Job::GiveBack {
                            gone: Some(lent),
                            of: Some(self.window),
                        });
                    }
                }
                self.take_offer();
                Ok(())
            }
            Done::Made(outcome) => {
                let Some(Next { mode, made: None }) = self.next.take() else {
                    return Ok(());
                };
                match outcome {
                    Ok(ready) => {
                        let made = Some(ready);
                        self.next = Some(Next { mode, made });
                    }
                    Err(refused) if self.wants() == Some(mode) => {
                        self.keep();
                        return Err(refused);
                    }
                    // Another was asked for since, which may yet be had.
                    Err(_) => {}
                }
                Ok(())
            }
        }
    }

    /// Take in what the oldest fill not yet answered came to: fills are answered
    /// in the order they were asked for.
    fn filled(&mut self, filled: Result<u64, Error>) -> Result<(), Error> {
        let began_ns = self.done_ns;
        if let Ok(landed) = filled {
            self.done_ns = landed;
        }
        if self.discarded > 0 {
            self.discarded -= 1;
            return Ok(());
        }
        let Some(at) = self.drawn.iter().position(|frame| !frame.filled) else {
            return Ok(());
        };
        if let Ok(landed) = filled {
            let frame = &mut self.drawn[at];
            frame.filled = true;
            self.took_ns = Some(landed.saturating_sub(frame.queued_ns.max(began_ns)));
        } else {
            // Its own answer is this one.
            self.discarded += dropped(&mut self.drawn, at) - 1;
            self.lacks_all(false);
            self.lacks_all(true);
        }
        filled.map(|_| ())
    }

    /// The geometry whose frames the window lacks, if it is to have any.
    fn wants(&self) -> Option<DisplayMode> {
        let has = self.target.is_some() && self.mode == self.asked;
        let to_have = !self.released && self.barred != Some(self.asked);
        (to_have && !has).then_some(self.asked)
    }

    /// Refused the frames it was last asked to have, the window goes on with those it has,
    /// or, with none, with those of the geometry it last had.
    fn keep(&mut self) {
        if self.target.is_none() && self.asked == self.mode {
            self.barred = Some(self.mode);
        }
        self.asked = self.mode;
    }

    /// Have the worker make the frames the window lacks, one geometry at a time,
    /// answering whether they are made already, there being no worker.
    fn make_next(&mut self) -> bool {
        let Some(mode) = self.wants().filter(|_| self.next.is_none()) else {
            return false;
        };
        self.next = Some(Next { mode, made: None });
        self.hand(Job::Make(mode))
    }

    /// Have the window take up the frames made for it. Made for a size it was
    /// asked to have before the last, they are nearer that than what it has, and
    /// shown until the last's come, so a window dragged from size to size is seen
    /// to follow; one with no frames, or asked back to the size it has, waits for
    /// its own.
    fn take_up<T: WindowTransport>(&mut self, client: &mut WindowClient<T>) -> Result<(), Refused> {
        let Some(Next {
            mode,
            made: Some(Made { target, grant }),
        }) = self.next.take_if(|next| next.made.is_some())
        else {
            return Ok(());
        };
        let wanted = self.wants();
        if wanted.is_none() || self.target.is_none() && wanted != Some(mode) {
            self.hand(Job::Discard(Some(target)));
            return Ok(());
        }
        let interim = wanted != Some(mode);
        match client.reframe(self.window, (grant, FRAME_COUNT), &mode, interim) {
            Ok(()) => {}
            // The session has yet to take the last; its answer wakes the loop.
            Err(Errno::WouldBlock) => {
                let made = Some(Made { target, grant });
                self.next = Some(Next { mode, made });
                return Ok(());
            }
            Err(errno) => {
                self.hand(Job::Discard(Some(target)));
                self.keep();
                return Err(errno.into());
            }
        }
        let gone = self.target.replace(target);
        self.hand(Job::TakeUp(gone));
        self.lose_lent();
        self.forget_frames();
        self.mode = mode;
        (self.fresh, self.supplied, self.barred) = (true, true, None);
        self.ring.reset(&mode, None);
        Ok(())
    }

    /// Hand the worker `job`, which it has room for: this side alone fills its
    /// queue, to no more than [`WORKER_JOBS`]. Whether it is done already, there
    /// being no worker.
    fn hand(&self, job: Job) -> bool {
        debug_assert!(self.worker.room(), "more jobs than a swapchain has");
        let handed = self.worker.submit_as(job, Admit::BoundElseOwn);
        handed.unwrap_or(false)
    }

    /// Present the oldest frame drawn, where it is filled and its turn has come,
    /// answering whether it went.
    fn send<T: WindowTransport>(&mut self, client: &mut WindowClient<T>) -> Result<bool, Refused> {
        let paced = self.present_mode == PresentMode::Fifo && self.unfinished.is_some();
        let Some(oldest) = self.drawn.first().filter(|frame| frame.filled && !paced) else {
            return Ok(false);
        };
        let (lent, index, damage) = (oldest.lent, oldest.index, oldest.damage);
        let number = oldest.number;
        let window = self.window;
        match self.ring_of(lent).commit(client, window, index, damage) {
            Ok(serial) => {
                self.drawn.remove(0);
                self.unfinished = Some(serial);
                self.sent = number;
                self.loan.shown = lent;
                self.settled = false;
                Ok(true)
            }
            Err(Errno::WouldBlock) => Ok(false),
            Err(errno) => {
                self.discarded += dropped(&mut self.drawn, 0);
                self.lacks_all(false);
                self.lacks_all(true);
                Err(errno.into())
            }
        }
    }

    /// Take `event`, answering whether it was this swapchain's: a frame's
    /// fate, which advances the pacing, or word of frames of the display's own.
    pub fn event(&mut self, event: &WindowEvent) -> bool {
        if event.window_id() != Some(self.window) {
            return false;
        }
        match *event {
            WindowEvent::FramePresented { serial, shown, .. } => self.finished(serial, shown),
            WindowEvent::FramesOffered { .. } => {
                self.loan.offered = true;
                self.take_offer();
            }
            WindowEvent::FramesTaken { set, .. } => {
                self.loan.taken_back = self.loan.taken_back.max(set);
                let has = self.loan.lending.as_ref();
                if has.is_some_and(|lending| lending.lent.set <= set) {
                    self.lose_lent();
                }
            }
            _ => return false,
        }
        self.supplied = true;
        true
    }

    /// Take `answer`, answering whether it was this swapchain's: the last present's, which
    /// hands over the frame after it.
    pub fn answered(&mut self, answer: &Answer) -> bool {
        let window = self.window;
        let own = matches!(*answer, Answer::FrameReturned { window_id } if window_id == window);
        self.supplied |= own;
        own
    }

    /// Take in that the session `refused` something asked of it, answering whether that was
    /// this swapchain's. Frames it would not take up are none of the window's, and those
    /// before them went as these were taken up: so it has none until it is asked to have
    /// another size, as it is to have the size the session kept, or [`Self::reattach`] has
    /// some made again. A frame it would not show went to nobody ([`Self::unseen`]).
    pub fn refused(&mut self, refused: &crate::client::Refused) -> bool {
        if refused.window_id != self.window {
            return false;
        }
        match refused.request {
            PostedRequest::Resize => {
                self.let_go();
                self.barred = Some(self.mode);
            }
            PostedRequest::Present => (self.unfinished, self.supplied) = (None, true),
            _ => return false,
        }
        true
    }

    /// Have the worker take the frames the window was offered, where the device
    /// draws in a client's memory and the window has none lent: once it has done with
    /// those offered before.
    fn take_offer(&mut self) {
        let free = self.loan.lending.is_none() && self.loan.taking == Taking::No;
        if !(self.loan.offered && free && self.writes_in_place()) {
            return;
        }
        self.loan.offered = false;
        self.loan.taking = Taking::Wanted;
        self.hand(Job::Take {
            window: self.window,
            mode: self.mode,
        });
    }

    /// The window has the frames it was lent no more: what was drawn in them goes to
    /// nobody, and its own lack all of the picture.
    fn lose_lent(&mut self) {
        if self.loan.taking == Taking::Wanted {
            self.loan.taking = Taking::Unwanted;
        }
        let Some(Lending { lent, .. }) = self.loan.lending.take() else {
            return;
        };
        self.hand(Job::GiveBack {
            gone: Some(lent),
            of: None,
        });
        if let Some(first) = self.drawn.iter().position(|frame| frame.lent) {
            self.discarded += dropped(&mut self.drawn, first);
        }
        self.lacks_all(false);
        if core::mem::take(&mut self.loan.shown) {
            // One presented as they were taken was refused, and has no fate to come.
            self.unfinished = None;
        }
    }

    /// The session finished the presents up to `serial`, the last of them `shown` or not.
    fn finished(&mut self, serial: u64, shown: bool) {
        if serial <= self.finished {
            return;
        }
        self.finished = serial;
        if self.unfinished.is_some_and(|waited| serial >= waited) {
            self.unfinished = None;
            self.settled = shown;
            if shown {
                self.seen = self.sent;
            }
        }
    }

    /// Let the frames go, and the image they are drawn from, the session having
    /// released its side: what was drawn and not yet presented is dropped,
    /// nothing is awaited, and the window is drawn again once
    /// [`Self::reattach`] has them made anew.
    pub fn release(&mut self) {
        self.released = true;
        self.let_go();
    }

    /// Let go of the frames and of what was drawn in them.
    fn let_go(&mut self) {
        if let Some(gone) = self.target.take() {
            self.hand(Job::LetGo(Some(gone)));
        }
        self.lose_lent();
        self.forget_frames();
    }

    /// Await nothing of the frames there were: what was drawn goes to nobody.
    fn forget_frames(&mut self) {
        self.discarded += dropped(&mut self.drawn, 0);
        self.unfinished = None;
        self.settled = true;
        self.seen = 0;
    }

    /// Have the window drawn again after [`Self::release`], or once more where its frames
    /// were refused it: they are made anew at the size last asked for, and
    /// [`Self::service`] has it take them up. Nothing where it has its frames still.
    pub fn reattach(&mut self) {
        (self.released, self.barred, self.supplied) = (false, None, true);
        self.make_next();
    }

    /// Have the window drawn at `size`. It keeps the frames it has, and is drawn
    /// in them still, until those are made and [`Self::service`] has it take them
    /// up: then what was drawn in the last and not yet presented is dropped, and
    /// the image handed out is a new one.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a size no frame has.
    pub fn resize(&mut self, size: (u32, u32)) -> Result<(), Refused> {
        self.asked = frames_mode(size, self.mode.format)?;
        self.make_next();
        Ok(())
    }
}

impl<R: RegionSource<Region: Attachable>> Drop for Swapchain<R> {
    fn drop(&mut self) {
        // It holds the frames, mapped into the device and charged to its
        // context, for as long as it is there to fill them.
        self.worker.stop();
    }
}

/// Drop the frames of `drawn` from the one at `from` on, answering how many of
/// them the worker has yet to answer for.
fn dropped(drawn: &mut ArrayVec<Drawn, UNDER_WAY>, from: usize) -> usize {
    let unfilled = drawn.iter().skip(from).filter(|frame| !frame.filled);
    let unanswered = unfilled.count();
    drawn.truncate(from);
    unanswered
}

/// The fill of rows `rows` of frame `index` of a window shaped as `mode`: the
/// rows copied from `target`'s image into that frame, or, where its copies land
/// in no frame, into the room of the `staging`th under way, `on` a context's queue
/// within a deadline; and the job that has the frame hold them once the copy lands.
fn fill_job(
    (target, mode): (&Target, &DisplayMode),
    ((index, (top, bottom)), staging): ((usize, (u32, u32)), usize),
    on: (&Context, &Queue, Duration64),
) -> Result<Job, Refused> {
    let landing = &target.landing;
    let stride = mode.stride_bytes;
    let frame = region_bytes(mode, 1).ok_or(Errno::OutOfRange)?;
    let above = u64::from(top) * u64::from(stride);
    let room = if landing.in_place { index } else { staging };
    let landed = room as u64 * frame as u64 + above;
    let into = (&landing.buffer, landed, stride);
    let fence = copy_out((target, mode), (top, bottom), into, on)?;
    let start = usize::try_from(above).map_err(|_| Errno::OutOfRange)?;
    let len = usize::try_from(u64::from(bottom - top) * u64::from(stride))
        .map_err(|_| Errno::OutOfRange)?;
    let at = index
        .checked_mul(frame)
        .and_then(|base| base.checked_add(start))
        .ok_or(Errno::OutOfRange)?;
    Ok(Job::Fill {
        fence,
        deadline: on.2,
        landed,
        at,
        len,
    })
}

/// The landing of rows `rows` of `target`'s image, a window's shaped as `mode`, in
/// frame `index` of those it was `lent`, `on` a context's queue within a deadline;
/// and the job that waits for it.
fn land_job(
    source: (&Target, &DisplayMode),
    (lent, index): (&Lent, usize),
    rows: (u32, u32),
    on: (&Context, &Queue, Duration64),
) -> Result<Job, Refused> {
    let frame = lent.frames.get(index).ok_or(Errno::OutOfRange)?;
    let above = u64::from(rows.0) * u64::from(lent.stride_bytes);
    let into = (frame, above, lent.stride_bytes);
    let fence = copy_out(source, rows, into, on)?;
    Ok(Job::Land {
        fence,
        deadline: on.2,
    })
}

/// Queue the copy of rows `rows` of `target`'s image, a window's shaped as `mode`,
/// into the buffer of `into` from its offset on, its stride apart, on a queue of a
/// context, run at most a deadline: its fence.
fn copy_out(
    (target, mode): (&Target, &DisplayMode),
    (top, bottom): (u32, u32),
    (buffer, landed, stride): (&Buffer, u64, u32),
    (context, queue, deadline): (&Context, &Queue, Duration64),
) -> Result<Fence, Refused> {
    let mut commands = context.command_buffer();
    commands.copy_image_to_buffer(
        target.picture.image(),
        buffer,
        &[BufferImageCopy {
            buffer_offset: landed,
            bytes_per_row: stride,
            rows_per_image: bottom - top,
            image: ImageSubresource {
                aspect: Aspects::COLOR,
                level: 0,
                base_layer: 0,
                layers: 1,
            },
            origin: Origin3d { x: 0, y: top, z: 0 },
            extent: Extent3d {
                width: mode.width_px,
                height: bottom - top,
                depth: 1,
            },
        }],
    )?;
    let submission = Submission {
        command_buffers: &[&commands],
        waits: &[],
        signals: &[],
        deadline,
    };
    let fence = queue.submit(&submission);
    fence.map_err(|refused| refused.error.into())
}

/// Start `worker` on a thread of its own, its answers waking `waits`.
#[cfg(freestanding)]
fn start_filling<R: RegionSource<Region: Attachable>>(worker: &Arc<Filling<R>>, waits: Waits<'_>) {
    crate::app::start_worker(waits.name, worker, waits.set, waits.token, "frame fill");
}

/// A host has no wake pipe, so its worker stops at once and each fill is made
/// where it is asked.
#[cfg(not(freestanding))]
fn start_filling<R: RegionSource<Region: Attachable>>(worker: &Arc<Filling<R>>, _: Waits<'_>) {
    let _ = Worker::start(worker);
}

/// The frames of a window `size` pixels across, encoded as `format`: rows of
/// whole pixels, packed.
fn frames_mode(
    (width_px, height_px): (u32, u32),
    format: DisplayFormat,
) -> Result<DisplayMode, Refused> {
    let stride_bytes = width_px
        .checked_mul(format.bytes_per_pixel())
        .ok_or(Errno::OutOfRange)?;
    if width_px == 0 || height_px == 0 {
        return Err(Errno::OutOfRange.into());
    }
    Ok(DisplayMode {
        width_px,
        height_px,
        stride_bytes,
        format,
    })
}

/// The image format a frame encoded as `format` is drawn in.
///
/// # Errors
///
/// [`Error::Unsupported`] for an encoding none is.
pub fn image_format(format: DisplayFormat) -> Result<Format, Error> {
    match format {
        DisplayFormat::Bgra8888 => Ok(Format::Bgra8Unorm),
        DisplayFormat::Rgba8888 => Ok(Format::Rgba8Unorm),
        _ => Err(Error::Unsupported),
    }
}

impl<R: RegionSource<Region: Attachable>> Maker<R> {
    /// The frames of a window shaped as `mode`, granted to the session and reached
    /// by the device, and what they are drawn from.
    fn make(&mut self, mode: &DisplayMode) -> Result<(Frames<R::Region>, Made), Refused> {
        let len = region_bytes(mode, FRAME_COUNT).ok_or(Errno::OutOfRange)?;
        let (region, grant) = self.regions.grant_region(len)?;
        let picture = picture(&self.device, &self.context, mode)?;
        let (frames, buffer) = reached(&self.device, &self.context, (region, mode))?;
        let landing = Landing {
            buffer,
            in_place: frames.mapped(),
        };
        let target = Target { picture, landing };
        Ok((frames, Made { target, grant }))
    }

    /// Take the frames window `window` was offered, shaped as `mode`, and have the
    /// device reach each: none where the session refuses them, or where the device
    /// cannot, which gives them back.
    fn take(&mut self, window: u64, mode: &DisplayMode) -> Option<Lent> {
        let offered = self.regions.take_frames(window).ok()?;
        let len = usize::try_from(offered.stride_bytes)
            .ok()
            .zip(usize::try_from(mode.height_px).ok())
            .and_then(|(stride, rows)| stride.checked_mul(rows));
        let reach = |region: u64| {
            let memory = self.context.map_lent(region, len?).ok()?;
            landing_over(&self.context, &memory).ok()
        };
        if let [Some(first), Some(second), Some(third)] = offered.regions.map(reach) {
            return Some(Lent {
                set: offered.set,
                stride_bytes: offered.stride_bytes,
                frames: [first, second, third],
            });
        }
        // Refused only where they were taken back already.
        let _ = self.regions.return_frames(window, offered.set);
        None
    }
}

/// `region`, a window's frames shaped as `mode`, as `device` reaches them and
/// the buffer copies into them land in: the frames themselves, where `context`
/// maps them, and otherwise staging memory of as many frames as are under way at
/// once.
fn reached<B: Attachable>(
    device: &Device,
    context: &Context,
    (region, mode): (B, &DisplayMode),
) -> Result<(Frames<B>, Buffer), Error> {
    // Frames it does not take, for whatever reason, are filled as those of a
    // device that takes none are.
    let region = match context.map_client(region) {
        Ok(frames) => {
            let buffer = landing_over(context, frames.allocation())?;
            return Ok((Frames::Mapped(frames), buffer));
        }
        Err((_, region)) => region,
    };
    let frames = device.attach(region)?;
    let frame = u64::from(mode.stride_bytes) * u64::from(mode.height_px);
    let near = device.info().host_memory();
    let staging = context.allocate(&AllocationDesc {
        size: frame * UNDER_WAY as u64,
        memory_type: near.ok_or(Error::NoSuchMemoryType)?,
    })?;
    let buffer = landing_over(context, &staging)?;
    Ok((Frames::Staged { frames, staging }, buffer))
}

/// A buffer over all of `memory`, for presents' copies to land in.
fn landing_over(context: &Context, memory: &Allocation) -> Result<Buffer, Error> {
    let desc = BufferDesc {
        offset: 0,
        size: memory.size(),
        usage: BufferUsage::TRANSFER_DST,
    };
    context.create_buffer(memory, &desc)
}

/// The image a window shaped as `mode` is drawn in.
fn picture(device: &Device, context: &Context, mode: &DisplayMode) -> Result<Picture, Error> {
    let format = image_format(mode.format)?;
    let mut usage = ImageUsage::COLOR_ATTACHMENT
        .with(ImageUsage::TRANSFER_SRC)
        .with(ImageUsage::TRANSFER_DST)
        .with(ImageUsage::SAMPLED);
    if device
        .info()
        .formats
        .get(format)
        .contains(FormatFeatures::STORAGE)
    {
        usage = usage.with(ImageUsage::STORAGE);
    }
    let desc = ImageDesc {
        usage,
        ..flat((mode.width_px, mode.height_px), format)
    };
    Picture::new(device, context, &desc)
}

/// The rows `region` spans, top inclusive and bottom exclusive, or `None` for
/// an empty region.
fn row_span(region: &Region) -> Option<(u32, u32)> {
    let rects = region.rects();
    let top = rects.iter().map(Rect::top).min()?;
    let bottom = rects.iter().map(Rect::bottom).max()?;
    Some((u32::try_from(top).ok()?, u32::try_from(bottom).ok()?))
        .filter(|(top, bottom)| top < bottom)
}

#[cfg(test)]
#[path = "swapchain_tests.rs"]
mod tests;
