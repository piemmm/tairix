//! The front end: the desktop brought up, the workers started, the documents
//! folder asked for, the shared session's window opened where the user opened
//! the application rather than something for it to run, and the loop that
//! serves every window, session and worker.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::fs::Filetype;
use tairix_abi::notify_ipc::NotifyRequest;
use tairix_abi::origin::ProcId;
use tairix_abi::process::{
    DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG, OPEN_TARGETS_ROLE_ARG, STDIN,
};
use tairix_abi::window_ipc::SlotPress;
use tairix_abi::window_ipc::{
    DocumentsRefusal, PickPurpose, RiscOsChoicesChange, RiscOsMachine, RiscOsMachineMode,
    WindowEvent,
};
use tairix_abi::Errno;
use tairix_appdata::{
    collect_published, see_out_published, submit_published, Opening, Publication, PublishWorker,
    Refusal as StoreRefusal, RtHost, Settings as Store,
};
use tairix_audio::live::{
    self as audio, AudioDone, AudioWorker, Closings, Playback, PlaybackRefusal, Wakes,
};
use tairix_collections::OrderedMap;
use tairix_geometry::{Region, Scale};
use tairix_input::InputEvent;
use tairix_machines::window::{Sheet, SheetEvent, SheetWindow};
use tairix_raster::Surface;
use tairix_riscos_app::begin::{self, real_time};
use tairix_riscos_app::error_box;
use tairix_riscos_app::events::{
    LAUNCH_PLACED, MACHINE_MODE_TOLD, PLACED_ISOLATED, PLACED_SHARED, STATUS_ASKED, STATUS_OPENED,
    STATUS_TELLING,
};
use tairix_riscos_app::guestmenu::Refused as MenuRefused;
use tairix_riscos_app::kept::{Kept, SessionId};
use tairix_riscos_app::launches::Again;
use tairix_riscos_app::moved::{self, Notices};
use tairix_riscos_app::offer::{machine_mode_question, Offers};
use tairix_riscos_app::opening::{Gathering, Granted, Opened, Taking};
use tairix_riscos_app::picks::{Picked, Picks};
use tairix_riscos_app::provenance::{placement, Asked as Placed, Documents, OwnDisc, Placement};
use tairix_riscos_app::settings::{Edited, Form, Settings};
use tairix_riscos_app::slot::{self, Asked as SlotAsked};
use tairix_riscos_app::tasks::{free_number, Command, Kind};
use tairix_riscos_filing::hostfs::protocol::{Refusal, Reply};
use tairix_riscos_kernel::desktop::error_box::ErrorBox;
use tairix_riscos_kernel::desktop::{DesktopFont, DesktopScreen};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_kernel::USA_COUNTRY;
use tairix_riscos_session::host::{Host, Unstarted};
use tairix_riscos_session::protocol::{Begin, Context, Zoned};
use tairix_rt::sync::WorkerWake;
use tairix_rt::work::WorkerGuard;
use tairix_rt::{File, LogSink};
use tairix_sandbox::rt::{SessionMembers, WaitSetReaper};
use tairix_theme::{Theme, ThemeRegistry};
use tairix_util::defer::Admit;
use tairix_window::app::{self, Wake};
use tairix_window::{
    Answer, Desktop, EventDrain, EventError, EventMailbox, EventSource, Parked, PostedRequest,
    Target, WindowClient, WindowEvents,
};

use crate::files::{self, Closing, FileWorker, Launch, Running, Start};
use crate::fonts::{self, FontWorker};
use crate::hostfs::{self, HostFs};
use crate::session::{Around, Need, Session};
use crate::speaker;

use tairix_riscos_app::APP_NAME;

/// The window client.
pub type Client = WindowClient<app::RtWindowTransport>;

/// Why a launch its session could not be handed was let go.
const UNHANDED: &str = "there was no room to hand it over";

/// Wait-set tokens: the workers', then each session's read and write pipes,
/// its HostFS worker's wake and its speaker's notices by its id.
const FILES_TOKEN: u64 = app::FIRST_APP_TOKEN;
const FONTS_TOKEN: u64 = FILES_TOKEN + 1;
const SETTINGS_TOKEN: u64 = FONTS_TOKEN + 1;
const AUDIO_TOKEN: u64 = SETTINGS_TOKEN + 1;
const REAPED_TOKEN: u64 = AUDIO_TOKEN + 1;
const FIRST_SESSION_TOKEN: u64 = REAPED_TOKEN + 1;
const TOKENS_PER_SESSION: u64 = 4;

/// Session `id`'s tokens.
struct SessionTokens {
    read: u64,
    write: u64,
    hostfs: u64,
    sound: u64,
}

const fn session_tokens(id: SessionId) -> SessionTokens {
    let first = FIRST_SESSION_TOKEN + TOKENS_PER_SESSION * id;
    SessionTokens {
        read: first,
        write: first + 1,
        hostfs: first + 2,
        sound: first + 3,
    }
}

/// What woke the loop.
#[derive(Default)]
struct Woke {
    /// The tokens that fired, each once.
    tokens: Vec<u64>,
    desktop: bool,
    pressure: bool,
}

struct RtEventSource<'a> {
    mailbox: EventMailbox,
    set: u64,
    files: &'a FileWorker,
    fonts: &'a FontWorker,
    writer: &'a PublishWorker<Settings>,
    audio: &'a AudioWorker<SessionId>,
    reaper: &'a WaitSetReaper,
    due: &'a core::cell::Cell<Option<u64>>,
    woke: &'a RefCell<Woke>,
}

impl EventDrain for RtEventSource<'_> {
    fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
        self.mailbox.try_next(event)
    }
}

impl EventSource for RtEventSource<'_> {
    fn park(&mut self) -> Result<Parked, Errno> {
        let mut woke = self.woke.borrow_mut();
        Ok(match app::park_until_due(self.set, self.due.get())? {
            None => Parked::Interrupted,
            Some(Wake::App(token)) => {
                // A worker's readiness is a level, taken here or the park
                // would spin on it.
                match token {
                    FILES_TOKEN => self.files.wake().drain(),
                    FONTS_TOKEN => self.fonts.wake().drain(),
                    SETTINGS_TOKEN => self.writer.wake().drain(),
                    AUDIO_TOKEN => self.audio.wake().drain(),
                    REAPED_TOKEN => self.reaper.collect(),
                    _ => {}
                }
                // A token lost to a full list fires again: the wait-set is
                // level-triggered.
                if !woke.tokens.contains(&token) && woke.tokens.try_reserve(1).is_ok() {
                    woke.tokens.push(token);
                }
                Parked::Interrupted
            }
            Some(Wake::DesktopChanged) => {
                woke.desktop = true;
                Parked::Interrupted
            }
            Some(Wake::PressureChanged) => {
                woke.pressure = true;
                tairix_font::trim_glyph_cache();
                Parked::Interrupted
            }
            Some(Wake::Event | Wake::PressureUnchanged) => Parked::Served,
        })
    }
}

/// The settings form as a sheet.
struct SettingsSheet(Form);

impl Sheet for SettingsSheet {
    type Answer = Edited;

    fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32) {
        self.0.extent(scale, theme)
    }

    fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme) {
        self.0.render(surface, scale, theme);
    }

    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Edited> {
        self.0.on_input(event, at_ns, looks, damage)
    }
}

/// The machines as the icon bar's menu last listed them.
#[derive(Default)]
struct Listed {
    /// The declaration that listed them.
    revision: u32,
    /// Their sessions, in the order of their rows.
    sessions: Vec<SessionId>,
    /// How their rows name them.
    names: Vec<String>,
}

