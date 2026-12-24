//! The file worker: each session's worker started, the documents folder, the
//! zone store and each launch handed over redeemed, what the window loop lets
//! go closed, and the desktop's notices raised and lowered. Each waits on the
//! filesystem, another service or a spawn, so none runs on the window loop. A
//! session's HostFS is served on a worker of its own (`hostfs`).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::num::{NonZeroU32, NonZeroUsize};

use tairix_abi::fs::RISCOS_BOOT_FILE;
use tairix_abi::notify_ipc::{NotifyRequest, NOTIFY_ENDPOINT};
use tairix_abi::origin::ProcId;
use tairix_abi::reply::{decode_status_reply, STATUS_REPLY_LEN};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::{
    RiscOsChoices, RiscOsMachine, RiscOsMachineMode, RiscOsProfile, RiscOsRole,
    WINDOW_MAX_OPEN_TARGETS,
};
use tairix_abi::zone::ZoneName;
use tairix_abi::{Errno, FileId, LimitKind, RLIMIT_INFINITY, SPAWN_SELF};
use tairix_collections::shared::try_box;
use tairix_fscopy::tree::{self, Kind};
use tairix_riscos_app::begin;
use tairix_riscos_app::kept::SessionId;
use tairix_riscos_app::launch::{self, Line, Rooted, Runs};
use tairix_riscos_app::launches::Rerun;
use tairix_riscos_app::memory::{Plan, Unplanned};
use tairix_riscos_app::opening::{self, Granted, GrantedApp, GrantedRun};
use tairix_riscos_app::provenance::Volume;
use tairix_riscos_filing::boot::RESOURCES;
use tairix_riscos_filing::hostfs::protocol::{Refusal, ROOTS_MOST};
use tairix_riscos_filing::hostfs::server::{find, Adding, Given, Server, Unrooted, ENTRIES_BOUND};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_session::protocol::{Platform, ZONE_STORE_MOST};
use tairix_riscos_session::ring::RING_BYTES;
use tairix_rt::work::Worker;
use tairix_rt::{Dir, File};
use tairix_sandbox::rt::{draw_seed, RtSessionChannel, WaitSetReaper};
use tairix_sandbox::session::SessionTransport;
use tairix_sandbox::WorkerMemory;
use tairix_util::defer::JobQueue;

use crate::hostfs::{self, HostFsWorker};

/// The file worker.
pub type FileWorker = Worker<Held, Job, Done, JobQueue<Job, Done>>;

/// The jobs waiting at once before one is given a room of its own: a start
/// and a launch taken for each of a few sessions, beside the grants. A room
/// is made rather than a job refused, since each answers a session's start, a
/// guest's parked call or the user's action, whose number bounds them.
pub const JOBS: usize = 8;

/// The name the user's own disc has: the documents folder's.
const OWN_DISC: &str = "RISC OS";

/// The most of the documents folder's boot resources an isolated session is
/// handed: the roots a session holds less `Transfer` and the most one launch
/// adds.
const BOOT_RESOURCES_MOST: usize = ROOTS_MOST - 1 - WINDOW_MAX_OPEN_TARGETS;

/// What the worker keeps between jobs.
pub struct Held {
    /// The documents folder, until the shared session takes it.
    documents: Option<Dir>,
    /// Its boot application's resources, kept for each isolated session.
    resources: Option<Dir>,
    /// The zone store, once read and found sound.
    zone: Option<Arc<Vec<u8>>>,
    /// What a session's worker still running at its end is reaped by.
    reaper: Arc<WaitSetReaper>,
}

impl Held {
    /// Nothing held yet, each session's worker reaped by `reaper`.
    pub const fn new(reaper: Arc<WaitSetReaper>) -> Self {
        Self {
            documents: None,
            resources: None,
            zone: None,
            reaper,
        }
    }
}

/// A file handed over to run, and the volume it is on.
pub struct Handed {
    /// The file.
    pub file: File,
    /// Its TAIRiX name, whose suffix types it.
    pub name: String,
    /// The session may write it.
    pub writable: bool,
    /// Its volume.
    pub volume: Volume,
}

