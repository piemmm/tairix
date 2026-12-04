//! The file worker: each session's worker started, the documents folder, the
//! zone store and each launch handed over redeemed. Each waits on the
//! filesystem, the sysinfo service or a spawn, so none runs on the window
//! loop. A session's HostFS is served on a worker of its own (`hostfs`).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::num::{NonZeroU32, NonZeroUsize};

use tairix_abi::fs::RISCOS_BOOT_FILE;
use tairix_abi::origin::ProcId;
use tairix_abi::window_ipc::{
    RiscOsChoices, RiscOsMachine, RiscOsProfile, RiscOsRole, WINDOW_MAX_OPEN_TARGETS,
};
use tairix_abi::zone::ZoneName;
use tairix_abi::{Errno, FileId, LimitKind, RLIMIT_INFINITY, SPAWN_SELF};
use tairix_collections::shared::try_box;
use tairix_fscopy::tree::{self, Kind};
use tairix_riscos_app::begin;
use tairix_riscos_app::kept::SessionId;
use tairix_riscos_app::launch::{self, Line, Rooted, Runs};
use tairix_riscos_app::memory::{Plan, Unplanned};
use tairix_riscos_app::provenance::Volume;
use tairix_riscos_filing::hostfs::protocol::{Refusal, ROOTS_MOST};
use tairix_riscos_filing::hostfs::server::{Adding, Given, Server, ENTRIES_BOUND};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_session::protocol::{Platform, ZONE_STORE_MOST};
use tairix_riscos_session::ring::RING_BYTES;
use tairix_rt::work::Worker;
use tairix_rt::{Dir, File};
use tairix_sandbox::rt::RtSessionChannel;
use tairix_sandbox::WorkerMemory;
use tairix_util::defer::JobQueue;

/// The file worker.
pub type FileWorker = Worker<Held, Job, Done, JobQueue<Job, Done>>;

/// The jobs waiting at once before one is given a room of its own: a start
/// and a launch taken for each of a few sessions, beside the grants. A room
/// is made rather than a job refused, since each answers a session's start, a
/// guest's parked call or the user's action, whose number bounds them.
pub const JOBS: usize = 8;

/// The name the user's own disc has: the documents folder's.
const OWN_DISC: &str = "RISC OS";

/// The folder of the boot application that holds the applications booted
/// with it.
const RESOURCES: &[u8] = b"Resources";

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
}

impl Held {
    /// Nothing held yet.
    pub const fn new() -> Self {
        Self {
            documents: None,
            resources: None,
            zone: None,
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
    /// A file, run by `*Run`.
    File(Handed),
    /// An application, by its `!Run`.
    Application(HandedApp),
}

impl Running {
    /// The volume it is on.
    pub const fn volume(&self) -> Volume {
        match self {
            Self::File(handed) => handed.volume,
            Self::Application(app) => app.node.volume,
        }
    }

    /// Its name.
    pub fn name(&self) -> &str {
        match self {
            Self::File(handed) => &handed.name,
            Self::Application(app) => &app.name,
        }
    }

    /// As [`Handed::again`].
    fn again(&self) -> Option<Self> {
        Some(match self {
            Self::File(handed) => Self::File(handed.again()?),
            Self::Application(app) => Self::Application(app.again()?),
        })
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
            .chain(core::iter::once(self.runs.volume()))
    }

    /// The machine the user chose to run its application on.
    pub const fn machine(&self) -> Option<RiscOsMachine> {
        match &self.runs {
            Running::Application(app) => app.choices.machine,
            Running::File(_) => None,
        }
    }

    /// The profile the user chose for what it runs, its application's or its
    /// document claimant's: none for what each program declares.
    fn profile(&self) -> Option<Bits> {
        let chosen = match &self.runs {
            Running::Application(app) => app.choices.profile,
            Running::File(_) => self
                .booted
                .iter()
                .find(|app| app.role == RiscOsRole::Claimant)
                .map_or_else(RiscOsProfile::default, |app| app.choices.profile),
        };
        match chosen {
            RiscOsProfile::Declared => None,
            RiscOsProfile::Bits26 => Some(Bits::Bit26),
            RiscOsProfile::Bits32 => Some(Bits::Bit32),
        }
    }
}

/// A RISC OS application folder granted, yet to be taken.
pub struct GrantedApp {
    /// Its delegation.
    pub handle: u64,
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
}

/// What a launch granted runs, yet to be taken.
pub enum GrantedRun {
    /// A file.
    File {
        /// Its delegation.
        handle: u64,
        /// Its name.
        name: String,
        /// It may be written.
        writable: bool,
    },
    /// An application folder.
    Application(GrantedApp),
}

impl GrantedRun {
    const fn handle(&self) -> u64 {
        match self {
            Self::File { handle, .. } | Self::Application(GrantedApp { handle, .. }) => *handle,
        }
    }
}

/// A launch granted: what it boots, then what it runs, each a delegation yet
/// to be redeemed.
pub struct Granted {
    /// The folders it boots, in order.
    pub booted: Vec<GrantedApp>,
    /// What it runs.
    pub runs: GrantedRun,
}

impl Granted {
    /// A launch of the file granted as `handle`, named `name`.
    pub const fn file(handle: u64, name: String, writable: bool) -> Self {
        Self {
            booted: Vec::new(),
            runs: GrantedRun::File {
                handle,
                name,
                writable,
            },
        }
    }

    /// Every delegation it holds let go.
    pub fn release(self) {
        for app in self.booted {
            release(app.handle);
        }
        release(self.runs.handle());
    }
}

/// The delegation `handle`, redeemed and closed, so it is not left pending.
pub fn release(handle: u64) {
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
    /// Its HostFS, for a worker of its own.
    pub server: Box<Server<Dir>>,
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
                .map(|handed| Launch::alone(Running::File(handed))),
            shared: false,
        },
    }
}

