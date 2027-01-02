//! The game's window drawn by a GPU: the device found and its engine made while the realm
//! is, the swapchain the window then is, and the worker making what no frame waits for.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::driver::display::{DamageList, DisplayMode};
use tairix_abi::gpu::GpuDeviceDescriptor;
use tairix_abi::time::{MonotonicClock, NANOS_PER_SEC_U64};
use tairix_abi::window_ipc::WindowEvent;
use tairix_abi::Errno;
use tairix_gpu::{Context, Device, Error};
use tairix_parallel::JobRunner;
use tairix_rt::sync::WorkerWake;
use tairix_rt::work::{Worker, WorkerGuard};
use tairix_rt::LogSink;
use tairix_util::defer::{Admit, JobQueue};
use tairix_window::app::{self, RtWindowTransport, SessionRegions};
use tairix_window::gpu::{first_gpu, on_gpu, Found, Unmade, Wanting};
use tairix_window::swapchain::{
    image_format, Canvas, PresentMode, Refused, Swapchain, Waits, WindowSpec, FRAMES,
};
use tairix_window::WindowClient;
use tairix_wintersun_app::budget::{FrameTimes, Pass};
use tairix_wintersun_app::error::ClientError;
use tairix_wintersun_app::frame::{Describer, Scene};
use tairix_wintersun_app::gpu::desk::{Desk, Made, Order};
use tairix_wintersun_app::gpu::{Engine, Passes, Targets};
use tairix_wintersun_app::view::{Reach, Viewport};
use tairix_wintersun_app::{record, shell};

use crate::program::{APP_NAME, FILL_TOKEN, MAKER_TOKEN};

/// The region a GPU's bytes cross through: room for the largest of the game's programs,
/// which crosses whole, and for all but the frames that carry new ground to cross at once.
const REGION: usize = 1 << 20;

/// The tiles the worker is asked for at once: enough that it is never idle for want of a
/// turn of the loop, each held in memory once made until a frame carries it off.
const ORDERS: usize = 8;

/// How long past the realm's making a GPU still being made ready is waited for.
const PATIENCE_NS: u64 = 2 * NANOS_PER_SEC_U64;

/// How long after a frame that could not be described the next is tried: a turn of a
/// display, as no display paces what is not presented.
const AGAIN_NS: u64 = NANOS_PER_SEC_U64 / 60;

pub(crate) type Client = WindowClient<RtWindowTransport>;

/// A GPU and an engine that draws the game on it.
pub(crate) type Ready = Found<Engine>;

/// What the worker is asked for: an engine, then what its frames lack, and to let go of
/// images they are drawn in no more.
enum Ask {
    Ready,
    Make(Order),
    LetGo(Vec<Targets>),
}

enum Answer {
    Ready(Result<Option<Box<Ready>>, String>),
    Made(Made),
    Gone,
}

/// The worker, and the passes it makes images by once it has made an engine.
type Maker = Worker<Option<Arc<Passes>>, Ask, Answer, JobQueue<Ask, Answer>>;
type MakerGuard = WorkerGuard<Option<Arc<Passes>>, Ask, Answer, JobQueue<Ask, Answer>>;

fn work(passes: &mut Option<Arc<Passes>>, ask: &mut Ask) -> Answer {
    match (ask, passes) {
        (Ask::Ready, passes) => {
            let ready = ready();
            if let Ok(Some(ready)) = &ready {
                *passes = Some(Arc::clone(ready.made.passes()));
            }
            Answer::Ready(ready)
        }
        (Ask::LetGo(gone), _) => {
            gone.clear();
            Answer::Gone
        }
        (Ask::Make(order), Some(passes)) => Answer::Made(order.make(passes)),
        // Nothing is asked for before there is an engine.
        (Ask::Make(order), None) => {
            let extents = match *order {
                Order::Targets(extents) => extents,
                Order::Tile(..) => Default::default(),
            };
            Answer::Made(Made::Targets(extents, Err(Error::Stale)))
        }
    }
}

/// An engine on the first GPU that draws the game, of those drivers serve: none where none
/// is served, and why where none of them can.
fn ready() -> Result<Option<Box<Ready>>, String> {
    let mut wanting = Wanting::default();
    let found = first_gpu(REGION, &mut wanting, engine);
    match found.map_err(|why| why.to_string())? {
        Some(ready) => Ok(Some(Box::new(ready))),
        None => wanting.why().map_or(Ok(None), |why| Err(why.to_string())),
    }
}

