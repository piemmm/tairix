//! One session in the front end: its worker driven through the session's
//! host, its window — the Task Manager's view of it — each context's screen
//! window, and the launches waiting for its boot to end.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::MAX_DAMAGE_RECTS;
use tairix_abi::window_ipc::{CursorShape, WindowEvent, WindowSizing};
use tairix_abi::Errno;
use tairix_collections::OrderedMap;
use tairix_crt::screen::Scaling;
use tairix_display::fitted_damage;
use tairix_geometry::{Rect, Region, Scale};
use tairix_machines::window::Refusal;
use tairix_raster::Surface;
use tairix_reclaim::PressureBand;
use tairix_riscos_app::bar::Command as ScreenCommand;
use tairix_riscos_app::input::ButtonOrder;
use tairix_riscos_app::kept::SessionId;
use tairix_riscos_app::memory::Plan;
use tairix_riscos_app::screen::{admits, footprint};
use tairix_riscos_app::tasks::{shown, Command, Kind, Task, Tasks};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_kernel::desktop::DesktopFont;
use tairix_riscos_kernel::memory::Shared;
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_machine::boundary::Why as Boundary;
use tairix_riscos_session::front::Why;
use tairix_riscos_session::host::Host;
use tairix_riscos_session::protocol::{Context, Cursor, Ending, Event, Screen};
use tairix_rt::LogSink;
use tairix_sandbox::rt::{RtSessionChannel, SessionMembers};
use tairix_theme::Theme;
use tairix_window::app::{self, Fitted, WindowPane};
use tairix_window::{pointer_input_events, pointer_point, Desktop, Refused};

use crate::debugging::{self, DebugWindow};
use crate::files::{Delivered, Running};
use crate::front::{Client, APP_NAME};
use crate::screen::{Asked, ScreenWindow};
use crate::speaker;
use tairix_audio::live::{Closings, Playback, Unheard};
use tairix_riscos_app::launch::Line;
use tairix_riscos_app::pacing::Pacing;

/// A session's host.
pub type SessionHost = Host<RtSessionChannel, LogSink>;

/// What the boot's task is called in the session's window.
const BOOT_LINE: &str = "Boot sequence";

/// Where a session's worker stands.
enum Stage {
    /// Its worker is being started.
    Starting,
    /// It runs.
    Running(Box<SessionHost>),
    /// It ended: why, where it did not end of itself.
    Ended(Option<String>),
}

/// A launch asked and not yet answered: its line.
struct Asking {
    line: Line,
}

/// What a session needs of the front end as it is driven.
pub struct Around<'a> {
    /// The window client.
    pub client: &'a mut Client,
    /// The windows' event endpoint.
    pub endpoint: u64,
    /// The desktop.
    pub desktop: &'a Desktop,
    /// The theme windows are drawn in.
    pub theme: &'a Theme,
    /// The clock.
    pub now: u64,
    /// How new screens are scaled.
    pub scaling: Scaling,
    /// Which button is which.
    pub order: ButtonOrder,
}

impl<'a> Around<'a> {
    fn looks(&self) -> (Scale, &'a Theme) {
        (self.desktop.scale(), self.theme)
    }
}

/// What a session asks of the front end.
pub enum Need {
    /// A relay carried, its reply to come back.
    Relay {
        /// To whom.
        side: Side,
        /// Its serial.
        serial: u32,
        /// The request.
        request: Vec<u8>,
    },
    /// A command from its window.
    Command(Command),
    /// A program handed over, which stopped reaching for chips only machine
    /// mode models, offered to be run again there: what it runs, and what it
    /// is called.
    MachineMode {
        /// What it runs, kept.
        kept: Running,
        /// Its task's name.
        task: String,
    },
}

/// What an event the worker sent says, held past the host's lending of it.
enum Telling {
    Launched {
        serial: u32,
        context: Context,
    },
    Refused {
        serial: u32,
        error: Option<String>,
    },
    Screen {
        context: Context,
        screen: Screen,
    },
    Cursor {
        context: Context,
        cursor: Option<Cursor>,
    },
    PointerAt {
        context: Context,
        at: (i32, i32),
    },
    PointerSet {
        context: Context,
    },
    Hourglass {
        context: Context,
        shown: bool,
    },
    Own {
        context: Context,
        slot: u32,
        screen: u32,
    },
    Shared(Shared),
    Relay {
        side: Side,
        serial: u32,
        request: Vec<u8>,
    },
    BootFailed {
        line: String,
        error: String,
    },
    BootOmitted {
        count: u32,
    },
    Ended {
        context: Context,
        ending: Option<String>,
        /// It stopped reaching for chips only machine mode models, and could
        /// run there.
        offer: bool,
    },
    Nothing,
}

/// What an ending says, where it is worth saying: none for a program that
/// exited cleanly or was quit.
fn ending_said(ending: &Ending<'_>) -> Option<String> {
    match ending {
        Ending::Exit { code: 0 } | Ending::Quit => None,
        Ending::Exit { code } => Some(format!("it exited with {code}")),
        Ending::Error(error) => Some(format!("{} (&{:X})", shown(error.text), error.number)),
        Ending::Fault => Some(String::from("it faulted")),
        Ending::Reset { .. } => Some(String::from("it reset the machine")),
        Ending::Unmodelled(Unmodelled::System { .. }) => Some(String::from(
            "it drove hardware TAIRiX Bridge does not model",
        )),
        Ending::Unmodelled(Unmodelled::Access { address, write }) => Some(format!(
            "it {} &{address:X}, which TAIRiX Bridge does not model",
            if *write { "wrote" } else { "read" }
        )),
        Ending::Boundary { refusal, .. } => Some(format!("{refusal}")),
    }
}