/// Why a job held nothing to take.
const NOTHING: &str = "nothing was handed over";

/// `launch` delivered by `server`: each application it boots and the one it
/// runs a disc of the session's, a file it runs on `Transfer`, what it runs
/// kept again where `keep`; the lines that run it, as a `machine` runs them.
/// A launch that fails leaves the session holding nothing it added.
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
        Running::File(handed) => {
            let mut name = Vec::new();
            adding
                .deliver(&handed.name, handed.file, handed.writable, &mut name)
                .map_err(unheld)?;
            launch::lines(&booted, Runs::File(&name), machine, profile)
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
    let (disc, added) = adding.add_root(given, app.node).map_err(unheld)?;
    Ok(Rooted {
        disc,
        added,
        boots: app.boots,
    })
}

fn unheld(refusal: Refusal) -> String {
    format!("it could not be handed over ({refusal:?})")
}

/// Why a launch could not be handed over for want of memory.
const NO_MEMORY: &str = "there was no memory to hand it over";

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
    held.resources = dir
        .open_dir(RISCOS_BOOT_FILE.as_bytes())
        .and_then(|boot| boot.open_dir(RESOURCES))
        .ok();
    held.documents = Some(dir);
    Ok(volume)
}

fn zone(handle: u64, grantor: ProcId) -> Result<Vec<u8>, String> {
    let file = File::from_delegation_by(handle, grantor).map_err(untaken)?;
    let bytes = tairix_rt::read_fd_to_end(file.fd(), ZONE_STORE_MOST)
        .map_err(|err| format!("it could not be read ({})", Errno::from_syscall(err)))?;
    begin::fit(&bytes).map_err(|unfit| format!("{unfit}"))?;
    Ok(bytes)
}

/// `granted` taken whole: every folder and file redeemed, or none kept and
/// every delegation let go.
fn take_launch(granted: Granted) -> Result<Launch, String> {
    let Granted {
        booted: granted_boots,
        runs,
    } = granted;
    let mut booted = Vec::new();
    let mut failed = (!tairix_util::fallible::reserve(&mut booted, granted_boots.len()))
        .then(|| String::from(NO_MEMORY));
    for app in granted_boots {
        if failed.is_some() {
            release(app.handle);
            continue;
        }
        match take_application(app) {
            Ok(app) => booted.push(app),
            Err(why) => failed = Some(why),
        }
    }
    if let Some(why) = failed {
        release(runs.handle());
        return Err(why);
    }
    let runs = match runs {
        GrantedRun::File {
            handle,
            name,
            writable,
        } => {
            let file = File::from_delegation(handle).map_err(untaken)?;
            Running::File(looked_at_file(file, name, writable)?)
        }
        GrantedRun::Application(app) => Running::Application(take_application(app)?),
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

/// An application folder's node, and whether it holds a `!Boot`.
fn looked_at_folder(dir: &Dir) -> Result<(FileId, bool), String> {
    let node = dir.as_file().stat().map_err(unlooked)?.id;
    let boots = dir.resolve(RISCOS_BOOT_FILE.as_bytes(), false).is_ok();
    Ok((node, boots))
}

/// Each application in `resources`, the documents folder's boot resources,
/// in RISC OS's catalogue order, held read-only: what an isolated session is
/// handed in the folder's place; and why any was left out, where one was.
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
    entries.retain(|entry| entry.kind == Kind::Directory && entry.name.starts_with('!'));
    entries.sort_unstable_by(|a, b| folded(&a.name).cmp(folded(&b.name)));
    let mut apps = Vec::new();
    let most = entries.len().min(BOOT_RESOURCES_MOST);
    if !tairix_util::fallible::reserve(&mut apps, most) {
        return (Vec::new(), Some(String::from(NO_MEMORY)));
    }
    let mut said =
        (entries.len() > most).then(|| format!("{} were left out", entries.len() - most));
    for entry in entries.into_iter().take(most) {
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
            Err(why) => said = Some(format!("{} was left out: {why}", entry.name)),
        }
    }
    (apps, said)
}

/// `name` with its case folded, as FileCore orders a catalogue.
fn folded(name: &str) -> impl Iterator<Item = u8> + '_ {
    name.bytes().map(|byte| byte.to_ascii_lowercase())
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
    let platform = platform(start, launch.as_ref());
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
    tairix_rt::random_fill(&mut seed)
        .map_err(|_| String::from("no secure random bytes could be had"))?;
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
    let server =
        try_box(server).map_err(|_| String::from("there was no memory to keep its files"))?;
    let channel = RtSessionChannel::launch(SPAWN_SELF, memory, share)
        .map_err(|err| format!("its worker could not be started ({err})"))?;
    Ok(Started {
        plan,
        platform,
        channel,
        delivered,
        unbooted,
        zone,
        server,
    })
}

/// What a session `start` makes for its first `launch` is: machine mode's
/// machine; RISC OS 5's own layout for an isolated session whose application
/// the user chose the 32-bit profile for, its layout fixed before any program
/// of it has declared anything; else the layout 26-bit code shares.
fn platform(start: &Start, launch: Option<&Launch>) -> Platform {
    match start.machine {
        Some(machine) => Platform::Machine(machine),
        None if start.isolated && launch.and_then(Launch::profile) == Some(Bits::Bit32) => {
            Platform::Bits32
        }
        None => Platform::Shared,
    }
}