/// The front end.
struct App {
    client: Client,
    desktop: Desktop,
    themes: ThemeRegistry,
    endpoint: u64,
    set: u64,
    files: Arc<FileWorker>,
    fonts: Arc<FontWorker>,
    writer: Arc<PublishWorker<Settings>>,
    /// Opens and closes the sessions' sound streams.
    audio: Arc<AudioWorker<SessionId>>,
    settings: Publication<Settings>,
    refusals: Vec<StoreRefusal>,
    sessions: Vec<Session>,
    /// Each started session's HostFS worker, until its server is let go.
    hostfs: OrderedMap<SessionId, HostFs>,
    /// Launches for a session that came before its HostFS started.
    undelivered: Kept<Launch>,
    next_id: SessionId,
    /// The shared session, where it runs.
    shared: Option<SessionId>,
    listed: Listed,
    /// A session went since the machines were listed.
    relist: bool,
    documents: Documents,
    /// Launches that came before the documents folder's grant settled, which
    /// their placement depends on.
    unplaced: Vec<(Launch, bool)>,
    /// The open being read: the folders it hands over to boot, until the
    /// target they are booted for comes.
    opening: Gathering,
    /// Whether the desktop is owed word that what its opens handed over was
    /// taken.
    taking: Taking,
    /// The zone store, once read and found sound.
    zone: Option<Arc<Vec<u8>>>,
    font: DesktopFont,
    /// The desktop the sessions' Wimps see.
    screen: DesktopScreen,
    /// The settings, and the window they are owned by.
    sheet: Option<(u64, SheetWindow<SettingsSheet>)>,
    picks: Picks,
    /// The programs offered a run in machine mode, by the alert asking.
    offers: Offers<Running>,
    /// The notices of programs moved to machine mode.
    notices: Notices,
    /// The sessions' error boxes, by the alert showing each.
    error_boxes: error_box::Shown,
    /// The window of the application's the user works in, as the desktop
    /// last said.
    focused: Option<u64>,
    /// What the loop let go this turn, for the file worker to close.
    closing: Closing,
    quit: bool,
}

/// The desktop a session's Wimp sees on `desktop` under `theme`.
fn wimp_screen(desktop: &Desktop, theme: &Theme) -> DesktopScreen {
    let info = desktop.info();
    begin::desktop_screen(
        (info.work_width_px(), info.work_height_px()),
        desktop.scale(),
        theme,
    )
}

/// The reply a reveal the desktop could not be asked gets.
fn refused_reveal() -> Vec<u8> {
    let mut reply = Vec::new();
    Reply::Refused(Refusal::Failed).encode(&mut reply);
    reply
}

/// `launch` given to `hostfs` to deliver: whether there was room.
fn hand_over(hostfs: &HostFs, launch: Launch) -> bool {
    hostfs.submit(hostfs::Job::Deliver {
        launch: Some(launch),
    })
}

/// The streams `closings` holds closed on the audio worker, so neither the
/// window loop nor the file worker waits on the audio service.
fn close_off_loop(audio: &AudioWorker<SessionId>, closings: &mut Closings) {
    closings.hand_to(audio, |why| app::report(APP_NAME, why));
}

impl App {
    fn live(&self) -> Settings {
        *self.settings.live()
    }

    /// The loop's own borrow of what a session needs.
    fn around(&mut self, now: u64) -> (Around<'_>, &mut Vec<Session>) {
        let live = *self.settings.live();
        (
            Around {
                client: &mut self.client,
                endpoint: self.endpoint,
                desktop: &self.desktop,
                theme: self.themes.active(),
                now,
                scaling: live.scaling,
                order: live.buttons,
            },
            &mut self.sessions,
        )
    }