/// Whether `ending` is a 26-bit program's stop reaching for the chips
/// outside machine mode, which machine mode could run.
fn offers_machine_mode(ending: &Ending<'_>) -> bool {
    matches!(ending, Ending::Boundary { refusal, bits26: true } if refusal.why == Boundary::NotMachineMode)
}

impl Telling {
    /// What `event` says; none where there was no memory to keep it.
    fn of(event: &Event<'_>) -> Option<Self> {
        Some(match *event {
            Event::Launched { serial, context } => Self::Launched { serial, context },
            Event::Refused { serial, error } => Self::Refused {
                serial,
                error: error.map(|error| shown(error.text)),
            },
            Event::Screen { context, screen } => Self::Screen { context, screen },
            Event::Cursor { context, cursor } => Self::Cursor { context, cursor },
            Event::PointerAt { context, x, y } => Self::PointerAt {
                context,
                at: (x, y),
            },
            Event::PointerSet { context } => Self::PointerSet { context },
            Event::Hourglass { context, shown } => Self::Hourglass { context, shown },
            Event::Own {
                context,
                slot,
                screen,
            } => Self::Own {
                context,
                slot,
                screen,
            },
            Event::Shared(shared) => Self::Shared(shared),
            Event::Relay {
                serial,
                side,
                request,
                ..
            } => Self::Relay {
                side,
                serial,
                request: tairix_util::fallible::copied(request)?,
            },
            Event::BootFailed { line, error, .. } => Self::BootFailed {
                line: shown(line),
                error: shown(error.text),
            },
            Event::BootOmitted { count, .. } => Self::BootOmitted { count },
            Event::Ended { context, ending } => {
                if let Ending::Boundary { refusal, .. } = ending {
                    tairix_log::info(
                        &LogSink,
                        tairix_riscos_app::events::MACHINE_BOUNDARY,
                        &format!("TAIRiX Bridge: a program stopped: {refusal}"),
                    );
                }
                Self::Ended {
                    context,
                    ending: ending_said(&ending),
                    offer: offers_machine_mode(&ending),
                }
            }
            Event::Credit { .. }
            | Event::Damage { .. }
            | Event::Pointer { .. }
            | Event::Sound { .. }
            | Event::Silent
            | Event::Debug(_) => Self::Nothing,
        })
    }
}

/// One session.
pub struct Session {
    id: SessionId,
    kind: Kind,
    pane: WindowPane,
    surface: Surface,
    tasks: Tasks,
    /// The window is to be painted whole.
    owed: bool,
    /// What else of the window is to be painted again.
    damage: Region,
    stage: Stage,
    members: SessionMembers,
    screens: OrderedMap<Context, ScreenWindow>,
    /// Launches made before the boot, or a `!Boot` before them, ended, in
    /// order.
    waiting: VecDeque<Line>,
    /// The boot's serial, then its context, until it ends.
    boot: Option<(u32, Option<Context>)>,
    /// The launch of a `!Boot` the waiting lines wait for: its serial, then
    /// its context, until it ends.
    gate: Option<(u32, Option<Context>)>,
    asking: OrderedMap<u32, Asking>,
    /// The screen windows of contexts reset, by the serial of the launch
    /// whose context takes each over.
    parked: OrderedMap<u32, ScreenWindow>,
    /// Each running context's line.
    lines: OrderedMap<Context, Line>,
    /// What was handed over to run, kept again by the line that runs each
    /// until its task ends, so one that reached for the chips can be run
    /// again in machine mode.
    kept: Vec<(Vec<u8>, Running)>,
    /// Contexts quit to be launched again in their windows.
    resetting: OrderedMap<Context, ()>,
    /// It ended since the front end last asked.
    just_ended: bool,
    /// Its window's pointer is the desktop's busy one.
    busy: bool,
    /// The most its screens may hold of the front end, from its plan.
    screens_most: u64,
    /// The contexts whose screens were too large to show, said once each.
    unshown: Vec<Context>,
    /// Its speaker's stream, once it is had.
    speaker: Option<Playback>,
    /// How its run's sound is paced.
    pacing: Pacing,
    /// The streams let go, for the audio worker to close off the window loop.
    closing: Closings,
    /// Its debugger's window, while open.
    debugging: Option<DebugWindow>,
}

impl Session {
    /// The window of session `id` of `kind`, its worker yet to start,
    /// offering a run in the shared session where `offers_shared`.
    ///
    /// # Errors
    ///
    /// Why its window could not be opened.
    pub fn open(
        around: &mut Around<'_>,
        (id, kind): (SessionId, Kind),
        offers_shared: bool,
        members: SessionMembers,
    ) -> Result<Self, String> {
        let tasks = Tasks::new(kind, 0, offers_shared);
        let (width, height) = tasks.extent(around.desktop.scale(), around.theme);
        let surface = Surface::new(width, height).ok_or("no memory for its window")?;
        let pane = WindowPane::open(
            around.client,
            around.endpoint,
            &app::mode_for(width, height),
            &tasks.title(),
            WindowSizing::Fixed,
        )
        .map_err(|err| format!("its window could not be opened ({err})"))?;
        Ok(Self {
            id,
            kind,
            pane,
            surface,
            tasks,
            owed: true,
            damage: Region::with_budget(MAX_DAMAGE_RECTS),
            stage: Stage::Starting,
            members,
            screens: OrderedMap::new(),
            waiting: VecDeque::new(),
            boot: None,
            gate: None,
            asking: OrderedMap::new(),
            parked: OrderedMap::new(),
            lines: OrderedMap::new(),
            kept: Vec::new(),
            resetting: OrderedMap::new(),
            just_ended: false,
            busy: false,
            screens_most: 0,
            unshown: Vec::new(),
            speaker: None,
            pacing: Pacing::new(),
            closing: Closings::default(),
            debugging: None,
        })
    }