impl Handed {
    /// A second handle on it, kept to run it again: none where the process
    /// may hold no more descriptors, or there was no memory for its name.
    fn again(&self) -> Option<Self> {
        Some(Self {
            file: self.file.duplicate().ok()?,
            name: tairix_util::fallible::concatenated(&[&self.name])?,
            writable: self.writable,
            volume: self.volume,
        })
    }
}

/// A RISC OS application folder handed over, taken.
pub struct HandedApp {
    /// The folder.
    pub dir: Dir,
    /// Its name.
    pub name: String,
    /// It may be written beneath.
    pub writable: bool,
    /// What it is to its launch.
    pub role: RiscOsRole,
    /// The registry's key for it.
    pub key: Option<NonZeroU32>,
    /// What the user chose for it.
    pub choices: RiscOsChoices,
    /// The node it is, which a session holds it as a disc by, and its volume.
    pub node: FileId,
    /// It holds a `!Boot`.
    pub boots: bool,
}

impl HandedApp {
    /// As [`Handed::again`].
    fn again(&self) -> Option<Self> {
        Some(Self {
            dir: self.dir.duplicate().ok()?,
            name: tairix_util::fallible::concatenated(&[&self.name])?,
            ..*self
        })
    }
}

/// What a launch runs last.
pub enum Running {
    /// A file, run by `*Run` after what its claimant's `!Boot` set, or in
    /// machine mode by its claimant's `!Run`.
    File {
        /// The file.
        file: Handed,
        /// The application claiming it, where one does.
        claimant: Option<HandedApp>,
    },
    /// An application, by its `!Run`.
    Application(HandedApp),
}

impl Running {
    /// A file run with no claimant.
    const fn file(file: Handed) -> Self {
        Self::File {
            file,
            claimant: None,
        }
    }

    /// The application whose code runs it: its own, or a document's
    /// claimant.
    pub const fn program(&self) -> Option<&HandedApp> {
        match self {
            Self::Application(app)
            | Self::File {
                claimant: Some(app),
                ..
            } => Some(app),
            Self::File { claimant: None, .. } => None,
        }
    }

    /// The name of the application a choice made for it is remembered for:
    /// the one whose code runs it, where the desktop's registry keeps it.
    pub fn remembered(&self) -> Option<&str> {
        self.program()
            .filter(|app| app.key.is_some())
            .map(|app| app.name.as_str())
    }

    /// The volume of each folder and file whose code it runs.
    fn volumes(&self) -> impl Iterator<Item = Volume> + '_ {
        let file = match self {
            Self::File { file, .. } => Some(file.volume),
            Self::Application(_) => None,
        };
        file.into_iter()
            .chain(self.program().map(|app| app.node.volume))
    }

    /// Its name.
    pub fn name(&self) -> &str {
        match self {
            Self::File { file, .. } => &file.name,
            Self::Application(app) => &app.name,
        }
    }

    /// As [`Handed::again`], a document's claimant with it.
    fn again(&self) -> Option<Self> {
        Some(match self {
            Self::File { file, claimant } => Self::File {
                file: file.again()?,
                claimant: match claimant {
                    Some(app) => Some(app.again()?),
                    None => None,
                },
            },
            Self::Application(app) => Self::Application(app.again()?),
        })
    }
}

impl Rerun for Running {
    fn kept_out(&self) -> bool {
        self.program()
            .is_some_and(|app| app.choices.machine_mode == RiscOsMachineMode::Off)
    }
}

/// A launch: the applications it boots first, then what it runs.
pub struct Launch {
    /// Booted first, in order.
    pub booted: Vec<HandedApp>,
    /// Run last.
    pub runs: Running,
}

impl Launch {
    /// A launch of `runs` alone.
    pub const fn alone(runs: Running) -> Self {
        Self {
            booted: Vec::new(),
            runs,
        }
    }