    fn session_mut(&mut self, id: SessionId) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|session| session.id() == id)
    }

    /// Tell the user a program they ran was not run, for `why`.
    fn unrun(&mut self, why: &str) {
        app::refuse(
            &mut self.client,
            (APP_NAME, self.endpoint),
            None,
            "A RISC OS program could not be run",
            why,
        );
    }

    /// A new session of `kind`, no window open: its id, none where there is no
    /// memory for it.
    fn new_session(&mut self, kind: Kind) -> Option<SessionId> {
        self.sessions.try_reserve(1).ok()?;
        let id = self.next_id;
        self.next_id += 1;
        let tokens = session_tokens(id);
        let members = SessionMembers::new(self.set, tokens.read, tokens.write);
        let offers = !self.live().isolate_all && kind == Kind::Shared;
        let taken = |number| self.sessions.iter().any(|other| other.number() == number);
        let number = free_number(self.sessions.len(), taken);
        let session = Session::new(id, (kind, number), offers, self.screen, members);
        self.sessions.push(session);
        Some(id)
    }

    /// The status window of session `at` opened, recorded as opened for
    /// `reason`.
    fn open_status(&mut self, at: usize, reason: &str) {
        let (mut around, sessions) = self.around(tairix_rt::clock_get());
        let Some(session) = sessions.get_mut(at) else {
            return;
        };
        match session.open_window(&mut around) {
            Ok(()) => {
                tairix_log::info(&LogSink, STATUS_OPENED, reason);
            }
            Err(why) => {
                app::refuse(
                    &mut self.client,
                    (APP_NAME, self.endpoint),
                    None,
                    "A machine's window could not be opened",
                    &why,
                );
            }
        }
    }

    /// Session `id`'s status window put in front of the user, who asked for
    /// it: brought forward where it is open.
    fn show_status(&mut self, id: SessionId) {
        let Some(at) = self.sessions.iter().position(|session| session.id() == id) else {
            return;
        };
        let Some(window) = self.sessions[at].window_id() else {
            return self.open_status(at, STATUS_ASKED);
        };
        if let Err(err) = self.client.activate_window(window) {
            app::report(
                APP_NAME,
                alloc::format!("a machine's window could not be brought forward ({err})"),
            );
        }
    }

    /// The status window of each session with something to tell the user
    /// brought up to tell it: opened, or opened afresh where they had put it
    /// out of sight.
    fn tell_problems(&mut self) {
        for at in 0..self.sessions.len() {
            if self.sessions[at].take_telling() {
                self.close_status(at);
                self.open_status(at, STATUS_TELLING);
            }
        }
    }

    /// The status window of session `at` closed, and the settings and the pick
    /// asked for from it with it. The session goes on.
    fn close_status(&mut self, at: usize) {
        let Some(window) = self.sessions[at].window_id() else {
            return;
        };
        if self
            .sheet
            .as_ref()
            .is_some_and(|(owner, _)| *owner == window)
        {
            self.close_sheet();
        }
        self.pick_ended(window);
        self.sessions[at].close_window(&mut self.client);
    }

    /// The pick asked for from `window` ended with no file to run: one handed
    /// over for it let go.
    fn pick_ended(&mut self, window: u64) {
        if let Some(handle) = self.picks.ended(window) {
            self.closing.handle(handle);
        }
    }

    /// The machines listed on the icon bar's menu as they now are, where that
    /// has changed.
    fn list_machines(&mut self) {
        let mut moved = core::mem::take(&mut self.relist);
        for session in &mut self.sessions {
            moved |= session.take_relisted();
        }
        if !moved {
            return;
        }
        let mut machines: Vec<(u32, String, SessionId)> = self
            .sessions
            .iter()
            .map(|session| (session.number(), session.listed_as(), session.id()))
            .collect();
        machines.sort_unstable();
        let (names, sessions): (Vec<String>, Vec<SessionId>) = machines
            .into_iter()
            .map(|(_, name, session)| (name, session))
            .unzip();
        if names == self.listed.names && sessions == self.listed.sessions {
            return;
        }
        self.listed = Listed {
            revision: self.listed.revision.wrapping_add(1),
            sessions,
            names,
        };
        self.declare_slot();
    }

    /// The application's icon-bar slot declared, listing the machines.
    fn declare_slot(&mut self) {
        let declared = slot::declaration(self.endpoint, self.listed.revision, &self.listed.names);
        // A refusal is an answer: the windows still reach the application.
        if let Err(refused) = tairix_window::declare_app_bar(&mut self.client, declared) {
            app::report(APP_NAME, format_args!("{refused}"));
        }
    }

    /// Session `id`'s worker asked to start, `own` holding the documents
    /// folder, `launch` its first.
    fn start(&mut self, id: SessionId, own: bool, launch: Option<Launch>) {
        let kind = self.session_mut(id).map(|session| session.kind());
        let job = files::Job::Start(Start {
            session: id,
            own,
            isolated: kind == Some(Kind::Isolated),
            machine: kind.and_then(Kind::machine),
            launch,
            setting: self.live().ceiling_bytes(),
            zone: self.desktop.info().zone(),
        });
        if self.files.submit_as(job, Admit::BoundElseOwn).is_err() {
            if let Some(session) = self.session_mut(id) {
                session.refused("there was no room to start it");
            }
        }
    }

    /// Whether this process was started for something it is to run: a launch
    /// document, taken here and placed by its provenance once its volume is
    /// known, or what the desktop is about to hand over.
    fn started_to_run(&mut self) -> bool {
        let writable = match tairix_rt::arg(1) {
            Some(arg) if arg == DOCUMENT_WRITABLE_ROLE_ARG => true,
            Some(arg) if arg == DOCUMENT_ROLE_ARG => false,
            arg => return arg.is_some_and(|arg| arg == OPEN_TARGETS_ROLE_ARG),
        };
        let name = tairix_rt::arg(2)
            .and_then(|raw| core::str::from_utf8(raw).ok())
            .map(|path| String::from(path.rsplit('/').next().unwrap_or(path)))
            .unwrap_or_default();
        let job = files::Job::Look {
            file: Some(File::adopt(STDIN)),
            name,
            writable,
        };
        if self.files.submit_as(job, Admit::BoundElseOwn).is_ok() {
            self.taking.asked();
        } else {
            self.unrun("there was no room to look at it");
        }
        true
    }

    /// `granted` taken to run, in the shared session where `shared`.
    fn take(&mut self, granted: Granted, shared: bool) {
        let job = files::Job::Take {
            granted: Some(granted),
            shared,
        };
        match self.files.submit_as(job, Admit::BoundElseOwn) {
            Ok(_) => self.taking.asked(),
            Err(files::Job::Take {
                granted: Some(granted),
                ..
            }) => {
                granted.release(|handle| self.closing.handle(handle));
                self.unrun("there was no room to take it");
            }
            Err(_) => {}
        }
    }

    /// `launch` run where the user's choice for its application or its
    /// provenance places it, once the documents folder's grant has settled.
    fn place(&mut self, launch: Launch, shared: bool) {
        if let Some(machine) = launch.machine() {
            // A machine boots nothing.
            let Launch { booted, runs } = launch;
            for app in booted {
                self.closing.app(app);
            }
            self.run_in_machine_mode(runs, machine);
            return;
        }
        if self.documents.unsettled() {
            if self.unplaced.try_reserve(1).is_ok() {
                self.unplaced.push((launch, shared));
            } else {
                self.closing.launch(launch);
                self.unrun("there was no room to keep it");
            }
            return;
        }
        let live = self.live();
        let asked = if shared {
            Placed::Shared
        } else {
            Placed::ByProvenance
        };
        let placed = placement(
            launch.volumes(),
            self.documents.volume(),
            asked,
            live.isolate_all,
        );
        tairix_log::info(
            &LogSink,
            LAUNCH_PLACED,
            match placed {
                Placement::Shared => PLACED_SHARED,
                Placement::Isolated => PLACED_ISOLATED,
            },
        );
        let session = match placed {
            Placement::Shared => self.shared_session(),
            Placement::Isolated => self.new_session(Kind::Isolated),
        };
        match (placed, session) {
            (Placement::Shared, Some(id)) => self.deliver(id, launch),
            (Placement::Isolated, Some(id)) => {
                if let Some(why) = self.documents.refusal() {
                    let said = alloc::format!(
                        "The RISC OS folder in Documents was not granted: {why}. Programs from your own storage run isolated."
                    );
                    if let Some(session) = self.session_mut(id) {
                        session.aside(said);
                    }
                }
                self.start(id, false, Some(launch));
            }
            (_, None) => {
                self.closing.launch(launch);
                self.unrun("there was no memory for its session");
            }
        }
    }

    /// `launch` delivered to `session` by its HostFS worker, or kept for the
    /// worker until the session has started.
    fn deliver(&mut self, session: SessionId, launch: Launch) {
        let handed = match self.hostfs.get(&session) {
            Some(hostfs) => hand_over(hostfs, launch),
            None => match self.undelivered.keep(session, launch) {
                Ok(()) => true,
                Err(launch) => {
                    self.closing.launch(launch);
                    false
                }
            },
        };
        if !handed {
            self.unrun(UNHANDED);
        }
    }

    /// An answer of the open's queue taken: a folder booted for the target to
    /// come gathered, a target to run taken with what was gathered for it,
    /// and what was handed over for nothing let go and said.
    fn opened(&mut self, answer: Result<Option<Target>, Errno>) {
        self.taking.answered(&answer);
        if let Err(err) = &answer {
            self.unrun(&alloc::format!("what was handed over was lost ({err})"));
        }
        let closing = &mut self.closing;
        let opened = self
            .opening
            .answered(answer, |handle| closing.handle(handle));
        match opened {
            Opened::Nothing => {}
            Opened::Launch(granted) => self.take(granted, false),
            Opened::Lost => self.unrun("part of what was handed over for it was lost"),
            Opened::NeverCame => {
                self.unrun("only the applications to boot for it were handed over");
            }
        }
    }

    /// The documents folder asked for.
    fn ask_documents(&mut self) {
        if let Err(err) = self.client.request_documents_folder() {
            self.documents_refused(alloc::format!("it could not be asked for ({err})"));
        }
    }

    /// The shared session: the one running, or one made now, started as what
    /// came of the documents folder is known. None where there is no memory
    /// for one.
    fn shared_session(&mut self) -> Option<SessionId> {
        if self.shared.is_none() {
            self.shared = Some(self.new_session(Kind::Shared)?);
            if self.documents.ask_again() {
                self.ask_documents();
            } else {
                self.start_shared();
            }
        }
        self.shared
    }

    /// The shared session, where one waits to, started with the documents
    /// folder as its own disc, or without one, which its window says; not yet
    /// where the folder is still to be granted or refused.
    fn start_shared(&mut self) {
        let Some(id) = self.shared else {
            return;
        };
        let Some(disc) = self.documents.give() else {
            return;
        };
        let own = matches!(disc, OwnDisc::Folder);
        if let (OwnDisc::Without(why), Some(session)) = (disc, self.session_mut(id)) {
            session.note(alloc::format!(
                "The RISC OS folder in Documents was not granted: {why}. The session runs without its own disc."
            ));
        }
        self.start(id, own, None);
    }

    /// The documents folder refused, or not taken, for `why`.
    fn documents_refused(&mut self, why: String) {
        if self.documents.refuse(why) {
            self.documents_settled();
        }
    }

    /// What came of the documents folder is known: the shared session waiting
    /// for it started, before a launch waiting for it is handed to it.
    fn documents_settled(&mut self) {
        self.start_shared();
        self.place_unplaced();
    }

    /// The files that waited for the documents folder's grant to settle,
    /// placed.
    fn place_unplaced(&mut self) {
        for (launch, shared) in core::mem::take(&mut self.unplaced) {
            self.place(launch, shared);
        }
    }

    /// The zone store asked of `grantor`, the desktop's session: a blocking
    /// request, made at bring-up while no frame is owed.
    fn ask_zone(&mut self, grantor: ProcId) {
        let handle = match begin::granted(self.client.zone_store()) {
            Ok(handle) => handle,
            Err(said) => return app::report(APP_NAME, said),
        };
        if self
            .files
            .submit_as(files::Job::Zone { handle, grantor }, Admit::BoundElseOwn)
            .is_err()
        {
            drop(File::from_delegation_by(handle, grantor));
            app::report(APP_NAME, begin::unread("there was no room to read them"));
        }
    }

    /// The run begun, `server` the desktop's session: what it needs of the
    /// desktop asked for, and what it was started for taken, or a machine's
    /// window shown to the user who started it for nothing in particular.
    fn begin(&mut self, server: ProcId) {
        // First, as the documents folder is granted to an application the
        // desktop can answer.
        self.declare_slot();
        self.settings_landed();
        self.ask_zone(server);
        self.ask_font();
        self.ask_documents();
        if !self.started_to_run() {
            self.show_some_machine();
        }
    }

    /// The desktop font worked out from the desktop's text.
    fn ask_font(&mut self) {
        let text = self.desktop.info().text();
        if self
            .fonts
            .submit_as(fonts::Job::Desktop(text), Admit::BoundElseOwn)
            .is_err()
        {
            app::report(
                APP_NAME,
                "the desktop font could not be worked out: there was no room",
            );
        }
    }

    /// Each HostFS wake drained whose token fired: before what landed is
    /// collected, so a nudge for an answer landing in between is never lost.
    fn drain_fired(&self, tokens: &[u64]) {
        for hostfs in self.hostfs.values() {
            if tokens.contains(&hostfs.token()) {
                hostfs.drain();
            }
        }
    }

    /// What the workers finished.
    fn collect(&mut self) {
        let mut served = Vec::new();
        for (&id, hostfs) in &self.hostfs {
            hostfs.collect(|done| served.push((id, done)));
        }
        for (id, done) in served {
            self.landed_hostfs(id, done);
        }
        let mut landed = Vec::new();
        self.files.collect_landed(|done| landed.push(done));
        for done in landed {
            self.landed_file(done);
        }
        let mut heard = Vec::new();
        self.audio.collect_landed(|done| heard.push(done));
        for done in heard {
            match done {
                AudioDone::Opened { token, playback } => self.sounded(token, playback),
                AudioDone::Closed(Some(refused)) => app::report(APP_NAME, refused),
                AudioDone::Closed(None) => {}
            }
        }
        let mut landed = Vec::new();
        self.fonts.collect_landed(|done| landed.push(done));
        for done in landed {
            match done {
                fonts::Done::Relayed {
                    session,
                    serial,
                    reply,
                } => {
                    if let Some(session) = self.session_mut(session) {
                        session.answer(serial, reply.as_deref());
                    }
                }
                fonts::Done::Desktop(font) => {
                    self.font = font;
                    for session in &mut self.sessions {
                        session.font(font);
                    }
                }
            }
        }
        if collect_published(&*self.writer, &mut self.settings, &mut self.refusals) {
            self.settings_landed();
        }
    }

    /// The directory a reveal of session `id` was minted as `location` shown
    /// to the user in the desktop's file manager, from the session's window
    /// they work in: the desktop decides whether it shows it. A session they
    /// work in no window of reveals nothing, and another's window never lends
    /// a reveal its standing.
    fn reveal(&mut self, id: SessionId, location: u64) -> Result<u64, Errno> {
        let session = self
            .sessions
            .iter()
            .find(|session| session.id() == id)
            .ok_or(Errno::NotFound)?;
        let window = self
            .focused
            .filter(|&window| session.owns(window))
            .ok_or(Errno::PermissionDenied)?;
        self.client.reveal_document(window, location)
    }

    fn landed_hostfs(&mut self, id: SessionId, done: hostfs::Done) {
        match done {
            hostfs::Done::Relayed {
                serial,
                context,
                reply,
                revealed,
                writes,
            } => {
                let shown = revealed.map(|location| self.reveal(id, location).is_ok());
                let reply = if shown == Some(false) {
                    Some(refused_reveal())
                } else {
                    reply
                };
                if let Some(session) = self.session_mut(id) {
                    if shown == Some(true) {
                        session.showed(context);
                    }
                    if writes {
                        session.wrote(context);
                    }
                    session.answer(serial, reply.as_deref());
                }
            }
            hostfs::Done::Delivered(delivered) => {
                let Some(session) = self.sessions.iter_mut().find(|session| session.id() == id)
                else {
                    self.closing.delivered(delivered.ok());
                    return;
                };
                match delivered {
                    Ok(delivered) => session.launch_delivered(delivered),
                    Err(why) => {
                        session.note(alloc::format!("A program could not be run: {why}."));
                    }
                }
            }
            hostfs::Done::Ended => {
                self.hostfs.remove(&id);
            }
        }
    }

    fn landed_file(&mut self, done: files::Done) {
        match done {
            files::Done::Documents(Ok(volume)) => {
                if self.documents.taken(volume) {
                    self.documents_settled();
                }
            }
            files::Done::Documents(Err(why)) => self.documents_refused(why),
            files::Done::Zone(Ok(store)) => self.zone = Some(store),
            files::Done::Zone(Err(why)) => app::report(APP_NAME, begin::unread(why)),
            files::Done::Started { session, started } => self.started(session, started),
            files::Done::Taken { taken, shared } => {
                self.taking.done();
                match taken {
                    Ok(launch) => self.place(launch, shared),
                    Err(why) => self.unrun(&why),
                }
            }
            files::Done::Closed => self.taking.done(),
            files::Done::Notified {
                raised,
                answer: Ok(()),
            } => {
                if raised {
                    tairix_log::info(
                        &LogSink,
                        MACHINE_MODE_TOLD,
                        "TAIRiX Bridge: the desktop took the notice of a program moved to machine mode",
                    );
                }
            }
            files::Done::Notified {
                answer: Err(err), ..
            } => app::report(
                APP_NAME,
                alloc::format!("a notice could not be raised or lowered ({err})"),
            ),
        }
    }

    /// Session `id`'s sound stream adopted, or why it has none said; one for
    /// a session closed meanwhile is closed.
    fn sounded(&mut self, id: SessionId, playback: Result<Playback, PlaybackRefusal>) {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id() == id) else {
            if let Ok(playback) = playback {
                let mut closings = Closings::default();
                closings.let_go(playback, |why| app::report(APP_NAME, why));
                close_off_loop(&self.audio, &mut closings);
            }
            return;
        };
        match playback {
            Ok(playback) => session.sounding(playback),
            Err(refusal) => {
                session.aside(alloc::format!("The session plays silently: {refusal}."));
            }
        }
        self.close_let_go(id);
    }

    /// The streams session `id` let go closed on the audio worker.
    fn close_let_go(&mut self, id: SessionId) {
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id() == id) {
            close_off_loop(&self.audio, session.closings());
        }
    }

    fn started(&mut self, id: SessionId, started: Result<files::Started, String>) {
        let started = match started {
            Ok(started) => started,
            Err(why) => {
                self.unstarted(id, &why);
                return;
            }
        };
        if self.hostfs.try_reserve(1).is_err() {
            self.closing.start(started);
            self.unstarted(id, files::UNKEPT_FILES);
            return;
        }
        let hostfs = HostFs::start(started.hostfs, self.set, session_tokens(id).hostfs);
        // The room was made above, so the insertion cannot be refused.
        let _ = self.hostfs.try_insert(id, hostfs);
        let zoned = started
            .zone
            .as_deref()
            .zip(self.zone.as_deref())
            .map(|(name, store)| Zoned { store, name });
        let wall = tairix_rt::wall_time().map(|reading| reading.time());
        let begin = Begin {
            ram_pages: started.plan.guest.pages(),
            memo_pages: started.plan.memo_pages,
            slot_bytes: started.plan.slot_bytes,
            real_time: wall.map_or(0, real_time),
            zone: zoned,
            keyboard: USA_COUNTRY,
            font: self.font,
            screen: self.screen,
            pressure: tairix_rt::pressure::gauge().band(),
            platform: started.platform,
            cache_key: started.cache_key,
        };
        let host = Host::start(started.channel, LogSink, &begin);
        let plan = started.plan;
        match host {
            Ok(host) => {
                let Some(session) = self.sessions.iter_mut().find(|session| session.id() == id)
                else {
                    self.end_hostfs(id);
                    self.closing.delivered(started.delivered);
                    return;
                };
                let wakes = Wakes {
                    set: self.set,
                    token: session_tokens(id).sound,
                };
                let asked = audio::ask_stream(&self.audio, id, speaker::request(wakes));
                session.started(alloc::boxed::Box::new(host), &plan, started.delivered);
                if let Some(why) = started.unbooted {
                    session.note(alloc::format!(
                        "Not every application in the RISC OS folder's !Boot.Resources was handed over: {why}."
                    ));
                }
                if !asked {
                    session.aside(String::from(
                        "The session plays silently: there was no room to ask for its sound.",
                    ));
                }
                let mut handed = true;
                if let Some(hostfs) = self.hostfs.get(&id) {
                    self.undelivered
                        .take(id, |launch| handed &= hand_over(hostfs, launch));
                }
                if !handed {
                    self.unrun(UNHANDED);
                }
                if let Some(notice) = self.notices.started(id) {
                    self.notify(&notice);
                }
            }
            Err(unstarted) => {
                let why = match unstarted {
                    Unstarted::Session(_) => "the sandbox would not admit its worker",
                    Unstarted::Share => "its worker was handed no screen memory",
                    Unstarted::NoMemory => "there was no memory for it",
                };
                self.end_hostfs(id);
                self.closing.delivered(started.delivered);
                self.unstarted(id, why);
            }
        }
    }

    /// Session `id` did not start, for `why`: said in its window, with each
    /// file kept for it.
    fn unstarted(&mut self, id: SessionId, why: &str) {
        let closing = &mut self.closing;
        let Some(session) = self.sessions.iter_mut().find(|session| session.id() == id) else {
            self.undelivered.take(id, |launch| closing.launch(launch));
            return;
        };
        session.refused(why);
        self.undelivered.take(id, |launch| {
            session.note(alloc::format!(
                "{} could not be run: its session did not start.",
                launch.runs.name()
            ));
            closing.launch(launch);
        });
    }

    /// Session `id`'s HostFS worker asked to let its server go, after what it
    /// was asked before; let go of now where it has no room to ask.
    fn end_hostfs(&mut self, id: SessionId) {
        let asked = self
            .hostfs
            .get(&id)
            .is_some_and(|hostfs| hostfs.submit(hostfs::Job::End));
        if !asked {
            self.hostfs.remove(&id);
        }
    }

    /// What the settings writer answered: a refusal said, in the settings'
    /// window while it is open, and what the store put back shown.
    fn settings_landed(&mut self) {
        let owner = self.sheet.as_ref().map(|(owner, _)| *owner);
        for refusal in self.refusals.drain(..) {
            match owner {
                Some(owner) => {
                    let detail = alloc::format!("{refusal}");
                    app::refuse(
                        &mut self.client,
                        (APP_NAME, self.endpoint),
                        Some(owner),
                        "A setting was not kept",
                        &detail,
                    );
                }
                None => app::report(APP_NAME, refusal),
            }
        }
        self.show_live();
    }

    /// What the settings in force changed since they were last shown,
    /// applied to every session and screen and the open form, so nothing
    /// shows a value the store does not hold.
    fn show_live(&mut self) {
        let effects = self
            .settings
            .take_pending(|shown, live| live.effects(shown));
        if let Some(isolate_all) = effects.isolate_all {
            for session in &mut self.sessions {
                session.offer_shared(!isolate_all && session.kind() == Kind::Shared);
            }
        }
        if let Some(scaling) = effects.scaling {
            for session in &mut self.sessions {
                session.scale(scaling);
            }
        }
        let live = self.live();
        let looks = (self.desktop.scale(), self.themes.active());
        if let Some((_, sheet)) = self.sheet.as_mut() {
            if *sheet.sheet().0.settings() != live {
                sheet.change(&mut self.client, looks, |sheet, damage| {
                    sheet.0.restate(live, looks, damage);
                });
            }
        }
    }

    /// The settings changed as the form says: what each change touches
    /// applied, the store committed where the control settled.
    fn edited(&mut self, now: Settings, settled: bool) {
        let was = self.live();
        self.settings.edit(&was, &now);
        self.show_live();
        if settled {
            let job = self.settings.settle();
            if submit_published(&*self.writer, &mut self.settings, job, &mut self.refusals) {
                self.settings_landed();
            }
        }
    }

    fn open_settings(&mut self, owner: u64) {
        if self.sheet.is_some() {
            return;
        }
        let sheet = SettingsSheet(Form::new(self.live()));
        let looks = (self.desktop.scale(), self.themes.active());
        let title = tairix_riscos_app::settings::TITLE;
        match SheetWindow::open(
            &mut self.client,
            (owner, self.endpoint),
            looks,
            sheet,
            title,
        ) {
            Ok(window) => self.sheet = Some((owner, window)),
            Err(why) => {
                app::refuse(
                    &mut self.client,
                    (APP_NAME, self.endpoint),
                    Some(owner),
                    "The settings could not be opened",
                    &why,
                );
            }
        }
    }

    fn sheet_event(&mut self, event: &WindowEvent) {
        let Some((_, sheet)) = self.sheet.as_mut() else {
            return;
        };
        let looks = (self.desktop.scale(), self.themes.active());
        match sheet.event(&mut self.client, event, looks) {
            SheetEvent::Nothing => {}
            SheetEvent::Closed | SheetEvent::Answered(Edited::Closed) => self.close_sheet(),
            SheetEvent::Answered(Edited::Changed { settled }) => {
                let now = *sheet.sheet().0.settings();
                self.edited(now, settled);
            }
        }
    }

    fn close_sheet(&mut self) {
        if let Some((_, sheet)) = self.sheet.take() {
            sheet.close(&mut self.client);
        }
    }

    /// A command from session `id`'s window.
    fn command(&mut self, id: SessionId, command: Command) {
        let Some(window) = self.session_mut(id).and_then(|session| session.window_id()) else {
            return;
        };
        match command {
            // A window's open pick concludes first: the desktop refuses a
            // second, and its refusal must not take the first's place.
            Command::Run | Command::RunShared if self.picks.under_way(window) => {}
            Command::Run | Command::RunShared => {
                if !self.picks.asked(window, command == Command::RunShared) {
                    app::report(
                        APP_NAME,
                        "no file could be asked for: there was no memory to follow it",
                    );
                } else if let Err(err) = self.client.pick_file(window, PickPurpose::Open) {
                    self.pick_ended(window);
                    app::report(
                        APP_NAME,
                        alloc::format!("no file could be asked for ({err})"),
                    );
                }
            }
            Command::Settings => self.open_settings(window),
            Command::Pause(..) | Command::Quit(_) | Command::QuitTask(_) => {}
        }
    }

    /// One relay a session asked for, carried by the worker it is for.
    fn relay(
        &mut self,
        id: SessionId,
        side: Side,
        (serial, context): (u32, Context),
        request: Vec<u8>,
    ) {
        let desktop = self.client.session();
        let taken = match side {
            Side::Files => self.hostfs.get(&id).is_some_and(|hostfs| {
                hostfs.submit(hostfs::Job::Relay {
                    serial,
                    context,
                    request,
                    desktop,
                })
            }),
            Side::Fonts => self
                .fonts
                .submit_as(
                    fonts::Job::Relay {
                        session: id,
                        serial,
                        request,
                    },
                    Admit::BoundElseOwn,
                )
                .is_ok(),
            Side::Desktop => self.show_error_box(id, serial, &request),
        };
        if !taken {
            if let Some(session) = self.session_mut(id) {
                session.answer(serial, None);
            }
        }
    }

    /// Session `id`'s relay `serial`, an error box, shown as an alert of the
    /// application's: false where it could not be. It holds no window, as the
    /// session's may be closed under it and its guest waits for the answer.
    fn show_error_box(&mut self, id: SessionId, serial: u32, request: &[u8]) -> bool {
        let Some(alert) = ErrorBox::decode(request)
            .as_ref()
            .and_then(error_box::alert_of)
        else {
            return false;
        };
        if !self.error_boxes.room() {
            return false;
        }
        match self.client.open_alert(self.endpoint, None, &alert) {
            Ok(shown) => self.error_boxes.asked(shown, id, serial),
            Err(err) => {
                app::report(
                    APP_NAME,
                    alloc::format!("an error box could not be shown ({err})"),
                );
                false
            }
        }
    }

    /// What each session's worker sent taken, and what that needs done.
    fn pump(&mut self, now: u64) {
        let mut needs: Vec<(SessionId, Need)> = Vec::new();
        let mut ended = Vec::new();
        {
            let (mut around, sessions) = self.around(now);
            for session in sessions.iter_mut() {
                let mut asked = Vec::new();
                session.pump(&mut around, &mut asked);
                if session.take_ended() {
                    ended.push(session.id());
                }
                needs.extend(asked.into_iter().map(|need| (session.id(), need)));
            }
        }
        for session in &mut self.sessions {
            session.follow_speaker();
            close_off_loop(&self.audio, session.closings());
        }
        let mut moving = Vec::new();
        for (id, need) in needs {
            match need {
                Need::MachineMode {
                    again: Again::Moved(kept),
                    why,
                } => moving.push((kept, why)),
                need => self.serve_need(id, need),
            }
        }
        for id in ended {
            self.files_let_go(id);
        }
        // Before the retain drops a finished session and what it let go.
        for session in &mut self.sessions {
            for running in session.take_released() {
                self.closing.run(running);
            }
            if session.finished() {
                session.leave_desktop(&mut self.client);
            }
        }
        while let Some(at) = self.sessions.iter().position(Session::finished) {
            self.close_status(at);
            let session = self.sessions.remove(at);
            self.relist = true;
            if let Some(notice) = self.notices.ended(session.id()) {
                self.notify(&notice);
            }
        }
        // Once the machines they ran in are gone, so the ones they move to are
        // numbered as those were.
        for (kept, why) in moving {
            self.move_to_machine_mode(kept, &why);
        }
    }

    /// Session `at` let go: its worker ended, its windows and settings
    /// closed, its files let go. The application stays on the icon bar.
    fn let_go(&mut self, at: usize) {
        self.close_status(at);
        let session = self.sessions.remove(at);
        self.relist = true;
        let id = session.id();
        let (mut closings, released) = session.close(&mut self.client);
        close_off_loop(&self.audio, &mut closings);
        for running in released {
            self.closing.run(running);
        }
        self.files_let_go(id);
        if let Some(notice) = self.notices.ended(id) {
            self.notify(&notice);
        }
    }

    /// *Quit* from the icon bar: every session ended and its windows closed.
    fn quit_all(&mut self) {
        self.close_sheet();
        while let Some(session) = self.sessions.pop() {
            let id = session.id();
            // The program ends with this turn, and the audio service retires
            // the streams of a program gone.
            drop(session.close(&mut self.client));
            self.files_let_go(id);
        }
        self.quit = true;
    }

    /// Session `id`'s files let go, and it the shared session no longer.
    fn files_let_go(&mut self, id: SessionId) {
        self.end_hostfs(id);
        let closing = &mut self.closing;
        self.undelivered.take(id, |launch| closing.launch(launch));
        if self.shared == Some(id) {
            self.shared = None;
        }
    }

    /// A press on guest slot `slot_id`, given the session whose icon it is.
    fn slot_pressed(&mut self, slot_id: u64, press: SlotPress, revision: u32) {
        let order = self.live().buttons;
        let session = tairix_riscos_app::guestbar::session_of(slot_id);
        if let Some(session) = self.session_mut(session) {
            session.slot_pressed(slot_id, (press, order), revision);
        }
    }

    /// An event the application answers itself rather than a session's
    /// window: whether `event` was one.
    fn app_event(&mut self, event: &WindowEvent) -> bool {
        if let Some(asked) = slot::asked(event, self.listed.revision) {
            self.slot_asked(asked);
            return true;
        }
        match *event {
            WindowEvent::HostedSlotPressed {
                slot_id,
                press,
                revision,
            } => {
                self.slot_pressed(slot_id, press, revision);
            }
            WindowEvent::OpenRequested => {
                if let Err(err) = self.client.ask_open_targets() {
                    app::report(
                        APP_NAME,
                        alloc::format!("what was handed over could not be asked for ({err})"),
                    );
                }
            }
            WindowEvent::DocumentsFolder { handle } => {
                if !self.documents.grant() {
                    self.closing.handle(handle);
                } else if self
                    .files
                    .submit_as(files::Job::Documents { handle }, Admit::BoundElseOwn)
                    .is_err()
                {
                    self.closing.handle(handle);
                    self.documents_refused(String::from("there was no room to take it"));
                }
            }
            WindowEvent::DocumentsFolderRefused { refusal } => {
                let why = match refusal {
                    DocumentsRefusal::NotTheirs => "it is not this application's",
                    DocumentsRefusal::NotAFolder => "it is not a folder",
                    DocumentsRefusal::Unavailable => "it is unavailable",
                };
                self.documents_refused(String::from(why));
            }
            WindowEvent::FilePicked {
                window_id,
                handle,
                writable,
            } => {
                if !self.picks.handed(window_id, handle, writable) {
                    self.closing.handle(handle);
                } else if self.client.ask_picked_name(window_id).is_err() {
                    self.pick_ended(window_id);
                }
            }
            WindowEvent::PickCancelled { window_id } => self.pick_ended(window_id),
            WindowEvent::AlertClosed { alert_id, outcome } => {
                if let Some((id, serial)) = self.error_boxes.taken(alert_id) {
                    if let Some(session) = self.session_mut(id) {
                        session.answer(serial, Some(&[error_box::answer_of(outcome)]));
                    }
                    return true;
                }
                let Some((running, chosen)) = self.offers.answered(alert_id, outcome) else {
                    return false;
                };
                if chosen {
                    self.machine_mode_accepted(running);
                } else {
                    self.closing.run(running);
                }
            }
            WindowEvent::FileOffered {
                window_id, serial, ..
            } => {
                if let Err(err) = self.client.ask_offered_file(window_id, serial) {
                    app::report(
                        APP_NAME,
                        alloc::format!("a dropped file could not be judged ({err})"),
                    );
                }
            }
            WindowEvent::CloseRequested { window_id } => {
                let Some(at) = self.status_of(window_id) else {
                    return false;
                };
                self.status_closed(at);
            }
            _ => return false,
        }
        true
    }

    /// What the user asked of the application's icon-bar slot, done.
    fn slot_asked(&mut self, asked: SlotAsked) {
        match asked {
            SlotAsked::Open => self.show_some_machine(),
            SlotAsked::Machine(place) => {
                if let Some(&id) = self.listed.sessions.get(place) {
                    self.show_status(id);
                }
            }
            SlotAsked::Quit => self.quit_all(),
        }
    }

    /// The user closed the status window of session `at`, having read what it
    /// said: what runs in it goes on, and a session with nothing running is let
    /// go.
    fn status_closed(&mut self, at: usize) {
        if self.sessions[at].spent() {
            self.let_go(at);
        } else {
            self.sessions[at].read();
            self.close_status(at);
        }
    }

    /// The session whose status window `window` is.
    fn status_of(&self, window: u64) -> Option<usize> {
        self.sessions
            .iter()
            .position(|session| session.window_id() == Some(window))
    }

    /// A machine's status window put in front of the user, who asked for the
    /// application: the shared session's, else the oldest's, the shared
    /// session started where nothing runs.
    fn show_some_machine(&mut self) {
        let running = self
            .shared
            .or_else(|| self.sessions.first().map(Session::id));
        match running.or_else(|| self.shared_session()) {
            Some(id) => self.show_status(id),
            None => {
                app::refuse(
                    &mut self.client,
                    (APP_NAME, self.endpoint),
                    None,
                    "A RISC OS machine could not be started",
                    "there was no memory for it",
                );
            }
        }
    }

    fn handle(&mut self, event: &WindowEvent, now: u64) {
        if let WindowEvent::Focus { window_id, focused } = *event {
            if focused {
                self.focused = Some(window_id);
            } else if self.focused == Some(window_id) {
                self.focused = None;
            }
        }
        let window = event.window_id();
        if let (Some(window), Some((_, sheet))) = (window, self.sheet.as_ref()) {
            if sheet.id() == window {
                self.sheet_event(event);
                return;
            }
        }
        let client = &mut self.client;
        if self
            .sessions
            .iter_mut()
            .any(|session| session.menu_event(client, event))
        {
            return;
        }
        if self.app_event(event) {
            return;
        }
        let mut needs = Vec::new();
        let mut owner = None;
        {
            let (mut around, sessions) = self.around(now);
            for session in sessions.iter_mut() {
                if session.event(&mut around, event, &mut needs) {
                    owner = Some(session.id());
                    break;
                }
            }
        }
        if let Some(id) = owner {
            for need in needs {
                self.serve_need(id, need);
            }
        }
    }

    /// What session `id` needs of the front end, done.
    fn serve_need(&mut self, id: SessionId, need: Need) {
        match need {
            Need::Relay {
                side,
                serial,
                context,
                request,
            } => self.relay(id, side, (serial, context), request),
            Need::Command(command) => self.command(id, command),
            Need::MachineMode {
                again: Again::Moved(kept),
                why,
            } => self.move_to_machine_mode(kept, &why),
            Need::MachineMode {
                again: Again::Offered(kept),
                ..
            } => self.offer_machine_mode(id, kept),
        }
    }

    /// `running`, stopped for `why` having done nothing yet, run again in
    /// machine mode unasked: remembered as what it was found to need, and the
    /// user told, by a notice once its machine starts and in that machine's
    /// window.
    fn move_to_machine_mode(&mut self, running: Running, why: &str) {
        let machine = RiscOsMachine::Archimedes;
        self.remember_machine_mode(&running, RiscOsMachineMode::Automatic(Some(machine)));
        let task = String::from(Filetype::strip_suffix(running.name()));
        let remembered = running.remembered().map(String::from);
        let Some(id) = self.run_in_machine_mode(running, machine) else {
            return;
        };
        if let Some(session) = self.session_mut(id) {
            session.aside(moved::note(&task, why));
        }
        if !self.notices.hold(id, task, remembered) {
            app::report(
                APP_NAME,
                "there was no memory to tell of a program moved to machine mode",
            );
        }
    }

    /// `notice` put to the desktop, off the window loop.
    fn notify(&mut self, notice: &NotifyRequest) {
        let job = files::Job::Notify(*notice);
        if self.files.submit_as(job, Admit::BoundElseOwn).is_err() {
            app::report(
                APP_NAME,
                "a notice could not be raised or lowered: there was no room to ask",
            );
        }
    }

    /// `running`, what a task of session `id` ran, which stopped reaching for
    /// an Archimedes's chips, offered a run in machine mode by an alert of the
    /// application's, naming the application the choice is remembered for; let
    /// go, and why said, where it cannot be asked.
    fn offer_machine_mode(&mut self, id: SessionId, running: Running) {
        let task = Filetype::strip_suffix(running.name());
        let question = machine_mode_question(task, running.remembered());
        let Some(question) = question else {
            return self.unoffered(id, running, "its question could not be made");
        };
        if !self.offers.room() {
            return self.unoffered(id, running, "there was no memory to follow it");
        }
        match self.client.open_alert(self.endpoint, None, &question) {
            Ok(alert) => {
                if let Err(running) = self.offers.asked(alert, id, running) {
                    self.unoffered(id, running, "there was no memory to follow it");
                }
            }
            Err(err) => {
                let why = alloc::format!("the desktop could not be asked ({err})");
                self.unoffered(id, running, &why);
            }
        }
    }

    /// `running`, offered from session `id`, not offered for `why`: let go,
    /// and why said on standard error and in the session's window.
    fn unoffered(&mut self, id: SessionId, running: Running, why: &str) {
        let said = alloc::format!(
            "{} could not be offered a run in machine mode: {why}.",
            Filetype::strip_suffix(running.name())
        );
        self.closing.run(running);
        app::report(APP_NAME, &said);
        if let Some(session) = self.session_mut(id) {
            session.note(said);
        }
    }

    /// Machine mode accepted for `running`: remembered, and it run there now.
    fn machine_mode_accepted(&mut self, running: Running) {
        let machine = RiscOsMachine::Archimedes;
        self.remember_machine_mode(&running, RiscOsMachineMode::On(machine));
        self.run_in_machine_mode(running, machine);
    }

    /// `machine_mode` remembered for the application whose code `running`
    /// runs, where the desktop's registry keeps it, so its next launch runs
    /// so.
    fn remember_machine_mode(&mut self, running: &Running, machine_mode: RiscOsMachineMode) {
        if let Some(key) = running.program().and_then(|app| app.key) {
            let change = RiscOsChoicesChange {
                machine_mode: Some(machine_mode),
                ..RiscOsChoicesChange::default()
            };
            if let Err(err) = self.client.remember_riscos_choices(key, change) {
                app::report(
                    APP_NAME,
                    alloc::format!("machine mode could not be remembered ({err})"),
                );
            }
        }
    }

    /// `running` run in an isolated session of its own in machine mode, on
    /// `machine`: the session, where there was memory for it.
    fn run_in_machine_mode(
        &mut self,
        running: Running,
        machine: RiscOsMachine,
    ) -> Option<SessionId> {
        tairix_log::info(
            &LogSink,
            LAUNCH_PLACED,
            "TAIRiX Bridge: a program runs in machine mode",
        );
        let modelled = match machine {
            RiscOsMachine::Archimedes => Machine::Archimedes,
        };
        let session = self.new_session(Kind::Machine(modelled));
        if let Some(id) = session {
            self.start(id, false, Some(Launch::alone(running)));
        } else {
            self.closing.run(running);
            self.unrun("there was no memory for its session");
        }
        session
    }

    fn answer(&mut self, answer: Answer) {
        match answer {
            Answer::FrameReturned { window_id } => {
                if let Some((_, sheet)) = self
                    .sheet
                    .as_mut()
                    .filter(|(_, sheet)| sheet.id() == window_id)
                {
                    if let Err(err) = sheet.present_deferred(&mut self.client) {
                        app::report(
                            APP_NAME,
                            alloc::format!("the settings could not be presented ({err})"),
                        );
                    }
                    return;
                }
                let client = &mut self.client;
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.owns(window_id))
                {
                    session.frame_returned(client, window_id);
                }
            }
            Answer::PickedName { window_id, name } => {
                let Some(Picked {
                    handle,
                    writable,
                    shared,
                }) = self.picks.named(window_id)
                else {
                    return;
                };
                let name = name.unwrap_or_default();
                self.take(Granted::file(handle, name, writable), shared);
            }
            Answer::OfferedFile(offer) => {
                let places = offer.media.is_ok() && self.status_of(offer.window_id).is_some();
                if let Err(err) =
                    self.client
                        .answer_file_offer(offer.window_id, offer.serial, places)
                {
                    app::report(
                        APP_NAME,
                        alloc::format!("a dropped file could not be answered ({err})"),
                    );
                }
            }
            Answer::OpenTarget(answer) => self.opened(answer),
            Answer::MenuText {
                owner,
                open_id,
                text,
            } => {
                let text = text.ok().flatten();
                for session in &mut self.sessions {
                    if session.menu_text(owner, open_id, text.as_deref()) {
                        break;
                    }
                }
            }
            Answer::RiscOsSeen {
                entry: Err(err), ..
            } => app::report(
                APP_NAME,
                alloc::format!("machine mode could not be remembered ({err})"),
            ),
            _ => {}
        }
    }

    fn refused(&mut self, refused: &tairix_window::Refused) {
        let window = refused.window_id;
        match refused.request {
            PostedRequest::Resize => {
                for session in &mut self.sessions {
                    session.resize_refused(window);
                }
            }
            PostedRequest::PickFile => {
                self.pick_ended(window);
                app::report(
                    APP_NAME,
                    alloc::format!("no file could be picked ({})", refused.errno),
                );
            }
            PostedRequest::DocumentsFolder => {
                let why = alloc::format!("the desktop refused it ({})", refused.errno);
                self.documents_refused(why);
            }
            PostedRequest::Create => {
                if let Some(at) = self.status_of(window) {
                    self.sessions[at].window_refused();
                    app::report(
                        APP_NAME,
                        alloc::format!(
                            "the desktop refused a machine's window ({})",
                            refused.errno
                        ),
                    );
                } else {
                    for session in &mut self.sessions {
                        if session.debugger_refused(&mut self.client, refused) {
                            return;
                        }
                        session.screen_refused(window, refused.errno);
                    }
                }
            }
            PostedRequest::OpenAlert(alert) => self.alert_refused(alert, refused.errno),
            // The press was let go before the desktop heard, which its guest is
            // told as of any other.
            PostedRequest::HostedDrag if refused.errno == Errno::PermissionDenied => {}
            PostedRequest::HostedDragDropped if refused.errno == Errno::NotFound => {}
            PostedRequest::Move(dx, dy) => {
                for session in &mut self.sessions {
                    if session.move_refused(window, refused.errno, (dx, dy)) {
                        break;
                    }
                }
            }
            PostedRequest::Restack => {
                for session in &mut self.sessions {
                    if session.restack_refused(window) {
                        break;
                    }
                }
            }
            PostedRequest::OpenMenu(open_id)
            | PostedRequest::RestateMenu(open_id)
            | PostedRequest::GiveMenuChild(open_id)
            | PostedRequest::EndMenu(open_id)
                if self.guest_menu_refused(open_id, refused.request) => {}
            PostedRequest::HostedSlot(slot_id)
                if refused.errno == Errno::NoSpace
                    && self
                        .sessions
                        .iter_mut()
                        .any(|session| session.slot_refused(slot_id)) => {}
            request => app::report(
                APP_NAME,
                alloc::format!("the desktop refused {request:?} ({})", refused.errno),
            ),
        }
    }

    /// The desktop refused `request` of chain `open_id`, where it is a
    /// session's guest menu's: whether it was.
    fn guest_menu_refused(&mut self, open_id: u64, request: PostedRequest) -> bool {
        let asked = match request {
            PostedRequest::OpenMenu(_) => MenuRefused::Open,
            PostedRequest::RestateMenu(_) => MenuRefused::Restate,
            PostedRequest::GiveMenuChild(_) => MenuRefused::Give,
            _ => MenuRefused::End,
        };
        self.sessions
            .iter_mut()
            .any(|session| session.menu_refused(open_id, asked))
    }

    /// The desktop would not show alert `alert`, refusing it with `errno`:
    /// what it offered let go at once, since no answer comes, and why said.
    fn alert_refused(&mut self, alert: u64, errno: Errno) {
        if let Some((id, serial)) = self.error_boxes.taken(alert) {
            app::report(
                APP_NAME,
                alloc::format!("the desktop would not show an error box ({errno})"),
            );
            if let Some(session) = self.session_mut(id) {
                session.answer(serial, None);
            }
            return;
        }
        let Some((id, running)) = self.offers.refused(alert) else {
            return app::report(
                APP_NAME,
                alloc::format!("the desktop refused an alert ({errno})"),
            );
        };
        let why = alloc::format!("the desktop would not ask ({errno})");
        self.unoffered(id, running, &why);
    }

    /// What the loop let go this turn closed on the file worker, so no last
    /// close waits on the window loop; here where the worker has no room.
    fn close_released(&mut self) {
        if self.closing.is_empty() {
            return;
        }
        let job = files::Job::Close(core::mem::take(&mut self.closing));
        match self.files.submit_as(job, Admit::BoundElseOwn) {
            Ok(_) => self.taking.asked(),
            Err(files::Job::Close(closing)) => closing.close(),
            Err(_) => {}
        }
    }

    /// The desktop told that everything its opens handed over was taken,
    /// where it is owed that, so its next group's grants are minted fresh; a
    /// refusal said once, the telling tried again each turn.
    fn tell_taken(&mut self) {
        if !self.taking.owed() {
            return;
        }
        if let Some(err) = self.taking.told(self.client.open_targets_taken()) {
            app::report(
                APP_NAME,
                alloc::format!("the desktop could not be told what was taken ({err})"),
            );
        }
    }

    /// The desktop's look or text changed.
    fn desktop_moved(&mut self) {
        match app::adopt_desktop(&mut self.desktop, &mut self.themes) {
            Ok(true) => {
                let looks = (self.desktop.scale(), self.themes.active());
                for session in &mut self.sessions {
                    session.relook(&mut self.client, looks);
                }
                self.ask_font();
                self.follow_screen();
            }
            Ok(false) => {}
            Err(err) => app::report(
                APP_NAME,
                alloc::format!("the desktop could not be followed ({err})"),
            ),
        }
    }

    /// Each session told of the desktop its Wimp now sees, where that changed.
    fn follow_screen(&mut self) {
        let screen = wimp_screen(&self.desktop, self.themes.active());
        if screen == self.screen {
            return;
        }
        self.screen = screen;
        for session in &mut self.sessions {
            session.desktop_screen(&mut self.client, screen);
        }
    }

    /// The machine's memory pressure moved.
    fn pressure_moved(&mut self) {
        let band = tairix_rt::pressure::gauge().band();
        for session in &mut self.sessions {
            session.pressure(band);
        }
    }

    /// The pipes and speakers that fired served.
    fn serve_tokens(&mut self, tokens: &[u64]) {
        for session in &mut self.sessions {
            let ours = session_tokens(session.id());
            let fired_read = tokens.contains(&ours.read);
            let fired_write = tokens.contains(&ours.write);
            if fired_read || fired_write {
                session.fired(fired_read, fired_write);
            }
            if tokens.contains(&ours.sound) {
                session.speaker_woke();
            }
        }
    }

    /// What there is to tell told, everything owed painted, and the wait-set
    /// kept in step.
    fn settle(&mut self, now: u64) {
        self.tell_problems();
        self.list_machines();
        {
            let (mut around, sessions) = self.around(now);
            // Room any session's withdrawal made on the desktop's bar is
            // every session's, so each tries the slots it was refused again.
            let mut freed = false;
            for session in sessions.iter_mut() {
                freed |= session.take_freed();
            }
            if freed {
                for session in sessions.iter_mut() {
                    session.room_came();
                }
            }
            for session in sessions.iter_mut() {
                session.tick(now);
                session.paint(&mut around);
                session.sync();
            }
        }
        if let Some((_, sheet)) = self.sheet.as_mut() {
            let looks = (self.desktop.scale(), self.themes.active());
            if let Err(err) = sheet.present(&mut self.client, looks) {
                app::report(
                    APP_NAME,
                    alloc::format!("the settings could not be presented ({err})"),
                );
            }
        }
    }

    fn due(&self) -> Option<u64> {
        self.sessions.iter().filter_map(Session::due).min()
    }
}

