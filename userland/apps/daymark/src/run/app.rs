//! The demo in its window: the loop that serves the window and draws the journey in it.

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::sync::Arc;
use core::fmt;

use tairix_abi::driver::display::{DamageList, DisplayMode};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::{WindowEvent, WindowSizeState};
use tairix_abi::Errno;
use tairix_daymark::asked::{self, by_row, Asked, Keys};
use tairix_daymark::fitting::Fitting;
use tairix_daymark::gpu::{Engine, Words};
use tairix_daymark::pace::Pace;
use tairix_daymark::readout::{Hand, Heard, Sizes};
use tairix_daymark::scene::{Frame, Wanted};
use tairix_daymark::watch::Watch;
use tairix_daymark::{record, Refused as Unworked, OPENS, SIZING};
use tairix_font::BitmapFont;
use tairix_gpu::{Context, Device, Error};
use tairix_parallel::Pool;
use tairix_procinfo::{online_cpus, IpcTransport};
use tairix_rt::LogSink;
use tairix_theme::{TextRole, ThemeRegistry};
use tairix_window::app::{self, AppWindow, SessionRegions, EXIT_CHANNEL_LOST};
use tairix_window::gpu::{first_gpu, Found, Wanting};
use tairix_window::standing::Standing;
use tairix_window::swapchain::{
    image_format, Canvas, PresentMode, Refused, Swapchain, Waits, WindowSpec, FRAMES,
};
use tairix_window::{Desktop, EventError, EventMailbox, WindowEvents};

use crate::maker::{Done, Made, Maker, Unmade};
use crate::program::{
    Park, Signals, APP_NAME, EXIT_NOT_DRAWN, EXIT_NO_GPU, EXIT_NO_SCENE, FILL_TOKEN,
};

/// The region a GPU's bytes cross through: room for the largest of the demo's programs, which
/// crosses whole, and for the sea and sky of a frame at once.
pub(crate) const REGION: usize = 1 << 22;

/// The window's title.
const TITLE: &str = "Daymark";

/// How long a frame there was no memory for, or a picture nobody was shown, waits before it
/// is drawn again, and what one is drawn in before it is asked for again.
const AGAIN_NS: u64 = NANOS_PER_SEC_U64;

/// Why the demo draws no more.
enum Ended {
    /// The device refused a frame, or what one is drawn in.
    Device(Error),
    /// The session would not take one.
    Window(Errno),
    /// One could not be worked out.
    Scene(Unworked),
    /// There is no scene to work one out of, or no engine to draw it.
    Unmade(Unmade),
}

impl From<Error> for Ended {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

impl From<Unworked> for Ended {
    fn from(refused: Unworked) -> Self {
        Self::Scene(refused)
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

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Device(error) => write!(f, "the GPU refused a frame ({error})"),
            Self::Window(errno) => write!(f, "a frame was not taken ({errno})"),
            Self::Scene(refused) => write!(f, "{refused}"),
            Self::Unmade(why) => write!(f, "{why}"),
        }
    }
}

impl Ended {
    /// Whether it was refused for want of memory alone: more may be had later, and the demo
    /// goes on with what it has.
    fn passes(&self) -> bool {
        match self {
            Self::Device(error) => error.wants_memory(),
            Self::Window(errno) => *errno == Errno::OutOfMemory,
            Self::Scene(refused) => *refused == Unworked::Memory,
            Self::Unmade(_) => false,
        }
    }

    /// Whether it was of a size the GPU has no image of.
    const fn of_size(&self) -> bool {
        matches!(self, Self::Device(Error::TooLarge))
    }

    /// End the demo for it, stating and recording why.
    fn end(&self) -> i32 {
        undrawn(
            match self {
                Self::Window(_) => EXIT_CHANNEL_LOST,
                Self::Device(_) => EXIT_NOT_DRAWN,
                Self::Scene(_) | Self::Unmade(Unmade::Scene(_)) => EXIT_NO_SCENE,
                Self::Unmade(Unmade::Engine(_)) => EXIT_NO_GPU,
            },
            self,
        )
    }
}

