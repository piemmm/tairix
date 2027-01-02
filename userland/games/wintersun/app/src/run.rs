//! The `WinterSun.app` bundle's `Run` entry point: the game client.
//!
//! Everything with behaviour lives in the host-tested library
//! (`tairix_wintersun_app`); this binary composes it over the live window
//! channel:
//!
//! * one window, whose three size states are asked for and adopted from
//!   the compositor's answer rather than assumed;
//! * one `port_bind`-bound event mailbox the client parks on, carrying
//!   the next frame's deadline so a still window costs no spin;
//! * a worker the chunk generation is handed to, because a frame owes
//!   the window a picture and cannot wait on a realm being solved;
//! * the frame drawn by a GPU where one can draw the game, the window its
//!   swapchain (`drawn`), and otherwise by the CPU, straight into the
//!   window's own surface where the render scale is native and through a
//!   resample only when the degradation ladder has shrunk the target;
//! * the player's figure: the default preset read once, before the window
//!   opens, from the bundle's own `Resources/`, and posed each frame at the
//!   moment that frame shows;
//! * the player's graphics choice, read once before the window opens and
//!   written through a worker where an interaction in the settings window
//!   settles, so no frame waits on the store;
//! * the icon-bar slot's *Settings…* row, and the settings window it opens on
//!   the same channel and event mailbox, its picture retained and repainted
//!   only where its controls report a change;
//! * `--reference-scene`: the one fixed scene (`reference`) in the same
//!   window, drawn only when the window's extent changes and shown again when
//!   the session asks for the window's picture, so a picture of the window can
//!   be checked against the scene drawn elsewhere: its ground, and the CPU's
//!   frames of it, are made on a worker, so a resize never holds the window's
//!   events.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy,
//! and fmt still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "run"))]
extern crate alloc;

#[cfg(all(freestanding, feature = "run"))]
#[path = "run/drawn.rs"]
mod drawn;

#[cfg(all(freestanding, feature = "run"))]
#[path = "run/timed.rs"]
mod timed;

#[cfg(all(freestanding, feature = "run"))]
mod program {
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::cell::Cell;

    use tairix_abi::driver::display::{DamageList, DisplayMode};
    use tairix_abi::fs::OpenFlags;
    use tairix_abi::input::KeyInput;
    use tairix_abi::window_ipc::{WindowEvent, WindowSizing};
    use tairix_abi::{Errno, ProcId};
    use tairix_appdata::RtHost;
    use tairix_appdata::{Opening, Publication, PublishWorker, Settings};
    use tairix_controls::damage::{self, Repaint};
    use tairix_controls::Keystroke;
    use tairix_geometry::Region;
    use tairix_log::{Event, Sink};
    use tairix_parallel::{JobRunner, Pool};
    use tairix_raster::surface::Surface;
    use tairix_rt::io::{StdInfo, Write};
    use tairix_rt::sync::WorkerWake;
    use tairix_rt::work::{Worker, WorkerGuard};
    use tairix_rt::{ClockDelay, File, LogSink};
    use tairix_theme::ThemeRegistry;
    use tairix_util::defer::JobQueue;
    use tairix_window::app::{self, AppWindow, Wake, WindowPane, EXIT_CHANNEL_LOST};
    use tairix_window::desktop::Desktop;
    use tairix_window::standing::Standing;
    use tairix_window::{
        damage_in, key_input_event, pointer_input_events, pointer_point, Answer, EventDrain,
        EventError, EventMailbox, EventSource, Parked, WindowClient, WindowEvents,
    };
    use tairix_wintersun_app::appbar::{self, BarCommand};
    use tairix_wintersun_app::budget::{FrameTimes, Governor};
    use tairix_wintersun_app::camera::{realm_bounds, Camera, Zoom};
    use tairix_wintersun_app::cli::{self, drawn_seed_record, CliError, Launch, USAGE};
    use tairix_wintersun_app::error::ClientError;
    use tairix_wintersun_app::figures::{submerged, Cast};
    use tairix_wintersun_app::frame::{Renderer, Scene};
    use tairix_wintersun_app::graphics::Graphics;
    use tairix_wintersun_app::input::{Command, Controls, Zoom as ZoomWay};
    use tairix_wintersun_app::landfall::{landfall, Landfall};
    use tairix_wintersun_app::light::{Sky, Sun};
    use tairix_wintersun_app::pacing::{Cadence, Motion, Pacer};
    use tairix_wintersun_app::presets;
    use tairix_wintersun_app::quality::{Detail, Ladder, RenderScale, Resolution};
    use tairix_wintersun_app::settings::{self, Request, SettingsWindow, Shown};
    use tairix_wintersun_app::shell;
    use tairix_wintersun_app::terrain::{Ask, ChunkDesk, HeldGround, Holding, Made, RoadDecals};
    use tairix_wintersun_app::view::{Reach, Reduced, Viewport};
    use tairix_wintersun_app::{record, reference};
    use tairix_wintersun_art::cache::MaterialCache;
    use tairix_wintersun_art::decal::{Bounds, Decal, Fray};
    use tairix_wintersun_art::splat::Warp;
    use tairix_wintersun_figure::actor::Actor;
    use tairix_wintersun_figure::identity::{Identity, RECORD_LEN};
    use tairix_wintersun_figure::motion::{Clips, Set};
    use tairix_wintersun_figure::reference as figures;
    use tairix_wintersun_figure::species::Species;
    use tairix_wintersun_net::client::{Intent, IntentKind};
    use tairix_wintersun_net::value::{
        ChunkCoord, EntityId, EntityKind, Facing, TickInstant, TickPhase, WorldPoint,
    };
    use tairix_wintersun_rules::clock::TickRate;
    use tairix_wintersun_rules::entity::SpawnSpec;
    use tairix_wintersun_rules::stat::Stats;
    use tairix_wintersun_rules::terrain::ChunkTerrain;
    use tairix_wintersun_rules::zone::Zone;
    use tairix_wintersun_world::cache::GroundCache;
    use tairix_wintersun_world::chunk::Chunk;
    use tairix_wintersun_world::land::RealmLand;
    use tairix_wintersun_world::params::RealmParams;
    use tairix_wintersun_world::realm::RealmField;

    use crate::drawn::{Bringing, Drawn, Ended};

    /// The wait-set token the chunk worker's answer wake arrives under.
    const QUARRY_TOKEN: u64 = app::FIRST_APP_TOKEN;

    /// The wait-set token the graphics store worker's answer wake arrives
    /// under.
    const PUBLISH_TOKEN: u64 = app::FIRST_APP_TOKEN + 1;

    /// The wait-set token the reference scene's worker's answer wake arrives
    /// under.
    const SCENE_TOKEN: u64 = app::FIRST_APP_TOKEN + 2;

    /// The wait-set token the answers of the worker making what a GPU's frames
    /// lack arrive under, and the one its swapchain's fills do.
    pub(crate) const MAKER_TOKEN: u64 = app::FIRST_APP_TOKEN + 3;
    pub(crate) const FILL_TOKEN: u64 = app::FIRST_APP_TOKEN + 4;

    /// Exit code for a realm that would not generate.
    const EXIT_NO_REALM: i32 = 85;

    /// Exit code for a player whose figure could not be built.
    const EXIT_NO_FIGURE: i32 = 86;

    /// Exit code for a reference scene that could not be drawn.
    pub(crate) const EXIT_NO_SCENE: i32 = 87;

    /// Exit code for a command line outside the grammar.
    const EXIT_USAGE: i32 = 2;

    /// The body the camera follows: an ordinary entity of the local zone,
    /// so it walks around hills rather than through them.
    const PLAYER_KIND: EntityKind = EntityKind(1);

    /// The name this program states its refusals under.
    pub(crate) const APP_NAME: &str = "wintersun";