/// The workers a run starts before its first window.
struct Workers {
    files: Arc<FileWorker>,
    fonts: Arc<FontWorker>,
    audio: Arc<AudioWorker<SessionId>>,
    reaper: Arc<WaitSetReaper>,
}

/// The file, font and audio workers, started with their wakes watched on
/// `set`; none where there is no memory for one.
fn start_workers(set: u64) -> Option<Workers> {
    let reaper = Arc::new(WaitSetReaper::new(set, REAPED_TOKEN));
    let files = FileWorker::queued(
        files::serve,
        files::Held::new(Arc::clone(&reaper)),
        WorkerWake::create(),
        files::JOBS,
    );
    let files = Arc::new(files.ok()?);
    app::start_worker(APP_NAME, &files, set, FILES_TOKEN, "files");
    let fonts = FontWorker::queued(fonts::serve, Vec::new(), WorkerWake::create(), fonts::JOBS);
    let fonts = Arc::new(fonts.ok()?);
    app::start_worker(APP_NAME, &fonts, set, FONTS_TOKEN, "fonts");
    let audio = Arc::new(audio::audio_worker::<SessionId>(WorkerWake::create()).ok()?);
    app::start_worker(APP_NAME, &audio, set, AUDIO_TOKEN, "audio");
    Some(Workers {
        files,
        fonts,
        audio,
        reaper,
    })
}