/// End the demo with `code`, nothing drawing it for `reason`, which is stated and recorded.
pub(crate) fn undrawn(code: i32, reason: impl fmt::Display) -> i32 {
    record::not_drawn(&LogSink, &reason.to_string());
    app::fail(APP_NAME, code, reason)
}

/// The desktop the demo is shown on.
struct Look {
    desktop: Desktop,
    themes: ThemeRegistry,
}

impl Look {
    /// How plates are drawn on it.
    fn hand(&self) -> Hand {
        let scale = self.desktop.scale();
        let font = |role| BitmapFont::for_role(self.themes.active().fonts(), role, scale);
        Hand {
            title: font(TextRole::Heading),
            font: font(TextRole::Body),
            scale,
        }
    }

    /// The nanoseconds from one turn of its display to the next.
    fn turn_ns(&self) -> u64 {
        self.desktop.refresh().frame_ns()
    }
}

/// What a key or the menu switches, beside what the journey and the pace keep of it.
struct Chosen {
    /// Whether how fast the demo runs is told.
    statistics: bool,
    /// Whether its colours are the hours'.
    grading: bool,
}

/// The demo.
struct Demo {
    client: AppWindow,
    look: Look,
    endpoint: u64,
    set: u64,
    cores: usize,
    pool: Arc<Pool>,
    /// The GPU's hardware node.
    node: u32,
    device: Device,
    context: Arc<Context>,
    words: Words,
    maker: Maker,
    made: Option<Box<Made>>,
    fitting: Fitting,
    /// Its window, while there is one.
    chain: Option<Swapchain<SessionRegions>>,
    standing: Standing,
    keys: Keys,
    watch: Watch,
    pace: Pace,
    frame: Frame,
    chosen: Chosen,
    heard: Heard,
    /// What was last said of a picture held: its sizes and its triangles.
    still: Option<(Sizes, u64)>,
    /// Whether the next frame would differ from the last though the journey is held.
    changed: bool,
    /// When the next is due where the display is given more than one turn of it.
    next_ns: u64,
    /// Whether it was stated that a frame, or what one is drawn in, was refused, and none was
    /// drawn since.
    short: bool,
    /// When what was refused with nothing to go on with is asked for again.
    retry_ns: Option<u64>,
    witness: Witness,
}

/// What has become of the picture of a moment the demo was opened held at, which is recorded
/// each time it comes to be on screen as it is to look.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Witness {
    /// It was not opened so, or the journey has gone on since.
    None,
    /// It has yet to be presented whole, or was and went to nobody.
    Owed,
    /// It has been presented.
    Presented,
    /// It has been recorded.
    Recorded,
}

/// Show the journey in a window until the demo is asked to quit: from its start, or held
/// `at` so many seconds in. A GPU that turns out not to draw it is left for the next there is.
pub(crate) fn demonstrate(at: Option<f64>) -> i32 {
    let mut client = AppWindow::new();
    let mut look = match app::bring_up_desktop(client.client()) {
        Ok((desktop, themes)) => Look { desktop, themes },
        Err(err) => return app::fail(APP_NAME, err.code(), err),
    };
    let binding = match app::bind_event_mailbox() {
        Ok(binding) => binding,
        Err(err) => return app::fail(APP_NAME, err.code(), err),
    };
    let mut wanting = Wanting::default();
    loop {
        let found = first_gpu(REGION, &mut wanting, |on| {
            Engine::suits(on.0)?;
            Words::new(on, image_format(FRAMES)?)
        });
        let found = match found {
            Ok(Some(found)) => found,
            Ok(None) => {
                let none = "no GPU is served to draw the demo";
                return undrawn(EXIT_NO_GPU, wanting.why().unwrap_or(none));
            }
            Err(why) => return undrawn(EXIT_NO_GPU, why),
        };
        let node = found.node;
        let on = (binding.endpoint(), binding.set());
        let mut demo = match Demo::new(client, look, on, found, at) {
            Ok(demo) => demo,
            Err(why) => return app::fail(APP_NAME, EXIT_NO_SCENE, why),
        };
        let why = match demo.run() {
            Ok(code) => return code,
            Err(why) => why,
        };
        demo.close();
        demo.maker.unwatch(demo.set);
        Demo { client, look, .. } = demo;
        if !wanting.add(node, why) {
            return undrawn(EXIT_NO_GPU, "there is no memory to try another GPU in");
        }
    }
}