    /// Its speaker's stream adopted, any it had let go, and the worker told;
    /// one for a session no longer running is let go.
    pub fn sounding(&mut self, playback: Playback) {
        if !self.running() {
            self.close_later(playback);
            return;
        }
        self.let_speaker_go();
        self.speaker = Some(playback);
        self.tell_speaker();
    }

    /// The streams it let go, for the audio worker to close.
    pub const fn closings(&mut self) -> &mut Closings {
        &mut self.closing
    }

    /// `playback` let go, held for the audio worker to close.
    fn close_later(&mut self, playback: Playback) {
        self.closing
            .let_go(playback, |why| app::report(APP_NAME, why));
    }

    /// Its speaker's notices came: what waits played, and the worker told how
    /// it stands.
    pub fn speaker_woke(&mut self) {
        let woke = self.speaker.as_mut().map(Playback::woke);
        if let Some(Err(why)) = woke {
            self.speaker_failed(why);
        } else {
            self.tell_speaker();
        }
    }

    /// The worker told how the speaker stands, where that is news.
    fn tell_speaker(&mut self) {
        if let (Stage::Running(host), Some(playback)) = (&mut self.stage, &mut self.speaker) {
            if let Some(standing) = self.pacing.news(speaker::standing(playback)) {
                host.speaker(Some(standing));
            }
        }
    }

    /// Its speaker's notices watched while they may be news to the worker:
    /// the session running and not stopped in its debugger, and its pacing
    /// not resting them.
    pub fn follow_speaker(&mut self) {
        let stopped = matches!(&self.stage, Stage::Running(host) if host.debug_stopped());
        let listening = self.running() && !stopped && !self.pacing.rests();
        let Some(playback) = self.speaker.as_mut() else {
            return;
        };
        if let Err(why) = playback.set_listening(listening, |why| app::report(APP_NAME, why)) {
            self.speaker_failed(why);
        }
    }

    /// The speaker's stream to be let go, `why`: closed, the worker told there
    /// is none, and said.
    fn speaker_failed(&mut self, why: Unheard) {
        self.let_speaker_go();
        if let Stage::Running(host) = &mut self.stage {
            host.speaker(None);
        }
        self.note(format!("The session went silent: {why}."));
    }

    fn let_speaker_go(&mut self) {
        self.pacing.let_go();
        if let Some(playback) = self.speaker.take() {
            self.close_later(playback);
        }
    }

    /// Whether it ended since last asked: once, as its worker was let go.
    pub const fn take_ended(&mut self) -> bool {
        core::mem::replace(&mut self.just_ended, false)
    }

    /// Which session it is.
    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Its kind.
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Its window's id.
    pub const fn window_id(&self) -> u64 {
        self.pane.id()
    }

    /// Whether `window` is one of its windows.
    pub fn owns(&self, window: u64) -> bool {
        self.pane.id() == window || self.screen_of(window).is_some()
    }

    /// The context whose screen `window` is.
    fn screen_of(&self, window: u64) -> Option<Context> {
        self.screens
            .iter()
            .find(|(_, screen)| screen.id() == window)
            .map(|(&context, _)| context)
    }

    /// Whether it ended of itself, nothing left to say in its window.
    pub const fn finished(&self) -> bool {
        matches!(self.stage, Stage::Ended(None))
    }

    /// Whether its worker runs.
    pub const fn running(&self) -> bool {
        matches!(self.stage, Stage::Running(_))
    }

    /// `note` said in its window.
    pub fn note(&mut self, note: String) {
        self.tasks.note(note);
        self.owed = true;
    }

    /// Whether a file may be run in the shared session from its window.
    pub fn offer_shared(&mut self, offers: bool) {
        self.tasks.offer_shared(offers);
        self.owed = true;
    }

    /// Its worker started as `host` with `plan`'s memory; `delivered`
    /// launched once its boot has ended, at once in machine mode, which
    /// boots nothing.
    pub fn started(
        &mut self,
        mut host: Box<SessionHost>,
        plan: &Plan,
        delivered: Option<Delivered>,
    ) {
        self.tasks.ram(plan.guest.bytes());
        self.screens_most = plan.screens_bytes;
        host.run(true);
        self.pacing = Pacing::new();
        self.owed = true;
        if self.kind.machine().is_none() {
            let Some(serial) = host.boot() else {
                self.stage = Stage::Running(host);
                self.end(Some(String::from("its boot could not be asked for")));
                return;
            };
            self.boot = Some((serial, None));
        }
        self.stage = Stage::Running(host);
        if let Some(delivered) = delivered {
            self.launch_delivered(delivered);
        }
    }