    /// The volume of each folder and file whose code it runs.
    pub fn volumes(&self) -> impl Iterator<Item = Volume> + '_ {
        self.booted
            .iter()
            .map(|app| app.node.volume)
            .chain(self.runs.volumes())
    }

    /// The machine the user chose to run what it runs on: its application's
    /// choice, or its document's claimant's.
    pub fn machine(&self) -> Option<RiscOsMachine> {
        self.runs
            .program()
            .and_then(|app| app.choices.machine_mode.machine())
    }

    /// The profile the user chose for what it runs, its application's or its
    /// document's claimant's: none for what each program declares.
    fn profile(&self) -> Option<Bits> {
        launch::profile_of(
            self.runs
                .program()
                .map_or_else(RiscOsProfile::default, |app| app.choices.profile),
        )
    }
}

/// The delegation `handle`, redeemed and closed here on the file worker, so it
/// is not left pending.
fn release(handle: u64) {
    drop(File::from_delegation(handle));
}

/// A launch delivered: the lines that run it, and a second handle on what it
/// runs where one could be had, kept until its task ends.
pub struct Delivered {
    /// The lines, the last of them what it runs.
    pub lines: Vec<Line>,
    /// What it runs, again.
    pub kept: Option<Running>,
}

/// What the window loop let go, for the file worker to close, so no last
/// close of a descriptor waits on the loop.
#[derive(Default)]
pub struct Closing {
    handles: Vec<File>,
    runs: Vec<Running>,
    apps: Vec<HandedApp>,
    starts: Vec<Started>,
}

impl Closing {
    /// The delegation `handle` let go: redeemed at once, as the desktop may
    /// grant the same right again while it is pending and be handed this
    /// handle back for it; closed here where there is no room to hold it.
    pub fn handle(&mut self, handle: u64) {
        let Ok(file) = File::from_delegation(handle) else {
            return;
        };
        if self.handles.try_reserve(1).is_ok() {
            self.handles.push(file);
        }
    }

    /// `running`, a copy kept to run again, to be closed: here where there is
    /// no room to hold it.
    pub fn run(&mut self, running: Running) {
        if self.runs.try_reserve(1).is_ok() {
            self.runs.push(running);
        }
    }

    /// `app`, a folder booted no more, to be closed: here where there is no
    /// room to hold it.
    pub fn app(&mut self, app: HandedApp) {
        if self.apps.try_reserve(1).is_ok() {
            self.apps.push(app);
        }
    }

    /// `launch`, run no more, to be closed.
    pub fn launch(&mut self, launch: Launch) {
        for app in launch.booted {
            self.app(app);
        }
        self.run(launch.runs);
    }

    /// What `delivered` kept to run again, to be closed: its session has gone
    /// or never started.
    pub fn delivered(&mut self, delivered: Option<Delivered>) {
        if let Some(kept) = delivered.and_then(|delivered| delivered.kept) {
            self.run(kept);
        }
    }

    /// `started`, a session's start gone no further, to be let go: here where
    /// there is no room to hold it.
    pub fn start(&mut self, started: Started) {
        if self.starts.try_reserve(1).is_ok() {
            self.starts.push(started);
        } else {
            started.let_go();
        }
    }

    /// Whether it holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
            && self.runs.is_empty()
            && self.apps.is_empty()
            && self.starts.is_empty()
    }

    /// Everything it holds closed, and each start's worker ended.
    pub fn close(self) {
        for started in self.starts {
            started.let_go();
        }
    }
}

/// A session to start.
pub struct Start {
    /// Which.
    pub session: SessionId,
    /// It is the shared session, the documents folder its own disc.
    pub own: bool,
    /// It is an isolated session, handed the documents folder's boot
    /// resources read-only in the folder's place.
    pub isolated: bool,
    /// The machine it models in machine mode.
    pub machine: Option<Machine>,
    /// Its first launch.
    pub launch: Option<Launch>,
    /// The setting's memory ceiling.
    pub setting: Option<u64>,
    /// The zone the desktop's clocks read.
    pub zone: Option<ZoneName>,
}