/// An engine drawing the window's frames on a device.
fn engine(on: (&Device, &Arc<Context>)) -> Result<Engine, Error> {
    Engine::new(on, image_format(FRAMES)?)
}

/// An engine on `gpu`, or why it cannot draw the game.
pub(crate) fn engine_on(gpu: &GpuDeviceDescriptor) -> Result<Ready, Unmade> {
    on_gpu(gpu, REGION, engine)
}

/// State why the CPU draws the game though a GPU may be there.
fn on_the_cpu(reason: &str) {
    app::report(APP_NAME, format_args!("{reason}; the CPU draws the game"));
    record::not_drawn_by_a_gpu(&LogSink, reason);
}

/// A GPU being found and made ready.
pub(crate) struct Bringing(Arc<Maker>);

impl Bringing {
    /// Look for a GPU and make an engine on it off this thread, its worker's later answers
    /// waking `set`.
    pub(crate) fn begin(set: u64) -> Option<Self> {
        let maker = Worker::queued(work, None, WorkerWake::create(), ORDERS).ok()?;
        let maker = Arc::new(maker);
        app::start_worker(APP_NAME, &maker, set, MAKER_TOKEN, "GPU");
        maker.submit(Ask::Ready).ok()?;
        Some(Self(maker))
    }

    /// The window `size` pixels it opens on `client`, its events going to `endpoint`, drawn
    /// by what came of it: `None` where the CPU is to draw the game, which is stated
    /// unless no GPU is served. Nothing is on screen yet, so nothing is kept waiting.
    pub(crate) fn finish(
        self,
        client: &mut Client,
        (endpoint, set): (u64, u64),
        size: (u32, u32),
    ) -> Option<Box<Drawn>> {
        let Self(maker) = self;
        let guard = WorkerGuard::new(&maker);
        let deadline = tairix_rt::clock_get().saturating_add(PATIENCE_NS);
        let reason = match maker.wait_until(deadline) {
            Some(Answer::Ready(Ok(None))) => None,
            Some(Answer::Ready(Ok(Some(ready)))) => {
                let by = (Arc::clone(&maker), guard);
                match Drawn::open(*ready, by, client, (endpoint, set), size) {
                    Ok(drawn) => return Some(Box::new(drawn)),
                    Err(why) => Some(format!("its GPU's window could not be opened: {why}")),
                }
            }
            Some(Answer::Ready(Err(why))) => Some(why),
            Some(Answer::Made(_) | Answer::Gone) | None => {
                Some(String::from("its GPU did not answer in time"))
            }
        };
        // Whatever it answers from here on, no one takes.
        app::unwatch_wake(set, maker.wake());
        if let Some(reason) = reason {
            on_the_cpu(&reason);
        }
        None
    }
}

/// Why a GPU's engine draws the game no more.
pub(crate) enum Ended {
    /// The device refused a frame, or what one is drawn from.
    Device(Error),
    /// The session would not take a frame.
    Window(Errno),
    /// The frame could not be described.
    Client(ClientError),
}

impl From<Error> for Ended {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

impl From<ClientError> for Ended {
    fn from(error: ClientError) -> Self {
        Self::Client(error)
    }
}

impl From<Refused> for Ended {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Window(errno) => Self::Window(errno),
            Refused::Device(error) => Self::Device(error),
        }
    }
}

/// The game's window, drawn by a GPU.
pub(crate) struct Drawn {
    describer: Describer,
    chain: Swapchain<SessionRegions>,
    engine: Engine,
    desk: Desk,
    /// The view the engine's images are for.
    view: Viewport,
    /// Whether the last frame drew all its view wants as it is to look: every mesh at its
    /// own stride, and every ground in its tiles.
    settled: bool,
    /// Whether the last look for an image to draw in found one: another may be had now.
    /// Else an event or an answer tells when there is.
    supplied: bool,
    /// When a frame that could not be described is tried again.
    again_ns: Option<u64>,
    maker: Arc<Maker>,
    _guard: MakerGuard,
}