    /// The client's park: its event mailbox, the chunk worker's answer
    /// wake, and the deadline of the next frame it owes.
    struct Park<'a> {
        mailbox: EventMailbox,
        set: u64,
        /// The chunk worker, or `None` for a scene whose ground is solved
        /// before it is drawn.
        quarry: Option<&'a Quarry>,
        /// The graphics store worker, or `None` for a scene that keeps no
        /// choice.
        publisher: Option<&'a Publisher>,
        /// The wake of the reference scene's worker, or `None` in play.
        scene: Option<&'a WorkerWake>,
        /// What the loop and the park tell each other.
        signals: &'a Signals,
    }

    /// What the loop and its park tell each other, through cells because one
    /// writes just before the other reads, on the one thread both run on.
    #[derive(Default)]
    struct Signals {
        /// When the next frame is due, or `None` when the client owes none —
        /// a window with no seat, where the park carries no deadline at all
        /// and the CPU is given up entirely.
        deadline_ns: Cell<Option<u64>>,
        /// Set when the park woke for a change of memory-pressure band,
        /// cleared when the loop gives the caches back.
        pressure_moved: Cell<bool>,
        /// Set when the park woke for a new desktop state, cleared when the
        /// loop adopts it.
        desktop_moved: Cell<bool>,
        /// Set when the park woke for something a GPU's frames lacked being
        /// made, and for one of its frames being filled, each cleared as the
        /// loop takes it in.
        made: Cell<bool>,
        filled: Cell<bool>,
    }

    impl EventDrain for Park<'_> {
        fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
            self.mailbox.try_next(event)
        }
    }

    impl EventSource for Park<'_> {
        fn park(&mut self) -> Result<Parked, Errno> {
            let woken = match self.signals.deadline_ns.get() {
                // One-shot, to the frame actually owed: no periodic tick,
                // and no timer armed at all while the game is not running.
                Some(deadline) => match app::park_until(self.set, deadline)? {
                    Some(woken) => woken,
                    None => return Ok(Parked::Interrupted),
                },
                None => app::park(self.set)?,
            };
            match woken {
                Wake::App(QUARRY_TOKEN) => {
                    // The readiness is a level peek, so leaving it
                    // undrained would report ready for ever and turn the
                    // park into a spin.
                    if let Some(quarry) = self.quarry {
                        quarry.wake.drain();
                    }
                    Ok(Parked::Interrupted)
                }
                Wake::App(PUBLISH_TOKEN) => {
                    if let Some(publisher) = self.publisher {
                        publisher.wake().drain();
                    }
                    Ok(Parked::Interrupted)
                }
                Wake::App(SCENE_TOKEN) => {
                    if let Some(scene) = self.scene {
                        scene.drain();
                    }
                    Ok(Parked::Interrupted)
                }
                Wake::App(MAKER_TOKEN) => {
                    self.signals.made.set(true);
                    Ok(Parked::Interrupted)
                }
                Wake::App(FILL_TOKEN) => {
                    self.signals.filled.set(true);
                    Ok(Parked::Interrupted)
                }
                // The band moved, so the material tiles the frame holds
                // and the worn ground are given back before the next frame
                // or chunk asks for more. The loop does it.
                Wake::PressureChanged => {
                    self.signals.pressure_moved.set(true);
                    Ok(Parked::Interrupted)
                }
                // The settings window is drawn in the desktop's scale and
                // appearance, so the loop adopts the new one before it paints.
                Wake::DesktopChanged => {
                    self.signals.desktop_moved.set(true);
                    Ok(Parked::Interrupted)
                }
                Wake::Event | Wake::PressureUnchanged | Wake::App(_) => Ok(Parked::Served),
            }
        }
    }

    /// The audit sink the material cache charges a refusal through.
    struct Journal;

    impl Sink for Journal {
        fn write_event(&self, event: &Event<'_>) {
            app::report(APP_NAME, event.message);
        }
    }

    /// The machine's memory, which the material cache is a small share of.
    ///
    /// Asked once, before the window opens. A system that will not say
    /// admits no tiles rather than a guessed amount, and the materials are
    /// drawn in their flat tones.
    fn cache_backing_bytes() -> usize {
        match tairix_procinfo::memory_total_bytes(&tairix_procinfo::IpcTransport) {
            Ok(total) => usize::try_from(total).unwrap_or(usize::MAX),
            Err(err) => {
                app::report(
                    APP_NAME,
                    format_args!(
                        "memory size unavailable ({err:?}); materials drawn in their flat tones"
                    ),
                );
                0
            }
        }
    }

    /// The ground generator, run off the frame loop.
    ///
    /// Solving a chunk is many frames of relief, water and biome work, so
    /// the loop *asks* and collects what has arrived. Ground that has not
    /// come back yet is not drawn: the sky shows where it will stand.
    struct Quarry {
        desk: tairix_rt::sync::Mutex<ChunkDesk<Made>>,
        signal: tairix_rt::sync::Condvar,
        wake: tairix_rt::sync::WorkerWake,
        land: RealmLand,
        /// The blocks the realm's fine ground is worn in, kept between
        /// chunks: taken only by whichever thread is solving.
        ground: tairix_rt::sync::Mutex<GroundCache>,
    }

    impl Quarry {
        fn new(land: RealmLand, ground: GroundCache) -> Self {
            Self {
                desk: tairix_rt::sync::Mutex::new(ChunkDesk::new()),
                signal: tairix_rt::sync::Condvar::new(),
                wake: tairix_rt::sync::WorkerWake::create(),
                land,
                ground: tairix_rt::sync::Mutex::new(ground),
            }
        }

        /// Ask for `ask`, or — with no worker to take it — make it here.
        /// Slower on a single core, never ground that never comes.
        ///
        /// The desk holds one request, so a newer ask displaces an older
        /// one that has not been taken. That is the right policy here:
        /// the nearest missing ground is always the best thing to be
        /// making, and a displaced ask is simply made again next frame if
        /// it is still wanted.
        fn request(&self, ask: Ask, armed: bool) -> Option<Made> {
            if !armed {
                return Some(self.answer(ask));
            }
            if self.desk.lock().ask(ask) {
                self.signal.notify_one();
            }
            None
        }

        fn answer(&self, ask: Ask) -> Made {
            match ask {
                Ask::Solve(coord) => self.solve(coord),
                Ask::Far(coords) => Made::far(&coords, &self.land),
            }
        }

        fn collect(&self) -> Option<Made> {
            self.desk.lock().collect()
        }

        /// Whether an ask would be taken now, so a loop that would only have
        /// it declined does not choose one.
        fn takes_asks(&self) -> bool {
            self.desk.lock().takes_asks()
        }

        /// Ask the worker to leave, and wake it so it can.
        fn stop(&self) {
            self.desk.lock().stop();
            self.signal.notify_all();
        }

        /// Give back the worn ground the pressure band no longer allows.
        /// Never waits: a thread solving holds the ground, and gives back
        /// what the band no longer allows once its solve is done.
        fn give_back(&self) {
            if let Some(mut ground) = self.ground.try_lock() {
                ground.enforce_pressure();
            }
        }

        fn solve(&self, coord: ChunkCoord) -> Made {
            let mut ground = self.ground.lock();
            let solved = Made::solved(coord, &self.land, &mut *ground);
            // A band that moved while this held the ground found it held.
            ground.enforce_pressure();
            solved
        }

        fn serve(&self) {
            loop {
                let job = {
                    let mut desk = self.desk.lock();
                    loop {
                        if desk.stopping() {
                            return;
                        }
                        if let Some(job) = desk.next_job() {
                            break job;
                        }
                        desk = self.signal.wait(desk);
                    }
                };
                let answer = self.answer(job);
                if self.desk.lock().deliver(answer) {
                    self.wake.nudge();
                }
            }
        }
    }

    /// The realm the client is looking at, and the ground it holds.
    struct World {
        params: RealmParams,
        warp: Warp,
        fray: Fray,
        holding: Holding,
    }

    impl World {
        fn new(params: RealmParams) -> Self {
            Self {
                params,
                warp: Warp::new(params.seed()),
                fray: Fray::new(params.seed()),
                holding: Holding::new(),
            }
        }

        /// The ground held.
        fn ground(&self) -> &HeldGround {
            self.holding.ground()
        }

        /// Give back the ground `camera` no longer needs through `view`, and
        /// ask the quarry for the nearest it needs and has not got.
        ///
        /// One ask, because the desk holds one: asking for the nearest
        /// whenever the desk would take one fills the view outward from the
        /// player and re-asks for anything a newer ask displaced, with no
        /// list of outstanding requests to keep in step with what is still
        /// visible.
        fn request_visible(
            &mut self,
            camera: &Camera,
            view: &Viewport,
            quarry: &Quarry,
            armed: bool,
        ) {
            if armed && !quarry.takes_asks() {
                return;
            }
            let focus = camera.focus();
            let ground = self.holding.ground();
            let floor = ground.height_at(focus).unwrap_or(0);
            let Ok(seen) = camera.perspective(view, floor, |at| ground.height_at(at)) else {
                return;
            };
            let Some(ask) = self.holding.next_ask(self.params, &seen, focus) else {
                return;
            };
            if let Some(made) = quarry.request(ask, armed) {
                self.take(made);
            }
        }

        /// Hold what the quarry made, saying what is news.
        fn take(&mut self, made: Made) {
            if let Some(why) = self.holding.take(made) {
                app::report(APP_NAME, why);
            }
        }
    }

    /// The worker the graphics choice is written through, off the frame loop.
    type Publisher = PublishWorker<Graphics>;

    /// The desktop the windows are drawn for: its scale, and the theme its
    /// appearance selects.
    struct Look {
        desktop: Desktop,
        themes: ThemeRegistry,
    }

    /// The settings window on screen: its pane on the game's own channel, the
    /// picture retained between paints, and what of that picture is owed.
    struct SettingsPane {
        pane: WindowPane,
        surface: Surface,
        content: SettingsWindow,
        owed: Repaint,
    }

    impl SettingsPane {
        /// Open the window on `client`.
        fn open(
            client: &mut WindowClient<app::RtWindowTransport>,
            endpoint: u64,
            shown: Shown,
            look: &Look,
        ) -> Result<Self, String> {
            let content = SettingsWindow::new(shown, look.desktop.scale(), look.themes.active());
            let (width, height) = content.extent();
            let surface = Surface::new(width, height)
                .ok_or_else(|| String::from("no memory for the settings window"))?;
            let mode = app::mode_for(width, height);
            let pane = WindowPane::open(
                client,
                endpoint,
                &mode,
                settings::TITLE,
                WindowSizing::Fixed,
            )
            .map_err(|err| alloc::format!("{err}"))?;
            Ok(Self {
                pane,
                surface,
                content,
                owed: Repaint::Whole,
            })
        }

        /// The session's id for the window.
        const fn id(&self) -> u64 {
            self.pane.id()
        }

        /// Owe what `sink` reports.
        fn owe(&mut self, sink: Region) {
            self.owed.merge(Repaint::Parts(sink));
        }

        /// Paint what is owed into the retained picture and present only
        /// that.
        fn paint(
            &mut self,
            client: &mut WindowClient<app::RtWindowTransport>,
            look: &Look,
        ) -> Result<(), Errno> {
            // A region the session gave back holds none of the pixels a part
            // would leave standing.
            if self.pane.content_released() {
                self.owed = Repaint::Whole;
            }
            if self.owed.is_clean() {
                return Ok(());
            }
            let area = self.owed.area(self.surface.width(), self.surface.height());
            let (content, scale, theme) =
                (&self.content, look.desktop.scale(), look.themes.active());
            damage::paint_parts(&mut self.surface, area.rects(), |surface| {
                content.render(surface, scale, theme);
            });
            let Some(rect) = damage_in(self.pane.mode(), area.bounds()) else {
                self.owed = Repaint::clean();
                return Ok(());
            };
            match self.pane.present(client, &self.surface, rect) {
                Ok(()) => {
                    self.owed = Repaint::clean();
                    Ok(())
                }
                Err(err) => {
                    self.owed = Repaint::Whole;
                    Err(err)
                }
            }
        }

        /// Re-seat the window for the desktop `look` now describes, at the
        /// extent it wants there.
        fn refit(&mut self, client: &mut WindowClient<app::RtWindowTransport>, look: &Look) {
            let wanted = self.content.fit(look.desktop.scale(), look.themes.active());
            self.adopt_extent(client, wanted, look);
        }

        /// Re-map the window to `extent` where the session allows it, lay the
        /// content out in whichever extent the frame then has, and owe it
        /// whole.
        fn adopt_extent(
            &mut self,
            client: &mut WindowClient<app::RtWindowTransport>,
            (width, height): (u32, u32),
            look: &Look,
        ) {
            if (width, height) != (self.surface.width(), self.surface.height()) {
                let _ =
                    self.pane
                        .resize_with(client, &app::mode_for(width, height), &mut self.surface);
            }
            self.content.set_extent(
                (self.surface.width(), self.surface.height()),
                look.desktop.scale(),
                look.themes.active(),
            );
            self.owed = Repaint::Whole;
        }
    }

    /// Everything the loop owns between frames.
    struct Session<'a> {
        /// The channel, and the window where the CPU draws it.
        window: AppWindow,
        /// The window where a GPU does.
        drawn: Option<Box<Drawn>>,
        /// Why a GPU draws the window no more, until the loop has the CPU do.
        ended: Option<Ended>,
        standing: Standing,
        camera: Camera,
        follow: Motion,
        /// The way the player's body faced at the last tick.
        facing: Facing,
        pacer: Pacer,
        controls: Controls,
        governor: Governor,
        renderer: Renderer,
        cache: MaterialCache,
        scaled: Reduced,
        times: FrameTimes,
        cast: Cast<'a>,
        /// When the player's figure was last posed.
        posed_ns: Option<u64>,
        /// Whether the last frame was refused, so a run of them is reported
        /// once.
        refusing: bool,
        /// The player's graphics choice.
        choice: Publication<Graphics>,
        /// The worker that choice is written through, or `None` for a scene
        /// that keeps none.
        publisher: Option<&'a Publisher>,
        /// The settings window, while it is open.
        settings: Option<SettingsPane>,
        /// The desktop the windows are drawn for.
        look: Look,
        /// The mailbox every window's events are addressed to, and the
        /// wait-set the loop parks on.
        endpoint: u64,
        set: u64,
        /// Whether the last settings present was refused, so a run of them
        /// is reported once.
        settings_refusing: bool,
        /// Whether the session has asked for the window's whole picture
        /// since one was last presented.
        redraw_asked: bool,
    }

    /// The window's side of a session: the window, the desktop it is drawn
    /// for, the mailbox its events reach, and the wait-set they wake.
    struct Opened {
        window: AppWindow,
        drawn: Option<Box<Drawn>>,
        look: Look,
        endpoint: u64,
        set: u64,
    }

    impl<'a> Session<'a> {
        /// A session over `opened`, looking at `start` in a realm `bounds`
        /// wide with `cast` standing in it, keeping `choice` through
        /// `publisher` and its tiles in `cache`.
        fn new(
            opened: Opened,
            (start, bounds): (WorldPoint, Bounds),
            cast: Cast<'a>,
            choice: Publication<Graphics>,
            publisher: Option<&'a Publisher>,
            cache: MaterialCache,
        ) -> Self {
            let Opened {
                window,
                drawn,
                look,
                endpoint,
                set,
            } = opened;
            let governor = Governor::new(reach(drawn.as_deref()));
            Self {
                window,
                drawn,
                ended: None,
                standing: Standing::new(),
                camera: Camera::new(start, Zoom::DEFAULT, bounds),
                follow: Motion::still(start),
                facing: Facing(0),
                pacer: Pacer::new(TickRate::default_rate()),
                controls: Controls::new(),
                governor,
                renderer: Renderer::new(),
                cache,
                scaled: Reduced::default(),
                times: FrameTimes::new(),
                cast,
                posed_ns: None,
                refusing: false,
                choice,
                publisher,
                settings: None,
                look,
                endpoint,
                set,
                settings_refusing: false,
                redraw_asked: false,
            }
        }

        /// The game's window.
        fn window_id(&self) -> Option<u64> {
            match &self.drawn {
                Some(drawn) => Some(drawn.window()),
                None => self.window.window_id(),
            }
        }

        /// Its shape.
        fn mode(&self) -> Option<DisplayMode> {
            match &self.drawn {
                Some(drawn) => Some(drawn.mode()),
                None => self.window.mode().copied(),
            }
        }

        /// The CPU draws the game from here on, in a window of its own: the
        /// GPU's was lost for `reason`. The exit code where none can be
        /// asked for ends the client.
        fn fall_back(&mut self, reason: &Ended) -> Result<(), i32> {
            let Some(drawn) = self.drawn.take() else {
                return Ok(());
            };
            let reason = alloc::format!("{reason}");
            drawn.give_up(self.window.client(), self.set, &reason);
            self.standing = Standing::new();
            // The window its keys went down in tells of none coming up.
            self.controls.release_all();
            self.governor = Governor::new(Reach::Capped);
            open_window(&mut self.window, &self.look.desktop, self.endpoint)
        }
    }

    /// How much of the window what draws it reaches: a GPU's engine all of it.
    fn reach(drawn: Option<&Drawn>) -> Reach {
        match drawn {
            Some(_) => Reach::Whole,
            None => Reach::Capped,
        }
    }

    /// Advance the simulation by `ticks` and record where the player got
    /// to.
    fn simulate(
        zone: &mut Zone,
        player: EntityId,
        world: &World,
        session: &mut Session<'_>,
        ticks: u32,
    ) {
        if ticks == 0 {
            return;
        }
        // Held ground is kept in coordinate order, so this refusal is a
        // broken invariant, said rather than stepped over.
        let Ok(terrain) = ChunkTerrain::new(world.ground().solved()) else {
            app::report(
                APP_NAME,
                "held ground is out of order; the game did not step",
            );
            return;
        };
        for _ in 0..ticks {
            let intent = Intent {
                sequence: zone.tick() + 1,
                sampled: TickInstant {
                    tick: zone.tick(),
                    phase: TickPhase(0),
                },
                kind: IntentKind::Move(session.controls.direction()),
            };
            let _ = zone.submit(player, &intent);
            if zone.step(&terrain).is_err() {
                return;
            }
            if let Some(entity) = zone.entity(player) {
                session.follow.observe(entity.at());
                session.facing = entity.facing();
            }
        }
    }

    /// Move the player's figure to where this frame shows its body, over the
    /// real time since it was last posed, in the water it stands in there.
    fn pose_player(session: &mut Session<'_>, chunks: &[Chunk], player: EntityId, now: u64) {
        let at = session.follow.at(session.pacer.alpha());
        // A paused game shows the moment it paused at, so no time passes for
        // its figure either.
        let nanos = match session.posed_ns {
            Some(then) if !session.pacer.paused() => now.saturating_sub(then),
            _ => 0,
        };
        session.posed_ns = Some(now);
        let depth = ChunkTerrain::new(chunks).map_or(0, |terrain| submerged(&terrain, at));
        let facing = session.facing;
        if let Some(figure) = session.cast.get_mut(player) {
            if let Err(err) = figure.step(nanos, at, facing, depth) {
                app::report(
                    APP_NAME,
                    format_args!("the player's figure could not move: {err}"),
                );
            }
        }
    }

    /// The detail frames are drawn at: the player's own, or where `auto` has
    /// the ladder.
    fn in_force(session: &Session<'_>) -> Detail {
        session
            .choice
            .live()
            .fixed()
            .unwrap_or_else(|| session.governor.ladder().detail())
    }

    /// The deepest step of the ladder that still draws figures readably in a
    /// `mode` window at the camera's zoom.
    fn readable_floor(session: &Session<'_>, mode: &DisplayMode) -> Ladder {
        let window = (mode.width_px, mode.height_px);
        Ladder::floor(
            window,
            reach(session.drawn.as_deref()),
            session.camera.zoom(),
        )
    }

    /// The coarsest render scale that still draws figures readably in the
    /// game's window at its zoom.
    fn readable(session: &Session<'_>) -> Resolution {
        session.mode().map_or(Resolution::Half, |mode| {
            readable_floor(session, &mode).detail().resolution
        })
    }

    /// Pose the player's figure for the moment this frame shows, then draw
    /// and present the frame — on `auto`, no deeper down the ladder than the
    /// window and the zoom let figures stay readable.
    ///
    /// Answers whether a frame was drawn, so only one that was is measured
    /// against the budget.
    fn draw(
        session: &mut Session<'_>,
        world: &World,
        decals: &[Decal<'_>],
        player: EntityId,
        runner: &dyn JobRunner,
        now: u64,
    ) -> Result<bool, i32> {
        let Some(mode) = session.mode() else {
            return Ok(false);
        };
        if *session.choice.live() == Graphics::Auto {
            let floor = readable_floor(session, &mode);
            session.governor.hold(floor);
        }
        match draw_frame(session, (world, decals), player, runner, now, &mode) {
            Ok(drawn) => {
                session.refusing = false;
                Ok(drawn)
            }
            // Its frames are the CPU's from here on, the next of them soon.
            Err(Unpresented::Ended(ended)) => {
                session.fall_back(&ended)?;
                Ok(false)
            }
            // Said once for a run of refused frames rather than once a frame.
            Err(Unpresented::Refused(err)) => {
                if !core::mem::replace(&mut session.refusing, true) {
                    app::report(APP_NAME, format_args!("frames refused: {err}"));
                }
                Ok(false)
            }
            Err(Unpresented::Lost(err)) => Err(app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                format_args!("present refused ({err})"),
            )),
        }
    }

    /// Why a frame did not reach the window.
    enum Unpresented {
        /// It could not be drawn, and nothing was presented.
        Refused(ClientError),
        /// The session would not take it.
        Lost(Errno),
        /// A GPU draws the game no more.
        Ended(Ended),
    }

    impl From<Ended> for Unpresented {
        fn from(ended: Ended) -> Self {
            match ended {
                // No fault of the GPU's: it is described again, as the CPU's is.
                Ended::Client(err) => Self::Refused(err),
                ended => Self::Ended(ended),
            }
        }
    }

    impl From<ClientError> for Unpresented {
        fn from(err: ClientError) -> Self {
            Self::Refused(err)
        }
    }

    impl From<Errno> for Unpresented {
        fn from(err: Errno) -> Self {
            Self::Lost(err)
        }
    }

    /// Draw the frame `mode`'s window shows and present it, answering whether
    /// one was, and withholding one that could not be drawn so the window
    /// keeps the last one that was.
    fn draw_frame(
        session: &mut Session<'_>,
        (world, decals): (&World, &[Decal<'_>]),
        player: EntityId,
        runner: &dyn JobRunner,
        now: u64,
        mode: &DisplayMode,
    ) -> Result<bool, Unpresented> {
        let detail = in_force(session);
        pose_player(session, world.ground().solved(), player, now);
        let scene = Scene {
            camera: session.camera,
            ground: world.ground(),
            decals,
            fray: &world.fray,
            warp: &world.warp,
            sun: Sun::daylight(),
            sky: Sky::daylight(),
            detail,
            cast: &session.cast,
        };

        if let Some(drawn) = &mut session.drawn {
            let took = drawn.draw(session.window.client(), &scene, (runner, &ClockDelay))?;
            session.times = took.unwrap_or(session.times);
            return Ok(took.is_some());
        }
        let view = Viewport::new(mode.width_px, mode.height_px, detail.resolution.scale())?;
        let (renderer, cache, scaled) = (
            &mut session.renderer,
            &mut session.cache,
            &mut session.scaled,
        );
        let mut times = FrameTimes::new();
        let Some(whole) = DamageList::whole(mode) else {
            return Ok(false);
        };
        session.window.try_present(&whole, |surface| {
            view.draw_into(surface, scaled, |target| {
                renderer.render(target, &view, &scene, cache, runner, &ClockDelay)
            })
            .map(|measured| times = measured)
        })??;
        session.times = times;
        Ok(true)
    }

    /// What one read of the event stream came to.
    enum Served {
        /// An event was read, and applied or refused.
        Applied,
        /// Nothing was waiting.
        Empty,
        /// The client stops, with this exit code.
        Stop(i32),
    }

    /// Apply one read of the event stream.
    fn serve(session: &mut Session<'_>, read: Result<Option<WindowEvent>, EventError>) -> Served {
        match read {
            Ok(Some(event)) => {
                if apply(session, &event) {
                    if let Some(pane) = session.settings.take() {
                        let _ = pane.pane.close(session.window.client());
                    }
                    let _ = match session.drawn.take() {
                        Some(drawn) => session.window.client().close(drawn.window()),
                        None => session.window.close(),
                    };
                    return Served::Stop(0);
                }
                Served::Applied
            }
            // A malformed frame is consumed and refused; the stream goes on.
            Err(EventError::Undecodable(_)) => Served::Applied,
            Err(EventError::Refused(refused)) => {
                app::report(APP_NAME, refused);
                // A game window the desktop would not open leaves the client
                // nothing to be.
                let drawn = session.drawn.as_ref().map(|drawn| drawn.window());
                if session.window.refused(&refused)
                    || drawn.is_some_and(|window| app::refused_create(&refused, window))
                {
                    return Served::Stop(app::fail(
                        APP_NAME,
                        EXIT_CHANNEL_LOST,
                        "the desktop would not open the window",
                    ));
                }
                let settings = session.settings.as_ref().map(SettingsPane::id);
                if settings.is_some_and(|pane| app::refused_create(&refused, pane)) {
                    session.settings = None;
                    declare_app_bar(session.window.client(), session.endpoint, false);
                }
                Served::Applied
            }
            Ok(None) => {
                take_answers(session);
                Served::Empty
            }
            Err(EventError::Mailbox(_)) => {
                Served::Stop(app::fail(APP_NAME, EXIT_CHANNEL_LOST, "event channel lost"))
            }
        }
    }

    /// Take every answer that has landed: a frame given back to the settings
    /// window presents what was drawn behind it, the game window's the shell
    /// presents itself, and nothing else is asked for.
    fn take_answers(session: &mut Session<'_>) {
        while let Some(answer) = session.window.take_answer() {
            let Answer::FrameReturned { window_id } = answer else {
                continue;
            };
            let Session {
                window,
                settings,
                drawn,
                ..
            } = session;
            if let Some(drawn) = drawn.as_mut().filter(|drawn| drawn.window() == window_id) {
                drawn.look_again();
            }
            if let Some(pane) = settings.as_mut().filter(|pane| pane.id() == window_id) {
                let _ = pane.pane.present_deferred(window.client(), &pane.surface);
            }
        }
    }

    /// Apply one delivered window event, answering whether the client
    /// should stop.
    ///
    /// An event names the window it is for, so the settings window's go to
    /// it; one naming neither window is for a window that has just closed,
    /// and has nowhere to land.
    fn apply(session: &mut Session<'_>, event: &WindowEvent) -> bool {
        let window = event.window_id();
        if window.is_some() && window == session.settings.as_ref().map(SettingsPane::id) {
            if let Some(request) = settings_event(session, event) {
                requested(session, request);
            }
            return false;
        }
        if window.is_some() && window != session.window_id() {
            return false;
        }
        if let Some(drawn) = &mut session.drawn {
            if drawn.event(event) {
                return false;
            }
        }
        let moved = session.standing.hear(event);
        if moved.let_go {
            session.controls.release_all();
        }
        if let Some(drawn) = session.drawn.as_mut().filter(|_| moved.on_show) {
            drawn.look_again();
        }
        match *event {
            WindowEvent::Resized {
                width_px,
                height_px,
                ..
            } => match &mut session.drawn {
                Some(drawn) => {
                    if let Err(ended) = drawn.resize((width_px, height_px)) {
                        session.ended = Some(ended);
                    }
                }
                None => {
                    session.window.resize(app::mode_for(width_px, height_px));
                }
            },
            WindowEvent::Key { key, .. } => {
                if let Some(command) = session.controls.apply_key(&key) {
                    return command_applied(session, command);
                }
            }
            WindowEvent::Pointer { x, y, action, .. } => {
                session.controls.apply_pointer(x, y, action);
            }
            WindowEvent::CloseRequested { .. } => return true,
            WindowEvent::ContentReleased { .. } => match &mut session.drawn {
                Some(drawn) => drawn.release_frames(),
                None => session.window.release_frames(),
            },
            WindowEvent::RedrawRequested { .. } => {
                session.redraw_asked = true;
                if let Some(drawn) = &mut session.drawn {
                    drawn.redraw();
                }
            }
            WindowEvent::AppBarMenu { item, .. } => match BarCommand::from_item(item) {
                Some(BarCommand::Settings) => open_settings(session),
                Some(BarCommand::Quit) => return true,
                None => {}
            },
            _ => {}
        }
        false
    }

    /// Feed one of the settings window's own events to it, answering what
    /// the player asked of the client.
    fn settings_event(session: &mut Session<'_>, event: &WindowEvent) -> Option<Request> {
        let pane = session.settings.as_mut()?;
        let (scale, theme) = (session.look.desktop.scale(), session.look.themes.active());
        let mut sink = damage::sink();
        let asked = match *event {
            WindowEvent::Pointer { x, y, action, .. } => {
                let mut asked = None;
                for input in pointer_input_events(action, pointer_point(x, y)) {
                    if let Some(request) = pane.content.on_pointer(&input, scale, theme, &mut sink)
                    {
                        asked = Some(request);
                    }
                }
                asked
            }
            WindowEvent::Key {
                key: pressed @ KeyInput::Pressed { .. },
                ..
            } => Keystroke::pressed(key_input_event(pressed), tairix_rt::clock_get())
                .and_then(|stroke| pane.content.on_key(stroke, scale, theme, &mut sink)),
            WindowEvent::Resized {
                width_px,
                height_px,
                ..
            } => {
                pane.adopt_extent(
                    session.window.client(),
                    (width_px, height_px),
                    &session.look,
                );
                None
            }
            WindowEvent::CloseRequested { .. } => Some(Request::Close),
            WindowEvent::ContentReleased { .. } => {
                pane.pane.release_frames();
                None
            }
            _ => None,
        };
        pane.owe(sink);
        asked
    }

    /// Step what the settings window's held controls have brought due.
    fn advance_settings(session: &mut Session<'_>) {
        let (scale, theme) = (session.look.desktop.scale(), session.look.themes.active());
        let Some(pane) = session.settings.as_mut() else {
            return;
        };
        let now = tairix_rt::clock_get();
        if pane.content.deadline_ns(now).is_some_and(|due| due <= now) {
            let mut sink = damage::sink();
            pane.content.advance(now, scale, theme, &mut sink);
            pane.owe(sink);
        }
    }

    /// Carry out what the settings window asked for.
    fn requested(session: &mut Session<'_>, request: Request) {
        match request {
            Request::Preview(graphics) => choose(session, graphics),
            Request::Settle(graphics) => {
                choose(session, graphics);
                if let (Some(publisher), Some(job)) = (session.publisher, session.choice.settle()) {
                    if publisher.submit(job) {
                        collect_published(session);
                    }
                }
            }
            Request::Close => close_settings(session),
        }
    }

    /// Draw with `graphics` from the next frame on, starting `auto` afresh
    /// from full detail when that is what the player has just chosen.
    fn choose(session: &mut Session<'_>, graphics: Graphics) {
        let was = *session.choice.live();
        session.choice.edit(&was, &graphics);
        entered(session, was);
    }

    /// The live choice may have moved from `was`.
    fn entered(session: &mut Session<'_>, was: Graphics) {
        if *session.choice.live() == Graphics::Auto && was != Graphics::Auto {
            session.governor.restart();
        }
    }

    /// Adopt every answer the store worker has landed.
    fn collect_published(session: &mut Session<'_>) {
        let Some(publisher) = session.publisher else {
            return;
        };
        let was = *session.choice.live();
        let mut refusals = Vec::new();
        if tairix_appdata::collect_published(publisher, &mut session.choice, &mut refusals) {
            entered(session, was);
        }
        for refusal in refusals {
            app::report(APP_NAME, refusal);
        }
    }

    /// See the choice's writes out before the program ends, so the last one
    /// is never dropped with the worker.
    fn see_out(publisher: &Publisher, choice: &mut Publication<Graphics>) {
        let mut refusals = Vec::new();
        tairix_appdata::see_out_published(publisher, choice, &mut refusals);
        for refusal in refusals {
            app::report(APP_NAME, refusal);
        }
    }

    /// What the settings window shows now.
    fn shown(session: &Session<'_>) -> Shown {
        Shown {
            graphics: *session.choice.live(),
            detail: in_force(session),
            readable: readable(session),
        }
    }

    /// Open the settings window, if it is not open already.
    fn open_settings(session: &mut Session<'_>) {
        if session.settings.is_some() {
            return;
        }
        let shown = shown(session);
        match SettingsPane::open(
            session.window.client(),
            session.endpoint,
            shown,
            &session.look,
        ) {
            Ok(pane) => {
                session.settings = Some(pane);
                declare_app_bar(session.window.client(), session.endpoint, true);
            }
            Err(reason) => app::report(
                APP_NAME,
                format_args!("the settings window could not open: {reason}"),
            ),
        }
    }

    /// Close the settings window, if it is open.
    fn close_settings(session: &mut Session<'_>) {
        if let Some(pane) = session.settings.take() {
            if let Err(err) = pane.pane.close(session.window.client()) {
                app::report(
                    APP_NAME,
                    format_args!("the settings window's close was refused: {err}"),
                );
            }
            declare_app_bar(session.window.client(), session.endpoint, false);
        }
    }

    /// Bring the settings window up to date with what the client is doing,
    /// and present whatever of it moved.
    fn refresh_settings(session: &mut Session<'_>) {
        if session.settings.is_none() {
            return;
        }
        let shown = shown(session);
        let Some(pane) = session.settings.as_mut() else {
            return;
        };
        let (scale, theme) = (session.look.desktop.scale(), session.look.themes.active());
        let mut sink = damage::sink();
        pane.content.show(shown, scale, theme, &mut sink);
        pane.owe(sink);
        match pane.paint(session.window.client(), &session.look) {
            Ok(()) => session.settings_refusing = false,
            Err(err) => {
                if !core::mem::replace(&mut session.settings_refusing, true) {
                    app::report(
                        APP_NAME,
                        format_args!("the settings window's frames were refused: {err}"),
                    );
                }
            }
        }
    }

    /// Adopt the desktop the session published, if the park said it moved.
    fn adopt_desktop(session: &mut Session<'_>, moved: &Cell<bool>) {
        if !moved.replace(false) {
            return;
        }
        match app::adopt_desktop(&mut session.look.desktop, &mut session.look.themes) {
            Ok(true) => {
                if let Some(pane) = session.settings.as_mut() {
                    pane.refit(session.window.client(), &session.look);
                }
            }
            Ok(false) => {}
            Err(err) => app::report(APP_NAME, format_args!("desktop change refused: {err}")),
        }
    }

    /// Declare the client's icon-bar slot, its *Settings…* row disabled while
    /// the settings window is open.
    ///
    /// A refused declaration is an answer, not a death: the client carries on
    /// in the slot the session derives from its window, which opens no menu.
    fn declare_app_bar(
        client: &mut WindowClient<app::RtWindowTransport>,
        endpoint: u64,
        settings_open: bool,
    ) {
        let declared = appbar::declaration(endpoint, settings_open);
        if let Err(refused) = tairix_window::declare_app_bar(client, declared) {
            app::report(APP_NAME, format_args!("{refused}"));
        }
    }

    /// Act on a client command, answering whether the client should stop.
    fn command_applied(session: &mut Session<'_>, command: Command) -> bool {
        match command {
            Command::Quit => return true,
            Command::Zoom(way) => {
                let moved = match way {
                    ZoomWay::In => session.camera.zoom().nearer(),
                    ZoomWay::Out => session.camera.zoom().further(),
                };
                if let Some(zoom) = moved {
                    session.camera.set_zoom(zoom);
                }
            }
            Command::Resize(want) => {
                let want = if want.is_fullscreen() {
                    session.standing.fullscreen_toggle()
                } else {
                    want
                };
                if let Some(ask) = session.standing.request(want) {
                    if let Some(id) = session.window_id() {
                        if let Err(err) = session.window.client().set_size_state(id, ask) {
                            app::report(APP_NAME, format_args!("size state refused: {err}"));
                        }
                    }
                }
            }
        }
        false
    }

    /// A seed for a world nobody named, drawn from the kernel's randomness.
    ///
    /// A terrain seed guards no secret, so where the random source refuses
    /// the clock names the world instead, and says so.
    fn drawn_seed() -> u64 {
        let mut bytes = [0u8; 8];
        if tairix_rt::random_fill(&mut bytes).is_ok() {
            u64::from_le_bytes(bytes)
        } else {
            app::report(
                APP_NAME,
                "no random seed to be had; the clock names this world",
            );
            tairix_rt::clock_get()
        }
    }

    /// Leave a drawn seed on `stdinfo` once its world is generated, so the same
    /// world can be opened again even by a session that goes no further.
    fn report_drawn_seed(seed: u64) {
        let mut line = [0u8; cli::SEED_RECORD_BYTES];
        if let Ok(length) = drawn_seed_record(seed, &mut line) {
            let _ = StdInfo.write_all(&line[..length]);
        }
    }

    /// Open the game's window at the size the budget is stated for, as the
    /// desktop's scale lays it out and no larger than its screen, answering
    /// the exit code a window that could not be asked for ends the client
    /// with; the desktop's refusal arrives later, and ends it too.
    fn open_window(window: &mut AppWindow, desktop: &Desktop, endpoint: u64) -> Result<(), i32> {
        let (width, height) = desktop.window_size(shell::OPEN_WIDTH, shell::OPEN_HEIGHT);
        let mode = app::mode_for(width, height);
        window
            .open(endpoint, &mode, shell::TITLE, shell::SIZING)
            .map_err(|err| app::fail(APP_NAME, err.code(), err))
    }

    /// Open the game's window: drawn by what came of `gpu`, or in `window` by the
    /// CPU. The exit code where neither can be asked for ends the client.
    fn open_drawn(
        (window, gpu): (&mut AppWindow, Option<Bringing>),
        desktop: &Desktop,
        (endpoint, set): (u64, u64),
    ) -> Result<Option<Box<Drawn>>, i32> {
        let size = desktop.window_size(shell::OPEN_WIDTH, shell::OPEN_HEIGHT);
        let drawn = gpu.and_then(|gpu| gpu.finish(window.client(), (endpoint, set), size));
        if drawn.is_none() {
            open_window(window, desktop, endpoint)?;
        }
        Ok(drawn)
    }

    /// The client's whole life.
    ///
    /// Exit codes: `0` when the player leaves or short help is served, `2` for
    /// a command line outside the grammar, and otherwise the reason the
    /// client could not go on, stated on `stderr`.
    fn main() -> i32 {
        let launch = match tairix_rt::args().as_deref().map(cli::parse) {
            Some(Ok(launch)) => launch,
            Some(Err(CliError::Usage)) | None => return app::fail(APP_NAME, EXIT_USAGE, USAGE),
        };
        // The world to play and whether its seed was drawn, or none for the
        // reference scene.
        let world = match launch {
            Launch::Help => return tairix_help::print_own_short_help(APP_NAME, Some(USAGE)),
            Launch::Time => return crate::timed::time(),
            Launch::ReferenceScene => None,
            Launch::Play(named) => {
                Some(named.map_or_else(|| (drawn_seed(), true), |seed| (seed, false)))
            }
        };
        let mut window = AppWindow::new();
        let look = match app::bring_up_desktop(window.client()) {
            Ok((desktop, themes)) => Look { desktop, themes },
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };
        let binding = match app::bind_event_mailbox() {
            Ok(binding) => binding,
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };
        let Some((seed, drawn)) = world else {
            return reference_scene(window, look, binding.endpoint(), binding.set());
        };

        // Made ready while the realm is generated, which takes longer.
        let gpu = Bringing::begin(binding.set());
        let params = RealmParams::default_realm(seed);
        let Ok(field) = RealmField::generate(params) else {
            return app::fail(APP_NAME, EXIT_NO_REALM, "the realm could not be generated");
        };
        if drawn {
            report_drawn_seed(seed);
        }
        let Ok(set) = Set::new() else {
            return app::fail(
                APP_NAME,
                EXIT_NO_FIGURE,
                "the motion set could not be built",
            );
        };
        let Ok(clips) = set.clips() else {
            return app::fail(
                APP_NAME,
                EXIT_NO_FIGURE,
                "the motion set's clips could not be built",
            );
        };
        play((window, gpu), look, &binding, field, &clips)
    }

    /// Play in the realm `field` holds, with figures moving through `clips`,
    /// until the player leaves, in a window what came of `gpu` draws.
    fn play(
        (mut window, gpu): (AppWindow, Option<Bringing>),
        look: Look,
        binding: &app::Binding,
        field: RealmField,
        clips: &Clips<'_>,
    ) -> i32 {
        let params = field.params();
        let online = tairix_procinfo::online_cpus(&tairix_procinfo::IpcTransport);
        let pool = app::pool_across(APP_NAME, online, "refining the realm's land");
        let Ok(land) = RealmLand::new(field, &pool) else {
            return app::fail(
                APP_NAME,
                EXIT_NO_REALM,
                "the realm's land could not be refined",
            );
        };
        let backing = cache_backing_bytes();
        let mut ground = GroundCache::new(
            ("wintersun", params),
            backing,
            tairix_rt::pressure::gauge(),
            &Journal,
        );
        let mut zone = Zone::new(TickRate::default_rate());
        let (player, actor, landing) =
            match land_player((&land, &mut ground), clips, &mut zone, &pool) {
                Ok(landed) => landed,
                Err((code, reason)) => return app::fail(APP_NAME, code, reason),
            };
        let start = landing.at;

        // Built once: the roads are the realm's and never move.
        let Ok(roads) = RoadDecals::from_realm(land.field()) else {
            return app::fail(APP_NAME, EXIT_NO_REALM, "the realm's roads did not fit");
        };
        let Ok(decals) = roads.decals() else {
            return app::fail(APP_NAME, EXIT_NO_REALM, "the realm's roads did not fit");
        };
        let mut world = World::new(params);
        world.take(Made::Solved(landing.chunk));
        let quarry = Arc::new(Quarry::new(land, ground));
        let armed = start_quarry(&quarry, binding.set());

        let mut cast = Cast::new();
        if cast.join(player, actor, start).is_err() {
            return app::fail(
                APP_NAME,
                EXIT_NO_FIGURE,
                "the player's figure could not join the scene",
            );
        }

        let (choice, publisher) = bring_up_graphics(binding.set());
        let _publisher_guard = WorkerGuard::new(&publisher);

        // A declared presence belongs to the process, so it goes out before
        // the window: the slot carries its menu from the moment it appears.
        declare_app_bar(window.client(), binding.endpoint(), false);
        let (endpoint, set) = (binding.endpoint(), binding.set());
        let drawn = match open_drawn((&mut window, gpu), &look.desktop, (endpoint, set)) {
            Ok(drawn) => drawn,
            Err(code) => return code,
        };
        let Some(server) = window.client().session() else {
            return app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                "the desktop did not identify itself",
            );
        };

        let mut session = Session::new(
            Opened {
                window,
                drawn,
                look,
                endpoint,
                set,
            },
            (start, realm_bounds(params)),
            cast,
            choice,
            Some(&publisher),
            MaterialCache::new("wintersun", backing, tairix_rt::pressure::gauge(), &Journal),
        );

        let signals = Signals::default();
        let events = WindowEvents::new(Park {
            mailbox: EventMailbox::new(binding.endpoint(), server),
            set: binding.set(),
            quarry: Some(&quarry),
            publisher: Some(&publisher),
            scene: None,
            signals: &signals,
        });
        let _guard = QuarryGuard(Arc::clone(&quarry));
        let code = run_loop(
            &mut session,
            (&mut world, &decals),
            &mut zone,
            player,
            &quarry,
            armed,
            &pool,
            events,
            &signals,
        );
        see_out(&publisher, &mut session.choice);
        code
    }

    /// The player's stored graphics choice and the worker every later write
    /// of it goes through, its wake on `set`.
    ///
    /// Read here, before any window: nothing is on screen yet, so there is no
    /// frame to owe anyone.
    fn bring_up_graphics(set: u64) -> (Publication<Graphics>, Arc<Publisher>) {
        let (graphics, refusals) =
            tairix_appdata::loaded(&Settings::open_without_defaults(&mut RtHost));
        for refusal in refusals {
            app::report(APP_NAME, refusal);
        }
        let publisher = Arc::new(tairix_appdata::publish_worker(Opening::Bare));
        app::start_worker(APP_NAME, &publisher, set, PUBLISH_TOKEN, "graphics store");
        (Publication::new(graphics), publisher)
    }

    /// The player: its figure, built from the preset it walks as, and its
    /// body in `zone`, as wide as that figure, on the ground nearest the
    /// realm's centre that holds it.
    ///
    /// # Errors
    ///
    /// The exit code and reason for whatever could not be made or placed.
    fn land_player<'a>(
        (land, worn): (&RealmLand, &mut GroundCache),
        clips: &'a Clips<'a>,
        zone: &mut Zone,
        runner: &dyn JobRunner,
    ) -> Result<(EntityId, Actor<'a>, Landfall), (i32, &'static str)> {
        let identity = player_identity()
            .ok_or((EXIT_NO_FIGURE, "the player's figure could not be described"))?;
        let actor = Actor::new(&identity, clips, Facing(0))
            .map_err(|_| (EXIT_NO_FIGURE, "the player's figure could not be built"))?;
        let landing =
            landfall((land, worn), actor.footprint(), runner).map_err(|err| match err {
                ClientError::NoGround => (
                    EXIT_NO_REALM,
                    "the realm has no ground near its centre to stand on",
                ),
                _ => (
                    EXIT_NO_REALM,
                    "the realm's starting ground could not be solved",
                ),
            })?;
        let stats = Stats::new(40, 40, 40, 20, 20)
            .map_err(|_| (EXIT_NO_REALM, "the player's stats are out of range"))?;
        let spec = SpawnSpec::new(PLAYER_KIND, landing.at, stats, 0, actor.footprint())
            .map_err(|_| (EXIT_NO_REALM, "the player could not be described"))?;
        let window = [&landing.chunk];
        let ground = ChunkTerrain::new(&window)
            .map_err(|_| (EXIT_NO_REALM, "the starting ground could not be read"))?;
        let player = zone
            .spawn(spec, &ground)
            .map_err(|_| (EXIT_NO_REALM, "the player could not be spawned"))?;
        Ok((player, actor, landing))
    }

    /// The figure the player walks as: the default preset the bundle ships,
    /// or, where that cannot be read, the reference figure the art harness
    /// measures every other against.
    fn player_identity() -> Option<Identity> {
        let path = presets::installed(presets::DEFAULT);
        match read_preset(&path) {
            Ok(identity) => Some(identity),
            Err(reason) => {
                app::report(
                    APP_NAME,
                    format_args!("{reason}; walking as the reference figure"),
                );
                figures::identity(Species::Human).ok()
            }
        }
    }

    /// The preset record at `path`, refused unless the file is exactly one.
    fn read_preset(path: &str) -> Result<Identity, alloc::string::String> {
        let file = File::open(path.as_bytes(), OpenFlags::READ)
            .map_err(|ret| alloc::format!("cannot open {path}: {}", Errno::from_syscall(ret)))?;
        let bytes = tairix_rt::read_fd_to_end(file.fd(), RECORD_LEN)
            .map_err(|ret| alloc::format!("cannot read {path}: {}", Errno::from_syscall(ret)))?;
        Identity::decode(&bytes).map_err(|err| alloc::format!("{path} is refused: {err}"))
    }

    /// Stops the chunk worker on every way out, so it is not left mid-
    /// chunk for a window that has gone.
    ///
    /// The thread is detached rather than joined: a worker part-way
    /// through a chunk would otherwise hold the teardown for as long as
    /// that takes, and it leaves at its next turn round its loop anyway.
    struct QuarryGuard(Arc<Quarry>);

    impl Drop for QuarryGuard {
        fn drop(&mut self) {
            self.0.stop();
        }
    }

    /// Start the chunk worker, answering whether one is running.
    fn start_quarry(quarry: &Arc<Quarry>, set: u64) -> bool {
        if !quarry.wake.is_armed() {
            app::report(
                APP_NAME,
                "no chunk-worker wake pipe; ground is solved on the frame loop",
            );
            return false;
        }
        if let Err(err) = app::watch_wake(set, &quarry.wake, QUARRY_TOKEN) {
            app::report(
                APP_NAME,
                format_args!(
                    "chunk-worker wake refused ({err}); ground is solved on the frame loop"
                ),
            );
            return false;
        }
        let worker = Arc::clone(quarry);
        match tairix_rt::thread::Thread::spawn(move || worker.serve()) {
            Ok(_) => true,
            Err(err) => {
                app::report(
                    APP_NAME,
                    format_args!(
                        "no chunk-worker thread ({err:?}); ground is solved on the frame loop"
                    ),
                );
                false
            }
        }
    }

    /// Serve the window until the player leaves or the channel does.
    #[allow(
        clippy::too_many_arguments,
        reason = "the loop's state is deliberately owned by `main` rather than a struct \
                  that would exist only to shorten this signature"
    )]
    fn run_loop(
        session: &mut Session<'_>,
        (world, decals): (&mut World, &[Decal<'_>]),
        zone: &mut Zone,
        player: EntityId,
        quarry: &Arc<Quarry>,
        armed: bool,
        pool: &Pool,
        mut events: WindowEvents<Park<'_>>,
        signals: &Signals,
    ) -> i32 {
        let mut cadence = Cadence::new();
        loop {
            // Written before the park reads it: a running game owes the
            // frame its cadence has due, a paused one owes nothing and parks
            // without a timer at all.
            let now = tairix_rt::clock_get();
            let held = session
                .settings
                .as_mut()
                .and_then(|pane| pane.content.deadline_ns(now));
            let frame = session.standing.on_show().then(|| match &session.drawn {
                None => Some(cadence.due()),
                // The display paces a GPU's frames: an event says when the
                // next may be drawn.
                Some(drawn) => drawn.due(now),
            });
            signals
                .deadline_ns
                .set(frame.flatten().into_iter().chain(held).min());
            let waited = events.wait(session.window.client());
            if signals.pressure_moved.replace(false) {
                session.cache.enforce_pressure();
                quarry.give_back();
                world.holding.relieve();
            }
            adopt_desktop(session, &signals.desktop_moved);
            while let Some(answer) = quarry.collect() {
                world.take(answer);
            }
            if let Some(code) = drain(session, waited, &mut events) {
                return code;
            }
            if let Err(ended) = took_in(session, signals) {
                if let Err(code) = session.fall_back(&ended) {
                    return code;
                }
            }
            advance_settings(session);
            // After the drain, so a write the worker was woken for and one a
            // machine with no worker carried out inline are both adopted
            // before the frame they affect.
            collect_published(session);
            let now = tairix_rt::clock_get();
            if session.standing.on_show() {
                if session.pacer.paused() {
                    session.pacer.resume(now);
                }
                let ticks = session.pacer.advance(now);
                simulate(zone, player, world, session, ticks);
            } else if !session.pacer.paused() {
                session.pacer.pause();
            }

            let alpha = session.pacer.alpha();
            session.camera.look_at(session.follow.at(alpha));
            if let Some(mode) = session.mode() {
                let window = (mode.width_px, mode.height_px);
                let reach = reach(session.drawn.as_deref());
                if let Ok(view) = Viewport::reaching(window, RenderScale::ONE, reach) {
                    world.request_visible(&session.camera, &view, quarry, armed);
                }
            }

            // Only a due frame of a window on screen is drawn: a wake between
            // frames — input, a worker's answer, the settings window — leaves
            // the picture to the next, and a minimized window keeps the
            // region the session released.
            let due = match &session.drawn {
                Some(drawn) => drawn.due(now).is_some_and(|due| due <= now),
                None => cadence.is_due(now),
            };
            if session.standing.on_show() && due {
                cadence.begun(now, session.look.desktop.refresh());
                match draw(session, world, decals, player, pool, now) {
                    Ok(true) => governed(session, now),
                    Ok(false) => {}
                    Err(code) => return code,
                }
            }
            refresh_settings(session);
        }
    }

    /// Take in what a GPU's frames were given and what became of them, or why it
    /// draws the window no more.
    fn took_in(session: &mut Session<'_>, signals: &Signals) -> Result<(), Ended> {
        let made = signals.made.replace(false);
        let filled = signals.filled.replace(false);
        if let Some(drawn) = &mut session.drawn {
            if made {
                drawn.wake().drain();
            }
            if let Err(ended) = drawn.service(session.window.client(), filled) {
                session.ended.get_or_insert(ended);
            }
        }
        session.ended.take().map_or(Ok(()), Err)
    }

    /// On `auto`, hand the governor the frame just drawn, saying once when
    /// frames overrun at the least detail that keeps figures readable.
    fn governed(session: &mut Session<'_>, now: u64) {
        if *session.choice.live() != Graphics::Auto {
            return;
        }
        let Some(mode) = session.mode() else {
            return;
        };
        let floored = session.governor.floored();
        session
            .governor
            .observe(&session.times, (mode.width_px, mode.height_px), now);
        if session.governor.floored() && !floored {
            app::report(
                APP_NAME,
                "frames overrun at the least detail that keeps figures readable; \
                 the frame rate is giving way",
            );
        }
    }

    /// Serve the event `waited` read and every event already queued behind
    /// it, so a burst of input is applied before the frame drawn from what it
    /// leaves; answering the exit code where the session ended.
    fn drain(
        session: &mut Session<'_>,
        waited: Result<Option<WindowEvent>, EventError>,
        events: &mut WindowEvents<Park<'_>>,
    ) -> Option<i32> {
        if let Served::Stop(code) = serve(session, waited) {
            return Some(code);
        }
        loop {
            let read = events.try_wait(session.window.client());
            match serve(session, read) {
                Served::Stop(code) => return Some(code),
                Served::Empty => return None,
                Served::Applied => {}
            }
        }
    }

    /// What the reference scene's worker keeps between frames: the realm and
    /// the cast's motions, and the renderer, tiles and reduced target its
    /// frames are drawn through.
    struct Scenery {
        world: reference::World,
        motion: Set,
        renderer: Renderer,
        cache: MaterialCache,
        reduced: Reduced,
        pool: Pool,
    }

    /// The frame of a window `extent` big, or why the scene could not be
    /// drawn exactly; `None` for an ask that owed no frame.
    type Painted = Option<((u32, u32), Result<Surface, ClientError>)>;

    /// The worker the reference scene is drawn on, so a resize never holds
    /// the window's events while the realm's ground is made.
    type SceneWorker = Worker<Scenery, reference::SceneAsk, Painted>;

    /// Carry out `ask` over `scenery`.
    fn paint_scene(scenery: &mut Scenery, ask: &mut reference::SceneAsk) -> Painted {
        if ask.give_back {
            scenery.cache.enforce_pressure();
        }
        let (width, height) = ask.extent?;
        Some(((width, height), scenery.frame(width, height)))
    }

    impl Scenery {
        /// The scene as a window `width`×`height` shows it.
        fn frame(&mut self, width: u32, height: u32) -> Result<Surface, ClientError> {
            let clips = self.motion.clips().map_err(|_| ClientError::Figure)?;
            let mut window = Surface::new(width, height).ok_or(ClientError::OutOfMemory)?;
            self.world.draw_window(
                &clips,
                &mut window,
                &mut self.reduced,
                &mut self.renderer,
                &mut self.cache,
                &self.pool,
            )?;
            Ok(window)
        }
    }

    /// The reference scene's realm, generated across `pool`, and what its figures
    /// move through, or the exit code of the refusal, stated.
    pub(crate) fn reference_stage(pool: &Pool) -> Result<(reference::World, Set), i32> {
        let world = reference::World::generate(pool)
            .map_err(|_| (EXIT_NO_REALM, "the reference realm could not be generated"));
        let motion = Set::new().map_err(|_| (EXIT_NO_FIGURE, "the motion set could not be built"));
        let stage = world.and_then(|world| Ok((world, motion?)));
        let (world, motion) = stage.map_err(|(code, why)| app::fail(APP_NAME, code, why))?;
        if motion.clips().is_err() {
            let why = "the motion set's clips could not be built";
            return Err(app::fail(APP_NAME, EXIT_NO_FIGURE, why));
        }
        Ok((world, motion))
    }

    /// The reference scene in the game's window, held still until the player
    /// leaves.
    fn reference_scene(mut window: AppWindow, look: Look, endpoint: u64, set: u64) -> i32 {
        let gpu = Bringing::begin(set);
        let online = tairix_procinfo::online_cpus(&tairix_procinfo::IpcTransport);
        let pool = app::pool_across(APP_NAME, online, "generating the reference realm");
        let (world, motion) = match reference_stage(&pool) {
            Ok(stage) => stage,
            Err(code) => return code,
        };
        let opened = open_drawn((&mut window, gpu), &look.desktop, (endpoint, set));
        let drawn = match opened {
            Ok(drawn) => drawn,
            Err(code) => return code,
        };
        let Some(server) = window.client().session() else {
            return app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                "the desktop did not identify itself",
            );
        };
        let opened = Opened {
            window,
            drawn,
            look,
            endpoint,
            set,
        };
        if opened.drawn.is_some() {
            return drawn_scene(opened, (world, &motion), &Arc::new(pool), server);
        }
        let bounds = realm_bounds(world.params());
        let scene = Arc::new(SceneWorker::new(
            paint_scene,
            Scenery {
                world,
                motion,
                renderer: Renderer::new(),
                cache: reference::cache(tairix_rt::pressure::gauge()),
                reduced: Reduced::default(),
                pool,
            },
            tairix_rt::sync::WorkerWake::create(),
        ));
        app::start_worker(APP_NAME, &scene, set, SCENE_TOKEN, "scene");
        let _scene_guard = WorkerGuard::new(&scene);
        // The scene keeps no choice and declares no slot, so no settings
        // window is ever asked for; it draws nothing of its own either, its
        // worker drawing every frame.
        let mut session = still_session(opened, bounds);
        // Never armed: nothing in the scene moves, so no frame is ever owed.
        let signals = Signals::default();
        let events = WindowEvents::new(Park {
            mailbox: EventMailbox::new(endpoint, server),
            set,
            quarry: None,
            publisher: None,
            scene: Some(scene.wake()),
            signals: &signals,
        });
        reference_loop(&mut session, &scene, events, &signals)
    }

    /// The session a window holding the scene is served by: it keeps no choice and
    /// declares no slot, so no settings window is ever asked for, and has no tile of
    /// its own, the scene's being kept with it.
    fn still_session<'a>(opened: Opened, bounds: Bounds) -> Session<'a> {
        Session::new(
            opened,
            (WorldPoint { x: 0, y: 0 }, bounds),
            Cast::new(),
            Publication::new(Graphics::Ultra),
            None,
            MaterialCache::new(
                "wintersun-scene-window",
                0,
                tairix_rt::pressure::gauge(),
                &Journal,
            ),
        )
    }

    /// The scene's world, sent to have the ground a window of a size needs made,
    /// and back with what came of it.
    type Errand = (Box<reference::World>, (u32, u32));
    type Returned = (Errand, Result<(), ClientError>);

    /// The worker that ground is made on, so it holds up none of the window's
    /// events.
    type Groundwork = Worker<
        Arc<Pool>,
        Option<Errand>,
        Option<Returned>,
        JobQueue<Option<Errand>, Option<Returned>>,
    >;

    fn make_ground(pool: &mut Arc<Pool>, errand: &mut Option<Errand>) -> Option<Returned> {
        let (mut world, size) = errand.take()?;
        let made = Viewport::reaching(size, RenderScale::ONE, Reach::Whole)
            .and_then(|view| world.prepare(reference::Shot::window(&view), &**pool));
        Some(((world, size), made))
    }

    /// The scene drawn by a GPU: its frames are drawn as a game's are until
    /// nothing of one is yet to come, and again as the window's size changes or
    /// the session asks for its picture. A GPU lost ends the client: another
    /// picture in the scene's place would defeat the one thing this mode is for.
    fn drawn_scene(
        opened: Opened,
        (world, motion): (reference::World, &Set),
        pool: &Arc<Pool>,
        server: ProcId,
    ) -> i32 {
        let (endpoint, set) = (opened.endpoint, opened.set);
        let bounds = realm_bounds(world.params());
        let groundwork = Worker::queued(make_ground, Arc::clone(pool), WorkerWake::create(), 1);
        let Ok(groundwork) = groundwork.map(Arc::new) else {
            return app::fail(APP_NAME, EXIT_NO_SCENE, "no memory for the scene's worker");
        };
        app::start_worker(APP_NAME, &groundwork, set, SCENE_TOKEN, "scene");
        let _guard = WorkerGuard::new(&groundwork);
        let mut session = still_session(opened, bounds);
        let signals = Signals::default();
        let mut events = WindowEvents::new(Park {
            mailbox: EventMailbox::new(endpoint, server),
            set,
            quarry: None,
            publisher: None,
            scene: Some(groundwork.wake()),
            signals: &signals,
        });
        let mut still = Still {
            world: Some(Box::new(world)),
            ground: None,
            owed: true,
            recorded: None,
        };
        let undrawn = |reason: String| {
            record::not_drawn_by_a_gpu(&LogSink, &reason);
            app::fail(APP_NAME, EXIT_NO_SCENE, reason)
        };
        loop {
            match still.advance(&mut session, (&groundwork, motion, pool)) {
                Ok(again) => signals.deadline_ns.set(again.then(tairix_rt::clock_get)),
                Err(reason) => return undrawn(reason),
            }
            let waited = events.wait(session.window.client());
            adopt_desktop(&mut session, &signals.desktop_moved);
            if let Some(code) = drain(&mut session, waited, &mut events) {
                return code;
            }
            if let Err(ended) = took_in(&mut session, &signals) {
                return undrawn(alloc::format!("{ended}"));
            }
            still.owed |= core::mem::take(&mut session.redraw_asked);
        }
    }

    /// The scene a GPU draws, held still.
    struct Still {
        /// Its world, while no ground is being made for it.
        world: Option<Box<reference::World>>,
        /// The window whose ground is made.
        ground: Option<(u32, u32)>,
        /// Whether a frame is to be drawn whatever the last one showed: there is
        /// none of this size, or the session wants it again.
        owed: bool,
        /// The extent the scene was last recorded as on screen at.
        recorded: Option<(u32, u32)>,
    }

    impl Still {
        /// Ask for the ground the window's size needs, or draw a frame where one is
        /// owed and may be drawn: whether another may be drawn at once.
        fn advance(
            &mut self,
            session: &mut Session<'_>,
            (groundwork, motion, pool): (&Groundwork, &Set, &Pool),
        ) -> Result<bool, String> {
            let size = loop {
                while let Some(((world, size), made)) = groundwork.collect().flatten() {
                    made.map_err(|err| {
                        alloc::format!("the scene's ground could not be made: {err}")
                    })?;
                    self.world = Some(world);
                    self.ground = Some(size);
                }
                let Some(size) = window_extent(session) else {
                    return Ok(false);
                };
                if self.ground == Some(size) {
                    break size;
                }
                self.owed = true;
                // One world, so its one errand has the queue's room.
                let world = self.world.take();
                let asked = world.map(|world| groundwork.submit(Some((world, size))));
                // Carried out here for want of a worker, its answer is waiting.
                if !matches!(asked, Some(Ok(true))) {
                    return Ok(false);
                }
            };
            let (Some(world), Some(drawn)) = (&mut self.world, &mut session.drawn) else {
                return Ok(false);
            };
            if drawn.lacks_for_good() {
                let why = "the reference scene could not be drawn: a ground's tile was refused";
                return Err(String::from(why));
            }
            if !self.owed && !drawn.fuller() {
                if drawn.settled() && self.recorded != Some(size) && drawn.idle() {
                    record::reference_shown(&LogSink, size);
                    self.recorded = Some(size);
                }
                return Ok(false);
            }
            let clips = motion.clips().map_err(|_| ClientError::Figure);
            let view = Viewport::reaching(size, RenderScale::ONE, Reach::Whole);
            let client = session.window.client();
            let drew = clips
                .and_then(|clips| {
                    let view = view?;
                    world.scene(&clips, reference::Shot::window(&view), pool, |scene| {
                        Ok(drawn.draw(client, scene, (pool, &ClockDelay)))
                    })
                })
                .map_err(|err| alloc::format!("the reference scene could not be drawn: {err}"))?
                .map_err(|ended| alloc::format!("{ended}"))?;
            self.owed &= drew.is_none();
            Ok((self.owed || drawn.fuller()) && drawn.supplied())
        }
    }

    /// Serve the reference scene's window: a frame is asked of the scene's
    /// worker whenever the window's extent is one no frame was drawn for, and
    /// presented when it lands; the last one is presented again when the
    /// session asks for the window's picture. The loop parks until an
    /// event or the worker changes that, never drawing for input that moves
    /// nothing.
    ///
    /// Asked before the first park, because the session shows a window only
    /// on its first present: parked first with nothing asked, the client
    /// would wait for an event the session sends only to a window it has
    /// shown.
    fn reference_loop(
        session: &mut Session<'_>,
        scene: &SceneWorker,
        mut events: WindowEvents<Park<'_>>,
        signals: &Signals,
    ) -> i32 {
        let mut owed = reference::Owed::new();
        let mut shown: Option<Surface> = None;
        loop {
            loop {
                while let Some(painted) = scene.collect() {
                    let Some((at, frame)) = painted else {
                        continue;
                    };
                    // Holding a picture that is not the scene would defeat the
                    // one thing this mode is for.
                    let frame = match frame {
                        Ok(frame) => frame,
                        Err(err) => {
                            return app::fail(
                                APP_NAME,
                                EXIT_NO_SCENE,
                                format_args!("the reference scene could not be drawn: {err}"),
                            )
                        }
                    };
                    if owed.landed(at, window_extent(session)) {
                        shown = Some(frame);
                        if let Err(code) = present_scene(session, shown.as_ref()) {
                            return code;
                        }
                    }
                }
                let on_screen = shown.as_ref().map(|frame| (frame.width(), frame.height()));
                let Some(ask) = owed.ask(window_extent(session), on_screen) else {
                    break;
                };
                // Carried out here for want of a worker: its answer is waiting.
                if !scene.submit(ask) {
                    break;
                }
            }
            // Only when asked: a region released under pressure stays given
            // back until the session wants the window's pixels again.
            if core::mem::take(&mut session.redraw_asked) {
                if let Err(code) = present_scene(session, shown.as_ref()) {
                    return code;
                }
            }
            let waited = events.wait(session.window.client());
            if signals.pressure_moved.replace(false) {
                owed.pressure_moved();
            }
            adopt_desktop(session, &signals.desktop_moved);
            if let Some(code) = drain(session, waited, &mut events) {
                return code;
            }
        }
    }

    /// The extent the window's mode reports, where it has one.
    fn window_extent(session: &Session<'_>) -> Option<(u32, u32)> {
        session.mode().map(|mode| (mode.width_px, mode.height_px))
    }

    /// Present `shown`, the scene's last frame, where the window is the extent
    /// it was drawn for; a frame for an extent the window has left is kept for
    /// none and the next frame asked for replaces it. Answers the exit code
    /// where the session would not take it.
    fn present_scene(session: &mut Session<'_>, shown: Option<&Surface>) -> Result<(), i32> {
        let (Some(mode), Some(frame)) = (session.window.mode().copied(), shown) else {
            return Ok(());
        };
        if (mode.width_px, mode.height_px) != (frame.width(), frame.height()) {
            return Ok(());
        }
        let Some(whole) = DamageList::whole(&mode) else {
            return Ok(());
        };
        let presented = session.window.try_present(&whole, |surface| {
            if (surface.width(), surface.height()) != (frame.width(), frame.height()) {
                return Err(ClientError::Viewport);
            }
            for (to, from) in surface.pixels_mut().iter_mut().zip(frame.pixels()) {
                *to = *from;
            }
            Ok(())
        });
        // A window whose surface is not the extent its mode reports keeps its
        // last frame, and the next resize asks for another.
        match presented {
            Ok(_) => Ok(()),
            Err(_) => Err(app::fail(APP_NAME, EXIT_CHANNEL_LOST, "present refused")),
        }
    }

    tairix_rt::entry!(main);
}

// Host stub. The binary is only meaningful on the bare-metal target; on
// the host an empty `main` keeps `cargo build` and `cargo test` green.
#[cfg(not(all(freestanding, feature = "run")))]
fn main() {}