/// A job.
pub enum Job {
    /// The documents folder granted as `handle`.
    Documents {
        /// Its delegation.
        handle: u64,
    },
    /// The zone store granted as `handle` by `grantor`.
    Zone {
        /// Its delegation.
        handle: u64,
        /// The desktop session that granted it.
        grantor: ProcId,
    },
    /// A session started.
    Start(Start),
    /// A launch granted, taken: the job holds it until it is done.
    Take {
        /// The launch.
        granted: Option<Granted>,
        /// The session was asked for by the window's own command.
        shared: bool,
    },
    /// The file this process was started with, looked at for its volume: the
    /// job holds it until it is done.
    Look {
        /// The file.
        file: Option<File>,
        /// Its name.
        name: String,
        /// It may be written.
        writable: bool,
    },
    /// What the window loop let go, closed here.
    Close(Closing),
    /// A notice of the desktop's raised or lowered.
    Notify(NotifyRequest),
}

/// A started session.
pub struct Started {
    /// Its memory.
    pub plan: Plan,
    /// What it is.
    pub platform: Platform,
    /// Its worker's channel.
    pub channel: RtSessionChannel,
    /// Its first launch, where it was handed one.
    pub delivered: Option<Delivered>,
    /// Why it was not handed all the documents folder's boot resources,
    /// where it was not.
    pub unbooted: Option<String>,
    /// The zone it starts in, where the store holds it.
    pub zone: Option<String>,
    /// Its HostFS's worker, holding its server, yet to be started.
    pub hostfs: Arc<HostFsWorker>,
    /// The key its caches hash under, drawn here: its sandboxed worker can
    /// draw no random bytes.
    pub cache_key: tairix_hash::HashSeed,
}

impl Started {
    /// It let go before its worker was begun: the worker ended and reaped,
    /// and what it was handed closed.
    fn let_go(self) {
        let _ = self.channel.dispose();
    }
}

/// What a job came to.
pub enum Done {
    /// The documents folder's volume, or why it could not be taken.
    Documents(Result<Volume, String>),
    /// The zone store's bytes, read and found sound, or why not.
    Zone(Result<Arc<Vec<u8>>, String>),
    /// `session` started, or why not.
    Started {
        /// Which.
        session: SessionId,
        /// Its start.
        started: Result<Started, String>,
    },
    /// A launch taken, or why not.
    Taken {
        /// The launch.
        taken: Result<Launch, String>,
        /// The session was asked for by the window's own command.
        shared: bool,
    },
    /// What the window loop let go is closed.
    Closed,
    /// A notice was raised, or lowered, or why not.
    Notified {
        /// It was to be raised.
        raised: bool,
        /// The desktop's answer.
        answer: Result<(), Errno>,
    },
}

/// One job done.
pub fn serve(held: &mut Held, job: &mut Job) -> Done {
    match job {
        Job::Documents { handle } => Done::Documents(documents(held, *handle)),
        Job::Zone { handle, grantor } => {
            let store = zone(*handle, *grantor).map(Arc::new);
            held.zone = store.as_ref().ok().map(Arc::clone);
            Done::Zone(store)
        }
        Job::Start(start) => Done::Started {
            session: start.session,
            started: started(held, start),
        },
        Job::Take { granted, shared } => Done::Taken {
            taken: granted
                .take()
                .ok_or_else(|| String::from(NOTHING))
                .and_then(take_launch),
            shared: *shared,
        },
        Job::Look {
            file,
            name,
            writable,
        } => Done::Taken {
            taken: file
                .take()
                .ok_or_else(|| String::from(NOTHING))
                .and_then(|file| looked_at_file(file, core::mem::take(name), *writable))
                .map(|handed| Launch::alone(Running::file(handed))),
            shared: false,
        },
        Job::Close(closing) => {
            core::mem::take(closing).close();
            Done::Closed
        }
        Job::Notify(request) => Done::Notified {
            raised: matches!(request, NotifyRequest::Raise { .. }),
            answer: notified(request),
        },
    }
}

/// How long the desktop may take over a notice: it answers in its next turn,
/// so only one that stopped answering runs into it.
const NOTICE_WAIT_NS: u64 = 5 * NANOS_PER_SEC_U64;