impl Drawn {
    fn open(
        ready: Ready,
        (maker, guard): (Arc<Maker>, MakerGuard),
        client: &mut Client,
        (endpoint, set): (u64, u64),
        size: (u32, u32),
    ) -> Result<Self, String> {
        let Ready {
            node,
            made: mut engine,
            context,
            device,
        } = ready;
        let view = Viewport::reaching(
            size,
            tairix_wintersun_app::quality::RenderScale::ONE,
            Reach::Whole,
        )
        .map_err(|why| why.to_string())?;
        let targets = engine.passes().targets(view.render(), size);
        engine.fit(targets.map_err(|why| why.to_string())?);
        let spec = WindowSpec {
            event_endpoint: endpoint,
            title: shell::TITLE,
            sizing: shell::SIZING,
            size,
            format: FRAMES,
        };
        let waits = Waits {
            name: APP_NAME,
            set,
            token: FILL_TOKEN,
        };
        let on = (&device, &context);
        let chain = Swapchain::open(client, on, (&spec, PresentMode::Fifo, waits))
            .map_err(|refused| refused.to_string())?;
        record::drawn_by_a_gpu(&LogSink, node);
        Ok(Self {
            describer: Describer::new(),
            chain,
            engine,
            desk: Desk::new(),
            view,
            settled: false,
            supplied: true,
            again_ns: None,
            maker,
            _guard: guard,
        })
    }

    /// The window.
    pub(crate) const fn window(&self) -> u64 {
        self.chain.window()
    }

    /// Its frames' shape.
    pub(crate) const fn mode(&self) -> DisplayMode {
        self.chain.mode()
    }

    /// Whether a frame may be drawn now, rather than once an event or an answer says.
    pub(crate) const fn supplied(&self) -> bool {
        self.supplied
    }

    /// When the next frame may be drawn, it being `now`: none until an event or an answer
    /// says so.
    pub(crate) fn due(&self, now: u64) -> Option<u64> {
        self.supplied.then_some(now).or(self.again_ns)
    }

    /// Whether the last frame is the one its scene goes on being, nothing moving.
    pub(crate) const fn settled(&self) -> bool {
        self.settled
    }

    /// Whether a frame of a scene in which nothing moves is worth drawing: the last was
    /// not all of it, and there is more to put in this one. A frame builds a few of the
    /// meshes it lacks, and reads what tiles have been made.
    pub(crate) fn fuller(&self) -> bool {
        !self.settled && (!self.describer.complete() || self.desk.has_news())
    }

    /// Whether a tile the last frame lacked could not be made: a scene in which nothing
    /// moves, drawn again, would lack it again.
    pub(crate) const fn lacks_for_good(&self) -> bool {
        self.desk.refused()
    }

    /// Whether every frame drawn has reached the screen, or never will.
    pub(crate) const fn idle(&self) -> bool {
        self.chain.idle()
    }

    /// The wake its worker's answers land under.
    pub(crate) fn wake(&self) -> &WorkerWake {
        self.maker.wake()
    }

    /// Take `event`, answering whether it was the swapchain's own.
    pub(crate) fn event(&mut self, event: &WindowEvent) -> bool {
        let own = self.chain.event(event);
        self.supplied |= own;
        own
    }

    /// Look for an image to draw in again: what held the last look back may be gone.
    pub(crate) fn look_again(&mut self) {
        self.supplied = true;
    }

    /// Have the window drawn `size` pixels: the images its frames are drawn in are asked
    /// for as the frames themselves are, so neither waits for the other.
    pub(crate) fn resize(&mut self, size: (u32, u32)) -> Result<(), Ended> {
        self.chain.resize(size)?;
        self.supplied = true;
        let view = Viewport::reaching(size, self.view.scale(), Reach::Whole)?;
        let order = self.desk.expect(&self.engine, (view.render(), size));
        self.put_first(order)
    }

    /// Let the window's frames go, the session having let go of its side, and what they are
    /// drawn in with them, which takes more memory than they do.
    pub(crate) fn release_frames(&mut self) {
        self.chain.release();
        self.desk.leave(&mut self.engine);
        self.hand_over_gone();
    }

    /// Have the window drawn again.
    pub(crate) fn redraw(&mut self) {
        self.chain.reattach();
        self.supplied = true;
    }