/// Whether the demo goes on.
type Goes = Result<bool, Ended>;

/// The pixels across and down of a window whose frames are `mode`.
const fn extent(mode: &DisplayMode) -> (u32, u32) {
    (mode.width_px, mode.height_px)
}

impl Demo {
    fn new(
        client: AppWindow,
        look: Look,
        (endpoint, set): (u64, u64),
        found: Found<Words>,
        at: Option<f64>,
    ) -> Result<Self, &'static str> {
        let Found {
            node,
            made: words,
            context,
            device,
        } = found;
        let cores = online_cpus(&IpcTransport);
        let pool = Arc::new(app::pool_across(APP_NAME, cores, "working out the sea"));
        Ok(Self {
            maker: Maker::begin((&device, &context), &pool, set)?,
            client,
            look,
            endpoint,
            set,
            cores,
            pool,
            node,
            device,
            context,
            words,
            made: None,
            fitting: Fitting::default(),
            chain: None,
            standing: Standing::new(),
            keys: Keys::default(),
            watch: Watch::new(at.unwrap_or(0.0), at.is_some()),
            pace: Pace::new(),
            frame: Frame::default(),
            chosen: Chosen {
                statistics: false,
                grading: true,
            },
            heard: Heard::default(),
            still: None,
            changed: true,
            next_ns: 0,
            short: false,
            retry_ns: None,
            witness: at.map_or(Witness::None, |_| Witness::Owed),
        })
    }

    /// Open its window and serve it until the demo is asked to quit: the code it ends with.
    ///
    /// # Errors
    ///
    /// Why this GPU will not draw it, which another may yet.
    fn run(&mut self) -> Result<i32, Error> {
        self.declare();
        match self.open() {
            Ok(()) => {}
            Err(Ended::Device(why)) => return Err(why),
            Err(ended) => return Ok(ended.end()),
        }
        let Some(session) = self.client.client().session() else {
            return Ok(app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                "the desktop did not identify itself",
            ));
        };
        let signals = Signals::default();
        let events = WindowEvents::new(Park {
            mailbox: EventMailbox::new(self.endpoint, session),
            set: self.set,
            signals: &signals,
        });
        self.serve(events, &signals)
    }

    /// Serve the window and draw in it until the demo is asked to quit, or there turns out to
    /// be no engine for this GPU.
    fn serve(
        &mut self,
        mut events: WindowEvents<Park<'_>>,
        signals: &Signals,
    ) -> Result<i32, Error> {
        loop {
            // Before the first wait too: there is something to show from the start, and a
            // scene made where no worker was granted is there already.
            match self.turn(signals) {
                Ok(()) => {}
                Err(Ended::Unmade(Unmade::Engine(why))) => return Err(why),
                Err(ended) => return Ok(ended.end()),
            }
            signals.due_ns.set(self.wakes());
            let mut read = events.wait(self.client.client());
            loop {
                match self.take(read) {
                    Ok(None) => {}
                    Ok(Some(true)) => return Ok(0),
                    Ok(Some(false)) => break,
                    Err(code) => return Ok(code),
                }
                read = events.try_wait(self.client.client());
            }
        }
    }

    /// Take one read of the events: whether the demo is to quit, or, nothing being left to
    /// read, is not; or nothing where there may be more.
    fn take(&mut self, read: Result<Option<WindowEvent>, EventError>) -> Result<Option<bool>, i32> {
        match read {
            Ok(Some(event)) => match self.apply(&event) {
                Ok(true) => Ok(None),
                Ok(false) => Ok(Some(true)),
                Err(ended) => Err(ended.end()),
            },
            Ok(None) => Ok(Some(false)),
            // A malformed event is consumed and refused; those after it are read.
            Err(EventError::Undecodable(_)) => Ok(None),
            Err(EventError::Refused(refused)) => {
                self.refused(&refused);
                Ok(None)
            }
            Err(EventError::Mailbox(_)) => {
                Err(app::fail(APP_NAME, EXIT_CHANNEL_LOST, "event channel lost"))
            }
        }
    }

    /// Take in what the desktop refused.
    fn refused(&mut self, refused: &tairix_window::Refused) {
        let Some(chain) = &mut self.chain else {
            return app::report(APP_NAME, refused);
        };
        if app::refused_create(refused, chain.window()) {
            // There never was one. The demo stays on the icon bar, where a click asks for
            // another.
            app::report(APP_NAME, refused);
            self.leave();
        } else if chain.refused(refused) {
            let bare = !chain.has_frames();
            self.state(refused);
            if bare {
                self.later();
            }
        } else {
            app::report(APP_NAME, refused);
        }
    }

    /// What is done once all there is to read has been: what the workers made and the
    /// desktop changed taken in, and a frame drawn where one is due.
    fn turn(&mut self, signals: &Signals) -> Result<(), Ended> {
        if signals.desktop.replace(false) {
            let Look { desktop, themes } = &mut self.look;
            match app::adopt_desktop(desktop, themes) {
                // What is said of a picture held is said anew, in the words' new size.
                Ok(moved) => {
                    self.changed |= moved;
                    self.still = self.still.filter(|_| !moved);
                }
                Err(err) => app::report(APP_NAME, format_args!("desktop change refused: {err}")),
            }
        }
        let along = signals.along.replace(false);
        if along || (self.made.is_none() && !self.words.says()) {
            let share = self.maker.along().share(along);
            if self.made.is_none() {
                self.words.say(self.look.hand().making(share), (0, 0));
            }
        }
        self.landed();
        // First, as what is asked for with no worker to do it is there to be taken at once.
        let now = tairix_rt::clock_get();
        if signals.memory.replace(false) || self.retry_ns.is_some_and(|at| at <= now) {
            self.relieved()?;
        }
        self.made(signals.made.replace(false))?;
        self.serviced(signals.filled.replace(false))?;
        self.fit()?;
        let now = tairix_rt::clock_get();
        if self.due().is_some_and(|due| due <= now) {
            match self.draw(now) {
                Ok(drawn) => self.short &= !drawn,
                Err(ended) => {
                    self.bear(ended, false)?;
                    self.again();
                }
            }
        }
        Ok(())
    }

    /// Draw the picture again in a while: nobody was shown the last.
    fn again(&mut self) {
        (self.changed, self.next_ns) = (true, tairix_rt::clock_get() + AGAIN_NS);
    }

    /// Ask again in a while for what was refused, there being nothing to go on with.
    fn later(&mut self) {
        self.retry_ns = Some(tairix_rt::clock_get() + AGAIN_NS);
    }

    /// What was refused may be had now: ask for it, and draw the frame that waits on it.
    fn relieved(&mut self) -> Result<(), Ended> {
        self.retry_ns = None;
        self.fitting.again();
        let given = self.standing.extent();
        if let Some(chain) = self.chain.as_mut().filter(|chain| !chain.released()) {
            match given.filter(|_| chain.has_frames()) {
                // Those it has may be of a size it has had to keep.
                Some(given) => chain.resize(given)?,
                None => chain.reattach(),
            }
        }
        if self.short {
            self.next_ns = 0;
        }
        Ok(())
    }

    /// State `refused`, once until a frame is drawn again.
    fn state(&mut self, refused: impl fmt::Display) {
        if !core::mem::replace(&mut self.short, true) {
            app::report(APP_NAME, refused);
        }
    }

    /// Go on though `refused`, stated once until a frame is drawn again: where that was for
    /// want of memory alone or, it having what it was drawn in before as `keeps` says, where
    /// the GPU has no image so large.
    fn bear(&mut self, refused: Ended, keeps: bool) -> Result<(), Ended> {
        if !(refused.passes() || keeps && refused.of_size()) {
            return Err(refused);
        }
        self.state(refused);
        Ok(())
    }

    /// Take every answer that has landed: a frame the desktop is done with is one more to
    /// draw in, and nothing else is asked of it.
    fn landed(&mut self) {
        while let Some(answer) = self.client.take_answer() {
            if let Some(chain) = &mut self.chain {
                chain.answered(&answer);
            }
        }
    }

    /// Present what is ready, `filled` saying whether a frame was filled since, and see what
    /// has become of the window.
    fn serviced(&mut self, filled: bool) -> Result<(), Ended> {
        let moves = self.moves();
        let Some(chain) = &mut self.chain else {
            return Ok(());
        };
        let refused = chain.service(self.client.client(), filled).err();
        let window = extent(&chain.mode());
        self.changed |= chain.fresh();
        if self.witness == Witness::Presented && chain.idle() {
            self.witness = if chain.shows_newest() {
                record::held_shown(&LogSink, window);
                Witness::Recorded
            } else {
                Witness::Owed
            };
        }
        // Refused one size's frames it has those it had, or has others made.
        let keeps = chain.has_frames() || chain.coming().is_some();
        // No later frame shows a still picture in its place.
        if chain.unseen() && !(moves || self.changed) {
            self.again();
        }
        let Some(refused) = refused else {
            return Ok(());
        };
        self.bear(refused.into(), keeps)?;
        if keeps {
            self.again();
        } else {
            self.later();
        }
        Ok(())
    }

    /// Take in what the worker made.
    fn made(&mut self, woken: bool) -> Result<(), Ended> {
        self.maker.heard(woken);
        while let Some(done) = self.maker.done() {
            match done {
                Done::All(made) => {
                    self.made = Some(made.map_err(Ended::Unmade)?);
                    record::drawn(&LogSink, self.node);
                }
                Done::Targets(Ok(made)) => {
                    let serve = self.fitting.made(self.wanted(), self.fitted());
                    let engine = self.made.as_deref_mut().map(|made| &mut made.engine);
                    let Some(engine) = engine.filter(|_| serve) else {
                        self.maker.let_go(Some(made));
                        continue;
                    };
                    if engine.fitted().is_none() {
                        // Until now there was nothing but that plate to see.
                        self.words.say(None, (0, 0));
                        self.still = None;
                    }
                    self.maker.let_go(engine.fit(made));
                }
                Done::Targets(Err(error)) => self.unfitted(error)?,
                Done::Gone => continue,
            }
            self.changed = true;
        }
        Ok(())
    }

    /// The size frames are drawn at, once there are images to draw them in.
    fn fitted(&self) -> Option<(u32, u32)> {
        self.made.as_ref().and_then(|made| made.engine.fitted())
    }

    /// Whether the picture goes on by itself: not one held, nor the plate there is until the
    /// scene is made.
    fn moves(&self) -> bool {
        self.fitted().is_some() && !self.watch.held()
    }

    /// The size frames are to be drawn at, where there is a window to draw them for.
    fn wanted(&self) -> Option<(u32, u32)> {
        let chain = self.chain.as_ref().filter(|chain| !chain.released())?;
        let window = extent(&chain.mode());
        // Held, there is no speed to keep up, and it is shown as well as it can be.
        Some(if self.watch.held() {
            window
        } else {
            self.pace.extent(window)
        })
    }

    /// Ask for images to draw frames in where those there are are of another size than
    /// frames are to be.
    fn fit(&mut self) -> Result<(), Ended> {
        let drawing = self.made.is_some() && self.standing.on_show();
        let Some(wanted) = self.wanted().filter(|_| drawing) else {
            return Ok(());
        };
        let asked = self.fitting.next(wanted, self.fitted());
        let refused = asked.and_then(|extent| self.maker.targets(extent).err());
        refused.map_or(Ok(()), |refused| self.unfitted(refused))
    }

    /// The images last asked for are not to be had, as `refused` says: frames are drawn in
    /// those there are, or others are asked for, now or, where there are none, in a while.
    fn unfitted(&mut self, refused: Error) -> Result<(), Ended> {
        let blank = self.fitting.refused(self.wanted(), self.fitted());
        self.bear(refused.into(), !blank)?;
        if blank {
            self.later();
        }
        Ok(())
    }

    /// When the next frame is due, where one may be drawn and there is anything new in it.
    fn due(&self) -> Option<u64> {
        let drawable = self.fitted().is_some() || self.words.says();
        let supplied = self.chain.as_ref().is_some_and(Swapchain::supplied);
        let new = self.moves() || self.changed || self.words.news();
        (drawable && self.standing.on_show() && supplied && new).then_some(self.next_ns)
    }

    /// When the loop is to turn whatever else happens: for the next frame, for what is asked
    /// for again, or at once where what the worker was asked for is there already.
    fn wakes(&self) -> Option<u64> {
        let made = self.maker.answered().then_some(0);
        [self.due(), self.retry_ns, made]
            .into_iter()
            .flatten()
            .min()
    }

    /// The nanoseconds from one frame to the next, as they are paced.
    fn beat_ns(&self) -> u64 {
        u64::from(self.pace.turns()) * self.look.turn_ns()
    }

    /// Draw the next frame, begun at `now`, where there is an image to draw it in: whether
    /// there was.
    fn draw(&mut self, now: u64) -> Result<bool, Ended> {
        let beat = self.beat_ns();
        let fitted = self.fitted();
        let Some(chain) = &mut self.chain else {
            return Ok(false);
        };
        let client = self.client.client();
        let mode = chain.mode();
        let window = extent(&mode);
        let Some(Canvas { view, .. }) = chain.acquire(client) else {
            return Ok(false);
        };
        let (queue, cores, extent) = match self.made.as_deref_mut().zip(fitted) {
            None => {
                self.words.alone((view, window))?;
                (self.words.queue(), 0, window)
            }
            Some((Made { scene, engine }, fitted)) => {
                self.watch.go_on(now);
                let wanted = Wanted {
                    extent: fitted,
                    window,
                    graded: self.chosen.grading,
                };
                let moment = self.watch.moment(beat);
                scene.work_out(&moment, &wanted, &mut self.frame, &*self.pool)?;
                engine.draw(&self.frame, (view, window), Some(&mut self.words))?;
                let took = tairix_rt::clock_get().saturating_sub(now);
                (engine.queue(), took, fitted)
            }
        };
        let damage = DamageList::whole(&mode).ok_or(Ended::Window(Errno::OutOfRange))?;
        chain.present(client, queue, damage)?;
        // Whole, and at the size the desktop last gave the window.
        let whole =
            fitted == Some(window) && self.standing.extent().is_none_or(|given| given == window);
        if whole && self.witness == Witness::Owed {
            self.witness = Witness::Presented;
        }
        self.changed = false;
        let took = chain.took_ns().unwrap_or(0);
        self.paced(now, (took, cores), (extent, window));
        Ok(true)
    }

    /// Take in what the frame begun at `now` cost, drawn at `sizes`, and say how fast frames
    /// come where that is asked for, or how large one held is.
    fn paced(&mut self, now: u64, (device, cores): (u64, u64), sizes: Sizes) {
        let triangles = self.made.as_ref().map(|made| made.engine.triangles());
        let Some(triangles) = triangles.filter(|_| !self.watch.held()) else {
            self.next_ns = 0;
            self.heard.forget();
            let still = triangles.map(|triangles| (sizes, triangles));
            // Each thing said is another frame, so it is said once.
            if let Some((sizes, triangles)) = still.filter(|_| still != self.still) {
                self.still = still;
                if self.chosen.statistics {
                    let hand = self.look.hand();
                    self.words.say(hand.held(sizes, triangles), hand.corner());
                }
            }
            return;
        };
        self.still = None;
        // Until frames come as large as they are to be, they say nothing of those that will.
        if sizes.0 == self.pace.extent(sizes.1) {
            self.pace.hear(device, cores, self.look.turn_ns());
        }
        let beat = self.beat_ns();
        self.next_ns = if self.pace.turns() == 1 {
            // The display hands out an image as it turns, which is pace enough.
            0
        } else {
            let next = self.next_ns.max(1) + beat;
            // One begun too late for its turn begins the beat anew.
            if next < now {
                now + beat
            } else {
                next
            }
        };
        let speed = self.heard.hear((device, cores), triangles, now);
        if let Some(speed) = speed.filter(|_| self.chosen.statistics) {
            let hand = self.look.hand();
            let plate = hand.speed(&speed, sizes, self.cores);
            self.words.say(plate, hand.corner());
        }
    }

    /// Take one event, answering whether the demo goes on.
    fn apply(&mut self, event: &WindowEvent) -> Goes {
        let window = self.chain.as_ref().map(Swapchain::window);
        if event.window_id().is_some() && event.window_id() != window {
            return Ok(true);
        }
        if self.chain.as_mut().is_some_and(|chain| chain.event(event)) {
            return Ok(true);
        }
        let moved = self.standing.hear(event);
        if moved.let_go {
            self.keys.let_go();
        }
        if moved.on_show {
            self.away();
        }
        match *event {
            WindowEvent::Resized {
                width_px,
                height_px,
                ..
            } => {
                self.fitting.again();
                // The picture is another once the window takes that size up.
                if let Some(chain) = &mut self.chain {
                    chain.resize((width_px, height_px))?;
                }
                if self.witness != Witness::None {
                    self.witness = Witness::Owed;
                }
            }
            WindowEvent::Key { key, .. } => {
                if let Some(asked) = self.keys.take(&key) {
                    return self.asked(asked);
                }
            }
            WindowEvent::Pointer { x, y, action, .. } => {
                if let Some(extent) = self.extent() {
                    self.changed |= self.watch.pointer((x, y), extent, action);
                }
            }
            WindowEvent::CloseRequested { .. } => self.close(),
            WindowEvent::ContentReleased { .. } => {
                if let Some(chain) = &mut self.chain {
                    chain.release();
                }
                self.unfit();
            }
            WindowEvent::RedrawRequested { .. } => {
                if let Some(chain) = &mut self.chain {
                    chain.reattach();
                }
                (self.changed, self.next_ns) = (true, 0);
            }
            WindowEvent::AppBarMenu { item, .. } => {
                if let Some(asked) = by_row(item) {
                    return self.asked(asked);
                }
            }
            WindowEvent::AppBarDefault => {
                self.opened()?;
            }
            _ => {}
        }
        Ok(true)
    }

    /// Do what is asked, answering whether the demo goes on.
    fn asked(&mut self, asked: Asked) -> Goes {
        match asked {
            Asked::Quit => return Ok(false),
            Asked::Hold => {
                self.watch.hold(!self.watch.held());
                self.heard.forget();
                self.fitting.again();
                self.witness = Witness::None;
            }
            Asked::Skip(_) | Asked::Restart => {
                if let Asked::Skip(by) = asked {
                    self.watch.skip(by);
                } else {
                    self.watch.restart();
                }
                // No row of the menu is ticked for where the journey is.
                self.changed = true;
                return Ok(true);
            }
            Asked::Statistics => {
                self.chosen.statistics = !self.chosen.statistics;
                self.heard.forget();
                self.still = None;
                if self.made.is_some() {
                    self.words.say(None, (0, 0));
                }
            }
            Asked::Grading => self.chosen.grading = !self.chosen.grading,
            Asked::Upscaling => {
                self.pace.upscale(!self.pace.upscales());
                self.next_ns = 0;
                self.heard.forget();
                self.fitting.again();
            }
            Asked::FullScreen | Asked::Windowed => {
                let full = self.standing.state().is_fullscreen();
                if self.opened()? && (full || asked == Asked::FullScreen) {
                    self.come_forward();
                    self.take_state(self.standing.fullscreen_toggle());
                }
                return Ok(true);
            }
        }
        self.changed = true;
        self.declare();
        Ok(true)
    }

    /// Ask for the window back where its user has put it aside: what is asked of it from the
    /// icon bar is to be seen.
    fn come_forward(&mut self) {
        let Some(chain) = self.chain.as_ref().filter(|_| !self.standing.on_show()) else {
            return;
        };
        let window = chain.window();
        if let Err(err) = self.client.client().activate_window(window) {
            app::report(APP_NAME, format_args!("the window was not shown: {err}"));
        }
    }

    /// Ask the desktop for the window in `state`.
    fn take_state(&mut self, state: WindowSizeState) {
        let (Some(chain), Some(state)) = (&self.chain, self.standing.request(state)) else {
            return;
        };
        let window = chain.window();
        if let Err(err) = self.client.client().set_size_state(window, state) {
            app::report(APP_NAME, format_args!("size state refused: {err}"));
        }
    }

    /// The window's extent, while there is one.
    fn extent(&self) -> Option<(u32, u32)> {
        self.chain.as_ref().map(|chain| extent(&chain.mode()))
    }

    /// Nothing is shown for a while: no time passes by it, and nothing is heard of it.
    fn away(&mut self) {
        self.watch.away();
        self.heard.forget();
    }

    /// Whether there is a window, opened here where there was none. Where the desktop or the
    /// GPU would not have one now the demo says so and stays on the icon bar, where a click
    /// asks again.
    fn opened(&mut self) -> Result<bool, Ended> {
        if self.chain.is_some() {
            return Ok(true);
        }
        match self.open() {
            Ok(()) => Ok(true),
            Err(refused) if refused.passes() || matches!(refused, Ended::Window(_)) => {
                app::report(APP_NAME, refused);
                Ok(false)
            }
            Err(ended) => Err(ended),
        }
    }

    /// Open the window.
    fn open(&mut self) -> Result<(), Ended> {
        let spec = WindowSpec {
            event_endpoint: self.endpoint,
            title: TITLE,
            sizing: SIZING,
            size: self.look.desktop.window_size(OPENS.0, OPENS.1),
            format: FRAMES,
        };
        let waits = Waits {
            name: APP_NAME,
            set: self.set,
            token: FILL_TOKEN,
        };
        let on = (&self.device, &self.context);
        let client = self.client.client();
        let opened = Swapchain::open(client, on, (&spec, PresentMode::Fifo, waits))?;
        self.chain = Some(opened);
        (self.standing, self.changed, self.next_ns) = (Standing::new(), true, 0);
        self.fitting.again();
        Ok(())
    }

    /// Close the window, the demo staying on the icon bar.
    fn close(&mut self) {
        if let Some(window) = self.leave() {
            let _ = self.client.client().close(window);
        }
    }

    /// Have no window from here on, answering which there was: what its frames are drawn in
    /// goes with it.
    fn leave(&mut self) -> Option<u64> {
        let chain = self.chain.take()?;
        app::unwatch_wake(self.set, chain.wake());
        self.unfit();
        self.keys.let_go();
        self.away();
        self.retry_ns = None;
        Some(chain.window())
    }

    /// Let go of the images frames are drawn in, on the worker. What was said over them goes
    /// with them: alone it would be all there is to see until there are others.
    fn unfit(&mut self) {
        if let Some(made) = &mut self.made {
            self.maker.let_go(made.engine.unfit());
            self.words.say(None, (0, 0));
            self.still = None;
        }
    }

    /// Declare what its slot on the icon bar offers. Refused, the demo goes on in the slot
    /// the desktop gives its window, which opens no menu.
    fn declare(&mut self) {
        let declared = asked::declaration(self.endpoint, |asks| match asks {
            Asked::Hold => self.watch.held(),
            Asked::Statistics => self.chosen.statistics,
            Asked::Grading => self.chosen.grading,
            Asked::Upscaling => self.pace.upscales(),
            _ => false,
        });
        if let Err(refused) = tairix_window::declare_app_bar(self.client.client(), declared) {
            app::report(APP_NAME, format_args!("{refused}"));
        }
    }
}