/// `request` put to the desktop.
fn notified(request: &NotifyRequest) -> Result<(), Errno> {
    let mut reply = [0; STATUS_REPLY_LEN];
    let len = tairix_rt::call_within(
        NOTIFY_ENDPOINT,
        &request.to_le_bytes(),
        &mut reply,
        NOTICE_WAIT_NS,
    )?;
    decode_status_reply(reply.get(..len).ok_or(Errno::LengthOutOfRange)?)
}

/// Why a job held nothing to take.
const NOTHING: &str = "nothing was handed over";

/// `launch` delivered by `server`: each application it boots, the one it
/// runs and a document's claimant a disc of the session's, a file it runs on
/// `Transfer`, what it runs kept again where `keep`; the lines that run it,
/// as a `machine` runs them. A launch that fails leaves the session holding
/// nothing it added.
pub fn deliver(
    server: &mut Server<Dir>,
    launch: Launch,
    keep: bool,
    machine: bool,
) -> Result<Delivered, String> {
    let kept = keep.then(|| launch.runs.again()).flatten();
    let profile = launch.profile();
    let mut adding = server.adding();
    let mut booted = Vec::new();
    if !tairix_util::fallible::reserve(&mut booted, launch.booted.len()) {
        return Err(String::from(NO_MEMORY));
    }
    for app in launch.booted {
        booted.push(root(&mut adding, app)?);
    }
    let lines = match launch.runs {
        Running::Application(app) => {
            let rooted = root(&mut adding, app)?;
            launch::lines(&booted, Runs::Application(&rooted), machine, profile)
        }
        Running::File { file, claimant } => {
            let claimant = claimant.map(|app| root(&mut adding, app)).transpose()?;
            let mut name = Vec::new();
            adding
                .deliver(&file.name, file.file, file.writable, &mut name)
                .map_err(unheld)?;
            let runs = Runs::File {
                name: &name,
                claimant: claimant.as_ref(),
            };
            launch::lines(&booted, runs, machine, profile)
        }
    };
    let lines = lines.ok_or_else(|| String::from(NO_MEMORY))?;
    adding.commit();
    Ok(Delivered { lines, kept })
}

/// `app` held as a disc of the session's.
fn root(adding: &mut Adding<'_, Dir>, app: HandedApp) -> Result<Rooted, String> {
    let given = Given {
        dir: app.dir,
        name: app.name,
        writable: app.writable,
    };
    let placed = adding.add_root(given, app.node).map_err(unrooted)?;
    Ok(Rooted {
        disc: placed.disc,
        leaf: placed.leaf,
        boots: app.boots,
    })
}

fn unrooted(unrooted: Unrooted) -> String {
    String::from(match unrooted {
        Unrooted::Full => "the session holds as many folders as it can",
        Unrooted::NoMemory => NO_MEMORY,
        Unrooted::Unnamed => "its name cannot be spelt in RISC OS",
    })
}

fn unheld(refusal: Refusal) -> String {
    format!("it could not be handed over ({refusal:?})")
}

/// Why a launch could not be handed over for want of memory.
const NO_MEMORY: &str = "there was no memory to hand it over";

/// Why a session could not start for want of secure random bytes.
const NO_RANDOM: &str = "no secure random bytes could be had";

/// Why a session could not start for want of memory for its files.
pub const UNKEPT_FILES: &str = "there was no memory to keep its files";

fn untaken(err: i64) -> String {
    format!("it could not be taken ({})", Errno::from_syscall(err))
}

fn unlooked(err: i64) -> String {
    format!("it could not be looked at ({})", Errno::from_syscall(err))
}

/// A file's volume.
fn volume(file: &File) -> Result<Volume, String> {
    file.stat().map(|stat| stat.id.volume).map_err(unlooked)
}

fn documents(held: &mut Held, handle: u64) -> Result<Volume, String> {
    let dir = Dir::from_delegation(handle).map_err(untaken)?;
    let volume = volume(dir.as_file())?;
    held.resources = resources_of(&dir);
    held.documents = Some(dir);
    Ok(volume)
}