    /// Take in what the worker made and the frames the device is done with, `filled` where
    /// the wait reported the fills' wake.
    pub(crate) fn service(&mut self, client: &mut Client, filled: bool) -> Result<(), Ended> {
        self.supplied |= filled;
        let mut refitted = false;
        while let Some(answer) = self.maker.collect() {
            if let Answer::Made(made) = answer {
                refitted |= matches!(made, Made::Targets(..));
                self.supplied = true;
                self.desk.land(made)?;
            }
        }
        if refitted {
            let order = self.desk.expect_still(&self.engine);
            self.put_first(order)?;
        }
        self.chain.service(client, filled)?;
        Ok(())
    }

    /// Hand the worker the images there is no more use for.
    fn hand_over_gone(&mut self) {
        let gone = self.desk.gone();
        if !gone.is_empty() {
            // Refused, they are let go here.
            let _ = self.maker.submit_as(Ask::LetGo(gone), Admit::BoundElseOwn);
        }
    }

    /// Hand the worker the images there is no more use for, then `order`, if any, ahead of
    /// the tiles it has not begun.
    fn put_first(&mut self, order: Option<Order>) -> Result<(), Ended> {
        self.hand_over_gone();
        let Some(order) = order else {
            return Ok(());
        };
        let desk = &mut self.desk;
        self.maker.retain_waiting(|ask| match ask {
            Ask::Ready | Ask::LetGo(_) => true,
            Ask::Make(order) => !desk.withdraws(order),
        });
        self.maker
            .submit_as(Ask::Make(order), Admit::BoundElseOwn)
            .map(drop)
            .map_err(|_| Error::OutOfMemory.into())
    }

    /// Draw and present a frame of `scene` where one may be drawn now, answering what it
    /// cost, or that none may.
    pub(crate) fn draw(
        &mut self,
        client: &mut Client,
        scene: &Scene<'_>,
        (runner, clock): (&dyn JobRunner, &dyn MonotonicClock),
    ) -> Result<Option<FrameTimes>, Ended> {
        (self.supplied, self.again_ns) = (false, None);
        let mode = self.chain.mode();
        let window = (mode.width_px, mode.height_px);
        let scale = scene.detail.resolution.scale();
        let view = Viewport::reaching(window, scale, Reach::Whole)?;
        let extents = (view.render(), window);
        let order = self.desk.fit(&mut self.engine, extents);
        self.put_first(order)?;
        if self.engine.fitted() == Some(extents) {
            self.view = view;
        }
        // Until the images of another size are made the window keeps the frame it has, and
        // until those of another share of it are its frames are drawn at this one.
        if self.view.window() != window || self.engine.fitted().is_none() {
            return Ok(None);
        }
        let Some(Canvas { view, .. }) = self.chain.acquire(client) else {
            return Ok(None);
        };
        let frame = match self.describer.describe(&self.view, scene, runner, clock) {
            Ok(frame) => frame,
            Err(refused) => {
                self.again_ns = Some(clock.now_ns().saturating_add(AGAIN_NS));
                return Err(refused.into());
            }
        };
        let mut times = frame.times();
        let began = clock.now_ns();
        let whole = self.engine.draw(&frame, &mut self.desk, view)?;
        self.settled = whole && self.describer.complete();
        times.record(Pass::Terrain, clock.now_ns().saturating_sub(began));
        times.record_device(self.chain.took_ns().unwrap_or(0));
        let damage = DamageList::whole(&mode).ok_or(ClientError::Viewport)?;
        self.chain.present(client, self.engine.queue(), damage)?;
        while self.maker.room() {
            let Some(order) = self.desk.next_tile() else {
                break;
            };
            if self.maker.submit(Ask::Make(order)).is_err() {
                self.desk.withdraws(&order);
                break;
            }
        }
        self.supplied = true;
        Ok(Some(times))
    }

    /// Close the window, the loop on `set` going on without it: the CPU draws the game from
    /// here on, for `reason`.
    pub(crate) fn give_up(self: Box<Self>, client: &mut Client, set: u64, reason: &str) {
        on_the_cpu(reason);
        for wake in [self.maker.wake(), self.chain.wake()] {
            app::unwatch_wake(set, wake);
        }
        let _ = client.close(self.chain.window());
    }
}

/// What ended a GPU's drawing, as it is stated.
impl core::fmt::Display for Ended {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Device(error) => write!(f, "its GPU refused a frame ({error})"),
            Self::Window(errno) => write!(f, "its GPU's frame was not taken ({errno})"),
            Self::Client(error) => write!(f, "a frame could not be described ({error})"),
        }
    }
}