/// The desktop and the workers brought up, and the loop run until the user
/// quits the application.
pub fn run() -> i32 {
    let mut client = WindowClient::new(app::RtWindowTransport);
    let (desktop, themes) = match app::bring_up_desktop(&mut client) {
        Ok(brought) => brought,
        Err(err) => return app::fail(APP_NAME, err.code(), err),
    };
    let binding = match app::bind_event_mailbox() {
        Ok(binding) => binding,
        Err(err) => return app::fail(APP_NAME, err.code(), err),
    };
    let (endpoint, set) = (binding.endpoint(), binding.set());
    let Some(Workers {
        files,
        fonts,
        audio,
        reaper,
    }) = start_workers(set)
    else {
        return app::fail(APP_NAME, app::EXIT_NO_WINDOW, "no memory for the workers");
    };
    // Read here, before any window: no frame is owed anyone yet.
    let (settings, refusals) =
        tairix_appdata::loaded::<Settings>(&Store::open_without_defaults(&mut RtHost));
    let writer = Arc::new(tairix_appdata::publish_worker::<Settings>(Opening::Bare));
    app::start_worker(APP_NAME, &writer, set, SETTINGS_TOKEN, "settings");
    let _guards = (
        WorkerGuard::new(&files),
        WorkerGuard::new(&fonts),
        WorkerGuard::new(&writer),
        WorkerGuard::new(&audio),
    );
    let Some(server) = client.session() else {
        return app::fail(
            APP_NAME,
            app::EXIT_CHANNEL_LOST,
            "the desktop named no session",
        );
    };
    let screen = wimp_screen(&desktop, themes.active());
    let mut app = App {
        client,
        desktop,
        themes,
        endpoint,
        set,
        files,
        fonts,
        writer,
        audio,
        settings: Publication::new(settings),
        refusals,
        sessions: Vec::new(),
        hostfs: OrderedMap::new(),
        undelivered: Kept::default(),
        next_id: 0,
        shared: None,
        listed: Listed::default(),
        relist: false,
        documents: Documents::Asking,
        unplaced: Vec::new(),
        opening: Gathering::default(),
        taking: Taking::default(),
        zone: None,
        font: DesktopFont::SHIPPED,
        screen,
        sheet: None,
        picks: Picks::default(),
        offers: Offers::default(),
        notices: Notices::default(),
        error_boxes: error_box::Shown::default(),
        focused: None,
        closing: Closing::default(),
        quit: false,
    };
    app.begin(server);
    let due = core::cell::Cell::new(None);
    let woke = RefCell::new(Woke::default());
    let (files, fonts, writer, audio) = (
        Arc::clone(&app.files),
        Arc::clone(&app.fonts),
        Arc::clone(&app.writer),
        Arc::clone(&app.audio),
    );
    let source = RtEventSource {
        mailbox: EventMailbox::new(endpoint, server),
        set,
        files: &files,
        fonts: &fonts,
        writer: &writer,
        audio: &audio,
        reaper: &reaper,
        due: &due,
        woke: &woke,
    };
    let code = serve(&mut app, WindowEvents::new(source), (&due, &woke));
    see_out_published(&*app.writer, &mut app.settings, &mut app.refusals);
    code
}