/// The documents folder's `!Boot.Resources`, each name found as HostFS finds
/// it; none where it holds none.
fn resources_of(documents: &Dir) -> Option<Dir> {
    let boot = find(documents, RISCOS_BOOT_FILE.as_bytes()).ok()??;
    let boot = documents.open_dir(boot.as_bytes()).ok()?;
    let resources = find(&boot, RESOURCES).ok()??;
    boot.open_dir(resources.as_bytes()).ok()
}

fn zone(handle: u64, grantor: ProcId) -> Result<Vec<u8>, String> {
    let file = File::from_delegation_by(handle, grantor).map_err(untaken)?;
    let bytes = tairix_rt::read_fd_to_end(file.fd(), ZONE_STORE_MOST)
        .map_err(|err| format!("it could not be read ({})", Errno::from_syscall(err)))?;
    begin::fit(&bytes).map_err(|unfit| format!("{unfit}"))?;
    Ok(bytes)
}

/// `granted` taken whole: every folder and file redeemed, a document's
/// claimant held with it, or none kept and every delegation let go.
fn take_launch(granted: Granted) -> Result<Launch, String> {
    let (mut booted, runs) = granted.redeem(
        take_application,
        |runs| match runs {
            GrantedRun::File {
                handle,
                name,
                writable,
            } => {
                let file = File::from_delegation(handle).map_err(untaken)?;
                looked_at_file(file, name, writable).map(Running::file)
            }
            GrantedRun::Application(app) => take_application(app).map(Running::Application),
        },
        release,
        || String::from(NO_MEMORY),
    )?;
    let runs = match runs {
        Running::File {
            file,
            claimant: None,
        } => Running::File {
            file,
            claimant: opening::claimant(&mut booted, |app| app.role),
        },
        runs => runs,
    };
    Ok(Launch { booted, runs })
}

fn looked_at_file(file: File, name: String, writable: bool) -> Result<Handed, String> {
    let volume = volume(&file)?;
    Ok(Handed {
        file,
        name,
        writable,
        volume,
    })
}

fn take_application(app: GrantedApp) -> Result<HandedApp, String> {
    let dir = Dir::from_delegation(app.handle).map_err(untaken)?;
    let (node, boots) = looked_at_folder(&dir)?;
    Ok(HandedApp {
        dir,
        name: app.name,
        writable: app.writable,
        role: app.role,
        key: app.key,
        choices: app.choices,
        node,
        boots,
    })
}

/// An application folder's node, and whether it holds a `!Boot` as HostFS
/// finds one: a name it cannot be sure of counts, so the line running it says
/// why it could not.
fn looked_at_folder(dir: &Dir) -> Result<(FileId, bool), String> {
    let node = dir.as_file().stat().map_err(unlooked)?.id;
    let boots = !matches!(find(dir, RISCOS_BOOT_FILE.as_bytes()), Ok(None));
    Ok((node, boots))
}

/// Each application in `resources`, the documents folder's boot resources,
/// held read-only in the order HostFS lists them: what an isolated session
/// is handed in the folder's place; and why any was left out, where one was.
fn boot_resources(resources: &Dir) -> (Vec<HandedApp>, Option<String>) {
    let mut entries = match tree::Dir::entries(resources, ENTRIES_BOUND) {
        Ok(entries) => entries,
        Err(err) => {
            return (
                Vec::new(),
                Some(format!("they could not be listed ({err})")),
            )
        }
    };
    entries.retain(|entry| entry.kind == Kind::Directory);
    let Some((chosen, beyond)) =
        launch::boot_resources(entries, |entry| entry.name.as_str(), BOOT_RESOURCES_MOST)
    else {
        return (Vec::new(), Some(String::from(NO_MEMORY)));
    };
    let mut apps = Vec::new();
    if !tairix_util::fallible::reserve(&mut apps, chosen.len()) {
        return (Vec::new(), Some(String::from(NO_MEMORY)));
    }
    let (mut unheld, mut failed) = (0, None);
    for entry in chosen {
        let held = resources
            .open_dir(entry.name.as_bytes())
            .map_err(untaken)
            .and_then(|dir| looked_at_folder(&dir).map(|looked| (dir, looked)));
        match held {
            Ok((dir, (node, boots))) => apps.push(HandedApp {
                dir,
                name: entry.name,
                writable: false,
                role: RiscOsRole::Resource,
                key: None,
                choices: RiscOsChoices::default(),
                node,
                boots,
            }),
            Err(why) => {
                unheld += 1;
                if failed.is_none() {
                    failed = Some((entry.name, why));
                }
            }
        }
    }
    let first = failed
        .as_ref()
        .map(|(name, why)| (name.as_str(), why.as_str()));
    (apps, launch::left_out(beyond + unheld, first))
}