    /// `delivered`'s lines launched in order, each after the boot and every
    /// `!Boot` before it has ended, what it runs kept until its task ends;
    /// refused, and said, once the session has ended.
    pub fn launch_delivered(&mut self, mut delivered: Delivered) {
        if matches!(self.stage, Stage::Ended(_)) {
            if let Some(last) = delivered.lines.last() {
                self.note(format!(
                    "{} could not run: its session has ended.",
                    task_line(&last.text)
                ));
            }
            return;
        }
        self.keep(&mut delivered);
        if self.waiting.try_reserve(delivered.lines.len()).is_err() {
            self.note(String::from(
                "A program could not be launched: there was no memory to queue it.",
            ));
            return;
        }
        self.waiting.extend(delivered.lines);
        self.launch_waiting();
    }

    /// The copy `delivered` holds of what it runs kept by the line that runs
    /// it, where there is room to.
    fn keep(&mut self, delivered: &mut Delivered) {
        let (Some(kept), Some(last)) = (delivered.kept.take(), delivered.lines.last()) else {
            return;
        };
        if self.kept.try_reserve(1).is_err() {
            return;
        }
        if let Some(line) = tairix_util::fallible::copied(&last.text) {
            self.kept.push((line, kept));
        }
    }

    /// What was kept for `line`, taken.
    fn take_kept(&mut self, line: &[u8]) -> Option<Running> {
        let at = self.kept.iter().position(|(kept, _)| kept == line)?;
        Some(self.kept.swap_remove(at).1)
    }

    /// Its worker could not be started, for `why`.
    pub fn refused(&mut self, why: &str) {
        self.note(format!("The session could not start: {why}."));
        self.stage = Stage::Ended(Some(String::from(why)));
    }

    /// The waiting lines launched in order while the session runs and
    /// neither its boot nor a `!Boot` holds them, stopping after one that
    /// is a `!Boot`, until its task ends.
    fn launch_waiting(&mut self) {
        while self.running() && self.boot.is_none() && self.gate.is_none() {
            let Some(line) = self.waiting.pop_front() else {
                return;
            };
            let waits = line.waits;
            let serial = self.ask_launch(line);
            if waits {
                self.gate = serial.map(|serial| (serial, None));
            }
        }
    }

    /// `line` launched now: the serial its answer names.
    fn ask_launch(&mut self, line: Line) -> Option<u32> {
        let Stage::Running(host) = &mut self.stage else {
            return None;
        };
        // Room to follow the launch is held first: once asked, it runs.
        if self.asking.try_reserve(1).is_err() {
            self.note(format!(
                "{} could not be launched: there was no memory to follow it.",
                shown(&line.text)
            ));
            return None;
        }
        let Some(serial) = host.launch(&line.text, line.profile) else {
            self.note(format!("{} could not be launched now.", shown(&line.text)));
            return None;
        };
        if self.asking.try_insert(serial, Asking { line }).is_err() {
            self.note(String::from("A launch's command line was lost."));
        }
        Some(serial)
    }

    /// The machine's memory pressure is now `band`.
    pub fn pressure(&mut self, band: PressureBand) {
        if let Stage::Running(host) = &mut self.stage {
            host.pressure(band);
        }
    }

    /// The desktop's text is now `font`.
    pub fn font(&mut self, font: DesktopFont) {
        if let Stage::Running(host) = &mut self.stage {
            host.font(font);
        }
    }

    /// Relay `serial`'s reply, or none where it could not be carried.
    pub fn answer(&mut self, serial: u32, reply: Option<&[u8]>) {
        if let Stage::Running(host) = &mut self.stage {
            match reply {
                Some(reply) => host.answer(serial, reply),
                None => host.unanswered(serial),
            };
        }
    }

    /// Every screen scaled `scaling`.
    pub fn scale(&mut self, scaling: Scaling) {
        for screen in self.screens.values_mut() {
            screen.scale(scaling);
        }
    }

    /// The wait-set kept in step with what the session wants.
    pub fn sync(&mut self) {
        let (descriptors, read, write) = match &self.stage {
            Stage::Running(host) => (host.descriptors(), host.wants_read(), host.wants_write()),
            Stage::Starting | Stage::Ended(_) => (None, false, false),
        };
        if self.members.sync(descriptors, read, write).is_err() {
            app::report(APP_NAME, "a session's pipes could not be watched");
        }
    }

    /// The session's pipes fired: `read` and `write` readiness.
    pub fn fired(&mut self, read: bool, write: bool) {
        if let Stage::Running(host) = &mut self.stage {
            if read {
                host.on_readable();
            }
            if write {
                host.on_writable();
            }
        }
    }