fn serve(
    app: &mut App,
    mut events: WindowEvents<RtEventSource<'_>>,
    (due, woke): (&core::cell::Cell<Option<u64>>, &RefCell<Woke>),
) -> i32 {
    let mut waited = Ok(None);
    loop {
        let now = tairix_rt::clock_get();
        let fired = core::mem::take(&mut *woke.borrow_mut());
        app.drain_fired(&fired.tokens);
        app.collect();
        app.serve_tokens(&fired.tokens);
        if fired.desktop {
            app.desktop_moved();
        }
        if fired.pressure {
            app.pressure_moved();
        }
        loop {
            match waited {
                Ok(Some(event)) => app.handle(&event, now),
                Ok(None) => break,
                Err(EventError::Undecodable(_)) => {}
                Err(EventError::Refused(refused)) => app.refused(&refused),
                Err(EventError::Mailbox(err)) => {
                    return app::fail(
                        APP_NAME,
                        app::EXIT_CHANNEL_LOST,
                        alloc::format!("the desktop went away ({err})"),
                    );
                }
            }
            waited = events.try_wait(&mut app.client);
        }
        while let Some(answer) = app.client.take_answer() {
            app.answer(answer);
        }
        app.pump(now);
        if app.quit {
            return 0;
        }
        app.close_released();
        app.tell_taken();
        app.settle(now);
        due.set(app.due());
        waited = events.wait(&mut app.client);
    }
}