/// The machine's usable RAM and the user's address-space limit, where known.
fn bounds() -> (Option<u64>, Option<u64>) {
    let usable = tairix_procinfo::memory_total_bytes(&tairix_procinfo::IpcTransport).ok();
    let limit = tairix_rt::rlimit_get(LimitKind::AddressSpaceBytes)
        .ok()
        .map(|limit| limit.soft)
        .filter(|&soft| soft != RLIMIT_INFINITY);
    (usable, limit)
}

fn started(held: &mut Held, start: &mut Start) -> Result<Started, String> {
    let mut launch = start.launch.take();
    let platform = launch::platform(
        start.machine,
        start.isolated,
        launch.as_ref().and_then(Launch::profile),
    );
    let (usable, limit) = bounds();
    let plan = match platform.machine() {
        Some(machine) => Plan::machine(machine, usable, limit, start.setting),
        None => Plan::of(platform.layout(), usable, limit, start.setting),
    };
    let plan = plan.map_err(|unplanned| {
        String::from(match unplanned {
            Unplanned::Unbounded => "the machine's memory could not be read",
            Unplanned::TooSmall => "there is too little memory for a RISC OS session",
        })
    })?;
    let store = held.zone.as_deref().map(Vec::as_slice);
    let zone = begin::zone(store, start.zone.as_ref().map(ZoneName::as_str))
        .map(|zoned| String::from(zoned.name));
    let own = if start.own {
        let dir = held
            .documents
            .take()
            .ok_or_else(|| String::from("the documents folder was not granted"))?;
        Some(Given {
            dir,
            name: String::from(OWN_DISC),
            writable: true,
        })
    } else {
        None
    };
    let mut unbooted = None;
    if let (true, Some(launch), Some(resources)) =
        (start.isolated, launch.as_mut(), held.resources.as_ref())
    {
        let (mut booted, said) = boot_resources(resources);
        unbooted = said;
        if tairix_util::fallible::reserve(&mut booted, launch.booted.len()) {
            booted.append(&mut launch.booted);
            launch.booted = booted;
        } else {
            unbooted = Some(String::from(NO_MEMORY));
        }
    }
    let mut seed = [0; 16];
    tairix_rt::random_fill(&mut seed).map_err(|_| String::from(NO_RANDOM))?;
    let cache_key = draw_seed().ok_or_else(|| String::from(NO_RANDOM))?;
    let epoch = u32::try_from(start.session).unwrap_or(u32::MAX);
    let mut server = Server::new(own, Vec::new(), seed, epoch);
    // Machine mode is the last place a program is run, so nothing is kept to
    // run it again.
    let machine = start.machine.is_some();
    let delivered = match launch {
        Some(launch) => Some(deliver(&mut server, launch, !machine, machine)?),
        None => None,
    };
    let share = NonZeroUsize::new(RING_BYTES as usize);
    let memory = WorkerMemory::Machine {
        bytes: plan.worker_bytes,
    };
    let server = try_box(server).map_err(|_| String::from(UNKEPT_FILES))?;
    let hostfs = hostfs::worker(server)
        .and_then(|worker| tairix_collections::shared::try_arc(worker).ok())
        .ok_or_else(|| String::from(UNKEPT_FILES))?;
    let channel = RtSessionChannel::launch(SPAWN_SELF, memory, share)
        .map_err(|err| format!("its worker could not be started ({err})"))?
        .reaped_by(Arc::<WaitSetReaper>::clone(&held.reaper));
    Ok(Started {
        plan,
        platform,
        channel,
        delivered,
        unbooted,
        zone,
        hostfs,
        cache_key,
    })
}