    /// Everything the worker sent taken; what the front end must do for it
    /// pushed onto `needs`.
    pub fn pump(&mut self, around: &mut Around<'_>, needs: &mut Vec<Need>) {
        let mut relaying = None;
        loop {
            let Stage::Running(host) = &mut self.stage else {
                return;
            };
            if let (Some(ask), Some(win)) = (relaying.take(), self.debugging.as_mut()) {
                debugging::relay(win, ask, Some(&mut **host));
            }
            let shown = host.debugging();
            let telling = match host.told() {
                Ok(None) => return,
                Ok(Some(told)) => match told.event {
                    Event::Damage { context, first, .. } => {
                        if let Some(screen) = self.screens.get_mut(&context) {
                            screen.damage(first, told.pixels);
                        }
                        continue;
                    }
                    Event::Pointer { context, shape } => {
                        if let Some(screen) = self.screens.get_mut(&context) {
                            screen.pointer(around.client, shape.as_ref());
                        }
                        continue;
                    }
                    Event::Sound { frames } => {
                        self.pacing.taken(frames.len());
                        let played = self.speaker.as_mut().map(|playback| playback.play(frames));
                        if let Some(Err(why)) = played {
                            self.speaker_failed(why);
                        }
                        continue;
                    }
                    Event::Silent => {
                        self.pacing.fell_silent();
                        self.tell_speaker();
                        continue;
                    }
                    Event::Debug(ref said) => {
                        relaying = self
                            .debugging
                            .as_mut()
                            .filter(|_| shown)
                            .and_then(|win| debugging::heard(win, said));
                        continue;
                    }
                    ref event => Telling::of(event),
                },
                Err(why) => {
                    let running: Vec<String> =
                        host.running().map(|(_, line)| task_line(line)).collect();
                    self.ended_for(why, &running);
                    return;
                }
            };
            match telling {
                Some(telling) => self.tell(telling, around, needs),
                None => self.note(String::from(
                    "An event was lost: there was no memory to keep it.",
                )),
            }
        }
    }

    fn tell(&mut self, telling: Telling, around: &mut Around<'_>, needs: &mut Vec<Need>) {
        match telling {
            Telling::Launched { serial, context } => self.launched(around.client, serial, context),
            Telling::Refused { serial, error } => self.refused_launch(around, serial, error),
            Telling::Screen { context, screen } => self.shown(around, context, screen),
            Telling::Cursor { context, cursor } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.cursor(cursor, around.now);
                }
            }
            Telling::PointerAt { context, at } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.pointer_at(at.0, at.1);
                }
            }
            Telling::PointerSet { context } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.pointer_set();
                }
            }
            Telling::Hourglass { context, shown } => self.tasks.busy(context, shown),
            Telling::Own {
                context,
                slot,
                screen,
            } => self.tasks.own(context, slot, screen),
            Telling::Shared(shared) => self.tasks.shared(shared),
            Telling::Relay {
                side,
                serial,
                request,
            } => needs.push(Need::Relay {
                side,
                serial,
                request,
            }),
            Telling::BootFailed { line, error } => {
                self.tasks.boot_failed(&line, &error);
                self.owed = true;
            }
            Telling::BootOmitted { count } => self.tasks.boot_omitted(count),
            Telling::Ended {
                context,
                ending,
                offer,
            } => self.context_ended(around, context, ending, offer.then_some(needs)),
            Telling::Nothing => {}
        }
    }

    /// Launch `serial` was refused with `error`, none where the session had
    /// no room.
    fn refused_launch(&mut self, around: &mut Around<'_>, serial: u32, error: Option<String>) {
        if let Some(window) = self.parked.remove(&serial) {
            window.close(around.client);
        }
        let why = error.unwrap_or_else(|| String::from("the session had no room"));
        let line = if self.boot.is_some_and(|(boot, _)| boot == serial) {
            self.boot_ended();
            String::from(BOOT_LINE)
        } else {
            let line = self
                .asking
                .remove(&serial)
                .map_or_else(String::new, |asking| task_line(&asking.line.text));
            if self.gate.is_some_and(|(gate, _)| gate == serial) {
                self.gate = None;
                self.launch_waiting();
            }
            line
        };
        let said = format!("{line} could not run: {why}.");
        if self.kind.isolated() && self.idle() {
            self.end(Some(said));
        } else {
            self.note(said);
        }
    }

    /// The boot is over: the launches waiting for it made.
    fn boot_ended(&mut self) {
        self.boot = None;
        self.tasks.boot_ended();
        self.owed = true;
        self.launch_waiting();
    }

    /// Whether nothing runs, is asked or waits.
    fn idle(&self) -> bool {
        self.boot.is_none()
            && self.lines.is_empty()
            && self.asking.is_empty()
            && self.waiting.is_empty()
    }

    fn launched(&mut self, client: &mut Client, serial: u32, context: Context) {
        if self.gate == Some((serial, None)) {
            self.gate = Some((serial, Some(context)));
        }
        let line = match self.boot {
            Some((boot, None)) if boot == serial => {
                self.boot = Some((boot, Some(context)));
                Line::default()
            }
            _ => {
                if let Some(mut window) = self.parked.remove(&serial) {
                    window.relaunched(client);
                    self.keep_screen(client, context, window);
                }
                self.asking
                    .remove(&serial)
                    .map(|asking| asking.line)
                    .unwrap_or_default()
            }
        };
        let task = Task {
            context,
            line: task_line(&line.text),
            slot: 0,
            screen: 0,
            paused: false,
            busy: false,
        };
        if self.lines.try_insert(context, line).is_err() {
            self.note(String::from(
                "A task's command line was lost: no memory to keep it.",
            ));
        }
        self.tasks.launched(task);
        self.owed = true;
    }

    fn shown(&mut self, around: &mut Around<'_>, context: Context, screen: Screen) {
        let title = self
            .lines
            .get(&context)
            .map_or_else(|| String::from(BOOT_LINE), |line| task_line(&line.text));
        let held = self
            .screens
            .iter()
            .filter(|&(&other, _)| other != context)
            .fold(0u64, |held, (_, window)| {
                held.saturating_add(footprint(&window.geometry()))
            });
        if !admits(self.screens_most, held, &screen) {
            if let Some(window) = self.screens.remove(&context) {
                window.close(around.client);
            }
            if !self.unshown.contains(&context) && self.unshown.try_reserve(1).is_ok() {
                self.unshown.push(context);
                self.note(format!(
                    "{title}'s screen is larger than its session may show."
                ));
            }
            return;
        }
        self.unshown.retain(|&other| other != context);
        if let Some(window) = self.screens.get_mut(&context) {
            window.screen(screen);
            return;
        }
        let looks = (around.endpoint, around.desktop, around.theme);
        match ScreenWindow::open(around.client, looks, screen, &title, around.scaling) {
            Ok(window) => self.keep_screen(around.client, context, window),
            Err(why) => self.note(format!("{title}'s screen could not be shown: {why}.")),
        }
    }

    /// `window` kept as `context`'s screen, or closed where there is no
    /// room to keep it.
    fn keep_screen(&mut self, client: &mut Client, context: Context, mut window: ScreenWindow) {
        window.debugging(self.debugging.is_some());
        if self.screens.try_reserve(1).is_err() {
            window.close(client);
            self.note(String::from(
                "A screen was closed: there was no memory to keep it.",
            ));
            return;
        }
        if let Ok(Some(old)) = self.screens.try_insert(context, window) {
            old.close(client);
        }
    }

    fn context_ended(
        &mut self,
        around: &mut Around<'_>,
        context: Context,
        ending: Option<String>,
        offer: Option<&mut Vec<Need>>,
    ) {
        let line = self.lines.remove(&context).unwrap_or_default();
        let kept = self.take_kept(&line.text);
        if let (Some(needs), Some(kept)) = (offer, kept) {
            if needs.try_reserve(1).is_ok() {
                needs.push(Need::MachineMode {
                    kept,
                    task: task_line(&line.text),
                });
            }
        }
        self.unshown.retain(|&other| other != context);
        self.tasks.ended(context);
        self.owed = true;
        let window = self.screens.remove(&context);
        let reset = self.resetting.remove(&context).is_some() && !line.text.is_empty();
        let relaunched = if reset {
            self.ask_launch(line.clone())
        } else {
            None
        };
        match (window, relaunched) {
            (Some(window), Some(serial)) => {
                if self.parked.try_reserve(1).is_ok() {
                    if let Ok(Some(old)) = self.parked.try_insert(serial, window) {
                        old.close(around.client);
                    }
                } else {
                    window.close(around.client);
                }
            }
            (Some(window), None) => window.close(around.client),
            (None, _) => {}
        }
        if let (Some(ending), false) = (ending, reset) {
            self.note(format!("{} ended: {ending}.", task_line(&line.text)));
        }
        if self.boot.is_some_and(|(_, booted)| booted == Some(context)) {
            self.boot_ended();
        }
        if self.gate.is_some_and(|(_, gated)| gated == Some(context)) {
            self.gate = None;
            self.launch_waiting();
        }
        if self.kind.isolated() && self.idle() {
            tairix_log::info(
                &LogSink,
                tairix_riscos_app::events::SESSION_ENDED,
                "TAIRiX Bridge: an isolated session ended with its last task",
            );
            self.end(None);
            self.close_screens(around.client);
        }
    }

    /// The session ended for `why` with `running` still running.
    fn ended_for(&mut self, why: Why, running: &[String]) {
        let mut said = format!("The session ended: {}.", why.reason());
        if !running.is_empty() {
            said.push_str(" It was running ");
            said.push_str(&running.join(", "));
            said.push('.');
        }
        app::report(APP_NAME, format_args!("{said}"));
        if matches!(why, Why::Unbelievable(_)) {
            tairix_log::info(&LogSink, tairix_riscos_app::events::WORKER_CONTAINED, &said);
        }
        tairix_log::info(&LogSink, tairix_riscos_app::events::SESSION_ENDED, &said);
        self.end(Some(said));
    }

    /// The session's worker let go, `why` said where it did not end of
    /// itself.
    fn end(&mut self, why: Option<String>) {
        // The wait-set keys its members by descriptor, so they go before the
        // host's pipes close.
        if self.members.sync(None, false, false).is_err() {
            app::report(APP_NAME, "a session's pipes could not be let go");
        }
        self.let_speaker_go();
        self.tasks.boot_ended();
        self.tasks.clear_busy();
        if let Some(why) = &why {
            self.tasks.note(why.clone());
        }
        let was_running = self.running();
        self.stage = Stage::Ended(why);
        self.boot = None;
        self.gate = None;
        self.lines.clear();
        self.asking.clear();
        self.waiting.clear();
        self.owed = true;
        self.just_ended |= was_running;
    }

    /// The desktop refused to make `window`: where it was one of its screens',
    /// that screen let go, and said.
    pub fn screen_refused(&mut self, window: u64) {
        let refused = self
            .screens
            .iter()
            .find(|(_, screen)| screen.id() == window)
            .map(|(&context, _)| context);
        if let Some(context) = refused {
            self.screens.remove(&context);
            self.note(String::from(
                "A screen's window could not be opened: the desktop refused it.",
            ));
        }
    }

    /// Every screen window closed, those waiting for a reset's launch too.
    pub fn close_screens(&mut self, client: &mut Client) {
        if let Some(win) = self.debugging.take() {
            win.close(client);
        }
        while let Some((_, window)) = self.screens.pop_first() {
            window.close(client);
        }
        while let Some((_, window)) = self.parked.pop_first() {
            window.close(client);
        }
    }

    /// The session ended by the user: its worker let go, its windows closed;
    /// the streams it let go, for the audio worker to close.
    #[must_use]
    pub fn close(mut self, client: &mut Client) -> Closings {
        self.end(None);
        self.close_screens(client);
        let _ = self.pane.close(client);
        self.closing
    }

    /// When a screen next has timed work.
    pub fn due(&self) -> Option<u64> {
        self.screens.values().filter_map(ScreenWindow::due).min()
    }

    /// Timed work done at `now`.
    pub fn tick(&mut self, now: u64) {
        for window in self.screens.values_mut() {
            window.tick(now);
        }
    }

    /// One event for one of its windows: whether it was one of its.
    pub fn event(
        &mut self,
        around: &mut Around<'_>,
        event: &WindowEvent,
        needs: &mut Vec<Need>,
    ) -> bool {
        let Some(window_id) = event.window_id() else {
            return false;
        };
        if window_id == self.pane.id() {
            self.own_event(around, event, needs);
            return true;
        }
        if let Some(win) = self.debugging.as_mut().filter(|win| win.owns(window_id)) {
            let looks = around.looks();
            let host = match &mut self.stage {
                Stage::Running(host) => Some(&mut **host),
                Stage::Starting | Stage::Ended(_) => None,
            };
            if debugging::event(win, around.client, event, looks, host) {
                self.close_debugger(around.client);
            }
            return true;
        }
        let Some(context) = self.screen_of(window_id) else {
            return false;
        };
        let Self { screens, stage, .. } = self;
        let mut host = match stage {
            Stage::Running(host) => Some(host),
            Stage::Starting | Stage::Ended(_) => None,
        };
        let asked = screens.get_mut(&context).and_then(|window| {
            window.event(
                around.client,
                event,
                (around.looks(), around.order),
                &mut |input| {
                    if let Some(host) = host.as_mut() {
                        host.input(context, input);
                    }
                },
            )
        });
        match asked {
            Some(Asked::Close) => self.quit(context),
            Some(Asked::Command(command)) => self.screen_command(around, context, command),
            None => {}
        }
        true
    }

    fn screen_command(
        &mut self,
        around: &mut Around<'_>,
        context: Context,
        command: ScreenCommand,
    ) {
        match command {
            ScreenCommand::FullScreen => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.toggle_fullscreen(around.client);
                }
            }
            ScreenCommand::Scaling(scaling) => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.scale(scaling);
                }
            }
            ScreenCommand::Pause => {
                let paused = !self.tasks.is_paused(context);
                self.pause(context, paused);
            }
            ScreenCommand::Debugger => self.open_debugger(around),
            ScreenCommand::Reset => {
                if self.resetting.try_insert(context, ()).is_ok() {
                    self.quit(context);
                } else {
                    self.note(String::from(
                        "A program could not be reset: there was no memory to follow it.",
                    ));
                }
            }
        }
    }

    /// Its debugger opened, its probe put on the session; brought forward
    /// where it is open.
    fn open_debugger(&mut self, around: &mut Around<'_>) {
        if let Some(win) = &self.debugging {
            let _ = around.client.activate_window(win.id());
            return;
        }
        let Stage::Running(host) = &mut self.stage else {
            self.note(String::from(
                "The debugger could not open: the session is not running.",
            ));
            return;
        };
        let looks = around.looks();
        let opened = debugging::open(
            (around.client, around.endpoint, around.desktop, looks),
            &self.tasks.title(),
            host,
        );
        match opened {
            Ok(win) => {
                self.debugging = Some(win);
                for screen in self.screens.values_mut() {
                    screen.debugging(true);
                }
            }
            Err(why) => self.note(format!("The debugger could not open: {why}.")),
        }
    }

    /// The desktop refused `refused`: its debugger window's create lets the
    /// debugger go, and why said; its dialog's is answered by the window.
    /// Whether it was either's.
    pub fn debugger_refused(&mut self, client: &mut Client, refused: &Refused) -> bool {
        let refusal = self
            .debugging
            .as_mut()
            .map_or(Refusal::Other, |win| win.desktop_refused(refused));
        if refusal == Refusal::Window {
            self.close_debugger(client);
            self.note(format!(
                "The debugger could not open: the desktop refused it ({}).",
                refused.errno
            ));
        }
        refusal != Refusal::Other
    }

    /// Its debugger could not be drawn, `err` the desktop's refusal: closed,
    /// and why said.
    fn debugger_lost(&mut self, client: &mut Client, err: Errno) {
        self.close_debugger(client);
        self.note(format!(
            "The debugger was closed: it could not be drawn ({err})."
        ));
    }

    /// Its debugger closed, the probe taken off where the session runs.
    fn close_debugger(&mut self, client: &mut Client) {
        let Some(win) = self.debugging.take() else {
            return;
        };
        let host = match &mut self.stage {
            Stage::Running(host) => Some(&mut **host),
            Stage::Starting | Stage::Ended(_) => None,
        };
        debugging::close(win, client, host);
        for screen in self.screens.values_mut() {
            screen.debugging(false);
        }
    }

    fn pause(&mut self, context: Context, paused: bool) {
        let Stage::Running(host) = &mut self.stage else {
            return;
        };
        if host.pause(context, paused) {
            self.tasks.paused(context, paused);
            if let Some(window) = self.screens.get_mut(&context) {
                window.paused(paused);
            }
            self.owed = true;
        }
    }

    fn quit(&mut self, context: Context) {
        if let Stage::Running(host) = &mut self.stage {
            host.quit(context);
        }
    }

    fn own_event(&mut self, around: &mut Around<'_>, event: &WindowEvent, needs: &mut Vec<Need>) {
        match *event {
            WindowEvent::Pointer { x, y, action, .. } => {
                let mut damage = Region::new();
                for input in pointer_input_events(action, pointer_point(x, y)) {
                    if let Some(command) = self.tasks.on_input(&input, around.looks(), &mut damage)
                    {
                        match command {
                            Command::Pause(context, paused) => self.pause(context, paused),
                            Command::Quit(context) => self.quit(context),
                            command => needs.push(Need::Command(command)),
                        }
                    }
                }
                for rect in damage.rects() {
                    self.damage.add(*rect);
                }
            }
            WindowEvent::Scrolled { dx, dy, .. } => {
                let mut damage = Region::new();
                let input = tairix_input::InputEvent::PointerScrolled { dx, dy };
                self.tasks.on_input(&input, around.looks(), &mut damage);
                for rect in damage.rects() {
                    self.damage.add(*rect);
                }
            }
            WindowEvent::ContentReleased { .. } => self.pane.release_frames(),
            WindowEvent::RedrawRequested { .. } => self.owed = true,
            _ => {}
        }
    }

    /// Its window's pointer the desktop's busy one while a task's program
    /// shows its hourglass. A refusal is said once, not asked again.
    fn settle_pointer(&mut self, client: &mut Client) {
        let busy = self.tasks.any_busy();
        if busy == self.busy {
            return;
        }
        self.busy = busy;
        let shape = if busy {
            CursorShape::Busy
        } else {
            CursorShape::Arrow
        };
        if let Err(err) = client.set_cursor(self.pane.id(), shape) {
            app::report(
                APP_NAME,
                format_args!("a session's pointer could not be set ({err})"),
            );
        }
    }

    /// The window `window` held back a present for a frame that came back.
    pub fn frame_returned(&mut self, client: &mut Client, window: u64) {
        if let Some(win) = self.debugging.as_mut().filter(|win| win.owns(window)) {
            if let Err(err) = win.frame_returned(client, window) {
                self.debugger_lost(client, err);
            }
            return;
        }
        if self.pane.id() == window {
            if let Err(err) = self.pane.present_deferred(client, &self.surface) {
                app::report(
                    APP_NAME,
                    format_args!("a session's window could not be presented ({err})"),
                );
            }
            return;
        }
        if let Some(screen) = self
            .screens
            .values_mut()
            .find(|screen| screen.id() == window)
        {
            screen.present_deferred(client);
        }
    }

    /// The desktop refused a resize of `window`.
    pub fn resize_refused(&mut self, window: u64) {
        if let Some(screen) = self
            .screens
            .values_mut()
            .find(|screen| screen.id() == window)
        {
            screen.view_refused();
        }
    }

    /// Everything owed painted and presented; an ended session's screens
    /// closed.
    pub fn paint(&mut self, around: &mut Around<'_>) {
        let (scale, theme) = around.looks();
        if matches!(self.stage, Stage::Ended(_)) {
            self.close_screens(around.client);
        }
        self.settle_pointer(around.client);
        for screen in self.screens.values_mut() {
            screen.paint(around.client, (scale, theme));
        }
        let presented = self
            .debugging
            .as_mut()
            .map(|win| win.present(around.client, (scale, theme)));
        if let Some(Err(err)) = presented {
            self.debugger_lost(around.client, err);
        }
        if !self.owed && self.damage.is_empty() && !self.tasks.owes() {
            return;
        }
        let (width, height) = self.tasks.extent(scale, theme);
        if (width, height) != (self.surface.width(), self.surface.height()) {
            let Some(fresh) = Surface::new(width, height) else {
                app::report(APP_NAME, "no memory to resize a session's window");
                return;
            };
            match self
                .pane
                .resize(around.client, &app::mode_for(width, height))
            {
                Fitted::Adopted => self.surface = fresh,
                Fitted::Deferred => return,
                Fitted::Kept => app::report(APP_NAME, app::SIZE_KEPT),
            }
            self.owed = true;
        }
        if core::mem::take(&mut self.owed) {
            let (width, height) = (self.surface.width(), self.surface.height());
            self.damage.add(Rect::new(0, 0, width, height));
        }
        self.tasks
            .render(&mut self.surface, scale, theme, &mut self.damage);
        let painted = fitted_damage(&self.damage);
        self.damage.clear();
        let presented =
            painted.map(|list| self.pane.present_list(around.client, &self.surface, &list));
        if let Some(Err(err)) = presented {
            app::report(
                APP_NAME,
                format_args!("a session's window could not be presented ({err})"),
            );
        }
    }

    /// The desktop's look changed: everything painted again, and the
    /// debugger's look asked again where it reads more or less.
    pub fn relook(&mut self, client: &mut Client, looks: (Scale, &Theme)) {
        self.owed = true;
        let Some(win) = self.debugging.as_mut() else {
            return;
        };
        if let Some(ask) = win.relook(client, looks) {
            let host = match &mut self.stage {
                Stage::Running(host) => Some(&mut **host),
                Stage::Starting | Stage::Ended(_) => None,
            };
            debugging::relay(win, ask, host);
        }
    }
}

/// A task's command line as its window shows it.
fn task_line(line: &[u8]) -> String {
    if line.is_empty() {
        String::from(BOOT_LINE)
    } else {
        shown(line)
    }
}
