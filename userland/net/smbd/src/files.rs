//! A session's file worker: SMB's file operations made as the session's
//! account, through the share folders delegated to it (`plans/SHARING.md`
//! §5.3), and the session's leases (`plans/LEASES.md`).
//!
//! The worker holds no capability. Each path it names lies beneath a
//! delegated folder, and the kernel authorises every operation as the account
//! and refuses any change beneath a read-only share. Names are matched as
//! Windows matches them, ignoring case and keeping the case a file was made
//! with. An open finds its file first and changes nothing until the front has
//! admitted it to the file's sharing, so a refused open truncates nothing.
//!
//! A client's lease rides on a kernel lease held through one of the lease's
//! opens, so another process — another session's worker among them — waits,
//! bounded, until the client has let its caching go. Between the session's
//! own lease keys the worker arbitrates as the kernel does between processes.
//! The worker never waits on a lease itself: an open, unlink or rename one
//! holds back is refused at once, and asked again when the kernel reports room
//! or the break's bound has run, while every other request goes on.
//!
//! The operations that keep a session's state (opens, listings, paths) run
//! here in order; those that only move bytes ([`data`]) take the open they
//! name and nothing else, so a worker can run them on another thread.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::fs::{FileId, FileStat};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::{Errno, FileKind, LeaseBreakRecord, LeaseLevel, ProcId, LEASE_BREAK_NS};
use tairix_collections::{HashMap, OrderedSet};
use tairix_hash::BuildFastHash;
use tairix_smb::file::create::{Access, CreateAction, DiskId, Disposition};
use tairix_smb::file::lease::{LeaseBreak, LeaseKey, LeaseState};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::notify::Action;
use tairix_smb::file::pattern::matches;
use tairix_smb::file::FileAttributes;
use tairix_smb::server::leases::{valid, Leases};
use tairix_smb::server::op::{
    At, Change, Chunk, Copied, Entry, FileAnswer, FileOp, FileResult, Handle, LeaseAsk, LeaseGrant,
    List, Listing, Metadata, Noticed, NotifyFilter, Open, OpenOptions, Opened, Shape, Volume,
};
use tairix_smb::server::{Token, TreeAccess};
use tairix_smb::status::NtStatus;

use crate::frames::{FileKey, FromFiles, ToFiles, VolumeName};

/// The key the attributes and creation time a client set are kept under, in
/// the free-form user namespace every format with attributes offers.
pub const DOS_KEY: &[u8] = b"user.smb.dos";

/// The attributes a client may set and the worker keeps.
const KEPT: FileAttributes = FileAttributes::READONLY
    .with(FileAttributes::HIDDEN)
    .with(FileAttributes::SYSTEM)
    .with(FileAttributes::ARCHIVE);

/// The longest name the worker reports a volume holds, in UTF-16 units.
const MAX_NAME: u32 = 255;

/// The rights an open of a share it reaches read-write may hold at most.
const WRITE_RIGHTS: Access = Access::WRITE_DATA
    .with(Access::APPEND_DATA)
    .with(Access::WRITE_EA)
    .with(Access::WRITE_ATTRIBUTES);

/// The rights an open may hold to read.
const READ_RIGHTS: Access = Access::READ_DATA
    .with(Access::READ_EA)
    .with(Access::READ_ATTRIBUTES)
    .with(Access::READ_CONTROL)
    .with(Access::SYNCHRONIZE);

/// The most often a storm of changes in a watched folder is answered: an
/// isolated change is answered at once.
pub const NOTIFY_LATENCY_NS: u64 = 100_000_000;

/// The folders one watch of a subtree follows at most; past it, a change it
/// cannot see in detail asks the client to read the subtree again.
const TREE_FOLDERS_MAX: usize = 256;

/// The changes a watch holds for its next request at most; past it, the next
/// request asks the client to read the folder again.
const HELD_CHANGES_MAX: usize = 4096;

/// The changes that alter an entry in place rather than its name.
const IN_PLACE: NotifyFilter = NotifyFilter::ATTRIBUTES
    .with(NotifyFilter::SIZE)
    .with(NotifyFilter::LAST_WRITE)
    .with(NotifyFilter::LAST_ACCESS)
    .with(NotifyFilter::CREATION)
    .with(NotifyFilter::EA)
    .with(NotifyFilter::SECURITY);

/// The leases a client may hold, strongest first.
const GRANTABLE: [LeaseState; 4] = [
    LeaseState::ALL,
    LeaseState::READ.with(LeaseState::WRITE),
    LeaseState::READ.with(LeaseState::HANDLE),
    LeaseState::READ,
];

/// How an open reaches its node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum How {
    /// No access: for its metadata alone. A final link is followed.
    Probe,
    /// Read its data.
    Read,
    /// Write its data.
    Write,
    /// Read and write its data.
    ReadWrite,
    /// A directory, to list.
    Directory,
    /// Make a file that must not exist, to read and write.
    CreateFile,
    /// Make a directory that must not exist.
    CreateDirectory,
}

impl How {
    /// Whether an open made so reads data, and whether it writes.
    const fn data(self) -> (bool, bool) {
        match self {
            Self::Read => (true, false),
            Self::Write => (false, true),
            Self::ReadWrite | Self::CreateFile => (true, true),
            Self::Probe | Self::Directory | Self::CreateDirectory => (false, false),
        }
    }
}

/// What a check of access asks.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Want {
    /// Reading.
    Read,
    /// Writing.
    Write,
}

/// One name a listing found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Listed {
    /// The name.
    pub name: String,
    /// What it names.
    pub kind: FileKind,
}

/// What became of a name a folder's watch reported.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Became {
    /// It came into the folder since the last drain.
    Arrived,
    /// It changed in place.
    Changed,
    /// It is gone.
    Gone,
}

/// One name a folder's watch reported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Seen {
    /// The name.
    pub name: String,
    /// What became of it.
    pub became: Became,
    /// Whether it names a folder, where it is still there.
    pub folder: Option<bool>,
}

/// What a drain of a folder's watch said of the folder.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Drained {
    /// These names changed.
    Changes,
    /// More changed than the watch could keep: read the folder again.
    Rescan,
    /// The folder is gone, or may no longer be listed.
    Gone,
}

/// What the worker asks of the filesystem, every path beneath a delegated
/// folder. Nothing here waits on a lease: an open, unlink or rename one holds
/// back is refused [`Errno::WouldBlock`], the lease's break begun.
pub trait Fs {
    /// An open file or directory.
    type Node: Send + Sync;

    /// Take the folder `grantor` delegated under `handle`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::NotADirectory`] for anything else.
    fn redeem(&self, grantor: ProcId, handle: u64) -> Result<Self::Node, Errno>;

    /// Open `path` beneath `root` as `how` says; an empty path is `root`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::WouldBlock`] for a lease in the way.
    fn open(&self, root: &Self::Node, path: &[u8], how: How) -> Result<Self::Node, Errno>;

    /// A node's metadata.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn stat(&self, node: &Self::Node) -> Result<FileStat, Errno>;

    /// Read at `offset`, as many bytes as `buf` holds or the file has.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn read(&self, node: &Self::Node, offset: u64, buf: &mut [u8]) -> Result<usize, Errno>;

    /// Write `data` at `offset`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn write(&self, node: &Self::Node, offset: u64, data: &[u8]) -> Result<usize, Errno>;

    /// Set a file's length.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn truncate(&self, node: &Self::Node, size: u64) -> Result<(), Errno>;

    /// Bring what was written to storage.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn sync(&self, node: &Self::Node) -> Result<(), Errno>;

    /// Set a node's access and modification times; `None` keeps one.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn set_times(
        &self,
        node: &Self::Node,
        accessed: Option<Time64>,
        modified: Option<Time64>,
    ) -> Result<(), Errno>;

    /// The volume a node lies on: its unit, and its total, free and
    /// available units.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn volume(&self, node: &Self::Node) -> Result<(u32, u64, u64, u64), Errno>;

    /// The next names of the directory `dir`, from where it stands or from
    /// its first with `restart`, appended to `out`; none at the end.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn list(&self, dir: &Self::Node, restart: bool, out: &mut Vec<Listed>) -> Result<(), Errno>;

    /// Remove the name `path` beneath `root` if it still names `expect`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::Stale`] where the name now names
    /// another node; [`Errno::WouldBlock`] for a lease in the way.
    fn unlink(
        &self,
        root: &Self::Node,
        path: &[u8],
        directory: bool,
        expect: FileId,
    ) -> Result<(), Errno>;

    /// Move `from` to `to`, both beneath `root`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::AlreadyExists`] where `to` is taken
    /// and `replace` is not set; [`Errno::WouldBlock`] for a lease in the
    /// way.
    fn rename(&self, root: &Self::Node, from: &[u8], to: &[u8], replace: bool)
        -> Result<(), Errno>;

    /// Give `existing` the further name `new`, both beneath `root`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn link(&self, root: &Self::Node, existing: &[u8], new: &[u8]) -> Result<(), Errno>;

    /// Whether the account may do `want` to `path` beneath `root`.
    fn may(&self, root: &Self::Node, path: &[u8], want: Want) -> bool;

    /// Where the next data, or the next hole, starts at or after `offset`;
    /// `None` past the end.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn region(&self, node: &Self::Node, offset: u64, data: bool) -> Result<Option<u64>, Errno>;

    /// Zero and deallocate a range.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::NotSupported`] for a format without
    /// holes.
    fn punch(&self, node: &Self::Node, offset: u64, length: u64) -> Result<(), Errno>;

    /// A node's attribute `key` into `buf`: its length, or `None` where it has
    /// none.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn attr(&self, node: &Self::Node, key: &[u8], buf: &mut [u8]) -> Result<Option<usize>, Errno>;

    /// Set a node's attribute `key`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::NotSupported`] for a format that keeps
    /// none.
    fn set_attr(&self, node: &Self::Node, key: &[u8], value: &[u8]) -> Result<(), Errno>;

    /// The descriptor `node` is held through: what a lease break names it by,
    /// and a wait for room on its file.
    fn descriptor(&self, node: &Self::Node) -> u32;

    /// Take, raise, lower or release the lease held through `node`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: [`Errno::Busy`] where another process's open
    /// stands in the way, [`Errno::PermissionDenied`] where the account does
    /// not own the file, [`Errno::NotSupported`] where no lease can be held.
    fn lease(&self, node: &Self::Node, level: LeaseLevel) -> Result<(), Errno>;

    /// Fill `out` with every descriptor whose lease has a break pending.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn lease_breaks(&self, out: &mut Vec<LeaseBreakRecord>) -> Result<(), Errno>;

    /// Arm a watch on the folder `dir`, a storm of changes reported at most
    /// once per `latency_ns`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; [`Errno::NotImplemented`] for a volume nothing
    /// reports changes for.
    fn watch(&self, dir: &Self::Node, latency_ns: u64) -> Result<(), Errno>;

    /// Drain what the watch on `dir` recorded into `out`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn drain_watch(&self, dir: &Self::Node, out: &mut Vec<Seen>) -> Result<Drained, Errno>;
}

/// What a client set beyond what the format keeps itself.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Dos {
    attributes: FileAttributes,
    created: Option<Time64>,
}

impl Dos {
    const LEN: usize = 4 + 1 + Time64::WIRE_LEN;

    fn encode(self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[..4].copy_from_slice(&self.attributes.bits().to_le_bytes());
        if let Some(created) = self.created {
            out[4] = 1;
            out[5..].copy_from_slice(&created.to_le_bytes());
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; Self::LEN] = bytes.try_into().ok()?;
        let attributes = FileAttributes::from_bits(u32::from_le_bytes(bytes[..4].try_into().ok()?));
        let created = match bytes[4] {
            0 => None,
            1 => Some(Time64::from_bytes(&bytes[5..]).ok()?),
            _ => return None,
        };
        Some(Self {
            attributes: FileAttributes::from_bits(attributes.bits() & KEPT.bits()),
            created,
        })
    }
}

/// A tree's folder and what reaches it.
struct Tree<N> {
    root: Arc<N>,
    access: TreeAccess,
    volume: VolumeName,
}

/// How far a listing has read its directory.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
enum Reading {
    /// Not since the listing began.
    #[default]
    NotStarted,
    /// Part of it.
    Partly,
    /// All of it.
    Exhausted,
}

/// Where a listing stands.
#[derive(Debug, Default)]
struct ListState {
    /// Names read and not yet answered, in order.
    pending: alloc::collections::VecDeque<Listed>,
    /// The `.` and `..` entries still to answer.
    dots: u8,
    reading: Reading,
    /// Whether the listing has begun at all.
    begun: bool,
    /// Whether any name has matched since it began.
    matched: bool,
}

/// What an operation needs another's leases on its file to leave it, as the
/// kernel asks of another process's.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Need {
    /// An open that reads: write caching goes.
    Read,
    /// An open that writes or truncates: every caching goes.
    Write,
    /// An unlink or rename: handle caching goes.
    Name,
}

impl Need {
    /// The need of an open asking `access`, or none for one that reaches no
    /// data.
    fn of_open(access: Access, truncates: bool) -> Option<Self> {
        if truncates || access.intersects(Access::WRITE_DATA.with(Access::APPEND_DATA)) {
            Some(Self::Write)
        } else if access.intersects(Access::READ_DATA.with(Access::EXECUTE)) {
            Some(Self::Read)
        } else {
            None
        }
    }

    /// The most another lease may cache for the operation to go ahead.
    const fn allows(self) -> LeaseState {
        match self {
            Self::Read => LeaseState::READ.with(LeaseState::HANDLE),
            Self::Write => LeaseState::from_bits(0),
            Self::Name => LeaseState::READ.with(LeaseState::WRITE),
        }
    }

    /// The same, as the kernel spells the most another process's lease may
    /// hold.
    const fn room(self) -> LeaseLevel {
        kernel_level(self.allows())
    }
}

/// When a break begun at `now` runs out.
fn bound(now: Duration64) -> Duration64 {
    now.saturating_add(Duration64::from_nanos(LEASE_BREAK_NS))
}

/// Why a description could not hold a kernel lease.
enum Refusal {
    /// A lesser one may yet be held.
    Lower,
    /// None can.
    Stop,
}

/// A client's caching as the kernel spells a lease.
const fn kernel_level(state: LeaseState) -> LeaseLevel {
    let state = valid(state);
    let mut bits = 0;
    if state.contains(LeaseState::READ) {
        bits |= LeaseLevel::READ.bits();
    }
    if state.contains(LeaseState::WRITE) {
        bits |= LeaseLevel::WRITE.bits();
    }
    if state.contains(LeaseState::HANDLE) {
        bits |= LeaseLevel::HANDLE.bits();
    }
    match LeaseLevel::from_bits(bits) {
        Ok(level) => level,
        Err(_) => LeaseLevel::NONE,
    }
}

/// A kernel lease level as a client's caching.
const fn smb_state(level: LeaseLevel) -> LeaseState {
    let mut state = LeaseState::from_bits(0);
    if level.contains(LeaseLevel::READ) {
        state = state.with(LeaseState::READ);
    }
    if level.contains(LeaseLevel::WRITE) {
        state = state.with(LeaseState::WRITE);
    }
    if level.contains(LeaseLevel::HANDLE) {
        state = state.with(LeaseState::HANDLE);
    }
    state
}

/// Whether `state` caches anything `allowed` does not.
const fn exceeds(state: LeaseState, allowed: LeaseState) -> bool {
    state.bits() & !allowed.bits() != 0
}

/// A file's key in the front's sharing and the session's leases.
const fn file_key(id: FileId) -> FileKey {
    FileKey {
        volume: id.volume,
        node: id.node,
    }
}

/// The kernel lease a client's lease rides on, held through a description of
/// one of the lease's opens and kept open for as long as the lease lasts.
struct Anchor<N> {
    node: Arc<N>,
    level: LeaseLevel,
    reads: bool,
    writes: bool,
}

/// An open.
struct Held<N> {
    tree: u32,
    node: Arc<N>,
    path: Vec<u8>,
    id: FileId,
    directory: bool,
    delete_on_close: bool,
    listing: ListState,
    lease: Option<LeaseKey>,
    writes: bool,
}

/// An open the front is admitting to its file's sharing.
struct Admitting<N> {
    tree: u32,
    handle: Handle,
    node: Arc<N>,
    path: Vec<u8>,
    stat: FileStat,
    action: CreateAction,
    granted: Access,
    maximal: Option<Access>,
    disk_id: bool,
    delete_on_close: bool,
    attributes: FileAttributes,
    lease: Option<LeaseAsk>,
    how: How,
}

/// An open on its way: found, and not yet opened as its access asks.
struct Opening<N> {
    tree: u32,
    open: Open,
    path: Vec<u8>,
    action: CreateAction,
    /// The existing file: what resolved it, and its metadata.
    found: Option<(Arc<N>, FileStat)>,
}

/// A close deleting its file, kept to the end of the deletion.
struct Closing<N> {
    root: Arc<N>,
    held: Held<N>,
    metadata: Option<Metadata>,
}

/// A rename on its way.
struct Renaming<N> {
    root: Arc<N>,
    tree: u32,
    source: Arc<N>,
    id: FileId,
    lease: Option<LeaseKey>,
    from: Vec<u8>,
    to: Vec<u8>,
    replace: bool,
    /// The file the new name names now, which the rename replaces.
    target: Option<(Arc<N>, FileId)>,
}

/// A link replacing the name it is given.
struct Linking<N> {
    root: Arc<N>,
    existing: Vec<u8>,
    new: Vec<u8>,
    /// The file the new name names, until it is unlinked.
    target: Option<(Arc<N>, FileId)>,
}

/// An operation a lease holds back.
enum Deferred<N> {
    Open(Box<Opening<N>>),
    Close(Box<Closing<N>>),
    Rename(Box<Renaming<N>>),
    Link(Box<Linking<N>>),
}

/// Whose an operation is: a request's, answered when it ends, or the worker's
/// own, a tree's teardown closing its opens.
#[derive(Copy, Clone, Debug, Eq, Hash, PartialEq)]
enum Owner {
    Request(Token),
    Teardown(u64),
}

/// What an operation came to on one turn.
enum Turn<N> {
    /// It is done, answered or not.
    Ended,
    /// Waiting on a break of the session's own leases.
    Own(Deferred<N>),
    /// Waiting for room on files another process's lease holds back: each
    /// description naming one, and the room it needs.
    Rooms(Deferred<N>, Vec<(Arc<N>, LeaseLevel)>),
}

/// An operation a lease holds back, and what it waits for.
struct Parked<N> {
    op: Deferred<N>,
    /// The rooms it waits on, by id; none while it waits on the session's own
    /// leases.
    rooms: Vec<u64>,
    /// Whether its request was answered pending.
    announced: bool,
}

/// Room on a file, waited for.
struct Room<N> {
    id: u64,
    node: Arc<N>,
    within: LeaseLevel,
    /// When the first operation waiting on it was refused: once the bound
    /// after it has run, asking again lowers whatever is still in the way.
    since: Duration64,
    waiting: Vec<Owner>,
}

/// The front's asking to break the session's handle caching on a file.
struct HandleBreak {
    file: FileKey,
    ticket: u64,
    /// The keys of the session's own opens waiting to be admitted to the
    /// file: the open the asking is for never breaks its own lease.
    spared: Vec<LeaseKey>,
}

/// A folder a watch follows: its path from the watched folder, and the open
/// whose watch reports it.
struct WatchedFolder<N> {
    id: u64,
    path: Vec<u8>,
    node: Arc<N>,
}

/// A folder open's watch, kept from its first `CHANGE_NOTIFY` to its close:
/// what changed between requests is held for the next.
struct Watching {
    tree: bool,
    filter: NotifyFilter,
    /// The watched folder first, then the folders beneath it a subtree watch
    /// follows.
    folders: Vec<u64>,
    /// The subtree had more folders than the watch follows.
    partial: bool,
    /// The requests waiting for changes, oldest first: each answered with
    /// what changed after the one before.
    waiting: Vec<Token>,
    held: Vec<Noticed>,
    /// More changed than could be held or told: the next request asks for
    /// the folder to be read again.
    overflowed: bool,
}

/// What a data operation needs: its open, and for a copy the one written.
pub struct Route<N> {
    /// The open the operation names.
    pub node: Arc<N>,
    /// The open a copy writes.
    pub target: Option<Arc<N>>,
    /// The volume it lies on, for a volume's description.
    pub volume: VolumeName,
    /// Whether the tree is read-only.
    pub read_only: bool,
    /// Its own name, for whether it is hidden.
    pub name: String,
}

/// A session's file state.
pub struct Files<F: Fs> {
    fs: F,
    trees: HashMap<u32, Tree<F::Node>, BuildFastHash>,
    opens: HashMap<Handle, Held<F::Node>, BuildFastHash>,
    /// Each open by its file, for the session's own arbitration.
    by_file: OrderedSet<(FileKey, Handle)>,
    admitting: HashMap<Token, Admitting<F::Node>, BuildFastHash>,
    parked: HashMap<Owner, Parked<F::Node>, BuildFastHash>,
    rooms: Vec<Room<F::Node>>,
    next_room: u64,
    next_teardown: u64,
    leases: Leases<FileKey, Option<Anchor<F::Node>>>,
    /// The lease each anchoring descriptor holds a kernel lease for.
    anchors: HashMap<u32, LeaseKey, BuildFastHash>,
    handle_breaks: Vec<HandleBreak>,
    watches: HashMap<Handle, Watching, BuildFastHash>,
    folders: HashMap<u64, WatchedFolder<F::Node>, BuildFastHash>,
    /// Each followed folder's watch, by folder id.
    folder_watch: HashMap<u64, Handle, BuildFastHash>,
    next_folder: u64,
    /// Moves whenever a room or a followed folder comes or goes.
    membership: u64,
    out: Vec<FromFiles>,
}

impl<F: Fs> core::fmt::Debug for Files<F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Files")
            .field("trees", &self.trees.len())
            .field("opens", &self.opens.len())
            .field("parked", &self.parked.len())
            .finish_non_exhaustive()
    }
}

impl<F: Fs> Files<F> {
    /// A session's worker over `fs`, holding nothing yet.
    #[must_use]
    pub fn new(fs: F) -> Self {
        Self {
            fs,
            trees: HashMap::with_hasher(BuildFastHash::new()),
            opens: HashMap::with_hasher(BuildFastHash::new()),
            by_file: OrderedSet::new(),
            admitting: HashMap::with_hasher(BuildFastHash::new()),
            parked: HashMap::with_hasher(BuildFastHash::new()),
            rooms: Vec::new(),
            next_room: 0,
            next_teardown: 0,
            leases: Leases::new(),
            anchors: HashMap::with_hasher(BuildFastHash::new()),
            handle_breaks: Vec::new(),
            watches: HashMap::with_hasher(BuildFastHash::new()),
            folders: HashMap::with_hasher(BuildFastHash::new()),
            folder_watch: HashMap::with_hasher(BuildFastHash::new()),
            next_folder: 0,
            membership: 0,
            out: Vec::new(),
        }
    }

    /// The filesystem the worker reaches.
    pub const fn fs(&self) -> &F {
        &self.fs
    }

    /// The frames for the front since last taken.
    pub fn take_frames(&mut self) -> Vec<FromFiles> {
        core::mem::take(&mut self.out)
    }

    /// Answer one of the front's frames at monotonic `now`; what it comes to
    /// waits in [`take_frames`](Self::take_frames).
    pub fn answer(&mut self, frame: ToFiles, now: Duration64) {
        match frame {
            ToFiles::Folder {
                tree,
                grantor,
                handle,
                access,
                volume,
            } => {
                let result = self.folder(tree, grantor, handle, access, volume);
                self.out.push(FromFiles::Folder { tree, result });
            }
            ToFiles::Op { token, tree, op } => self.op(token, tree, op, now),
            ToFiles::Admitted { token, result } => self.open_finish(token, result, now),
            ToFiles::TreeClosed { tree } => self.tree_closed(tree, now),
            ToFiles::Cancel { token } => self.cancel(token),
            ToFiles::BreakHandles { file, ticket } => self.break_handles(file, ticket, now),
        }
    }

    /// The kernel told of a break of one of the session's leases: tell each
    /// lease's client, or take back a lease whose break the kernel lowered
    /// itself.
    pub fn kernel_breaks(&mut self, now: Duration64) {
        let mut records = Vec::new();
        if self.fs.lease_breaks(&mut records).is_err() {
            return;
        }
        for record in records {
            let Some(key) = self.anchors.get(&record.fd).copied() else {
                continue;
            };
            let Some(to) = record.status.breaking_to else {
                continue;
            };
            if to == record.status.held {
                // Its bound ran out: the client's lease goes as an
                // unacknowledged break's does.
                self.leases.lapse(&key);
            } else if let Some(notice) = self.leases.break_to(&key, smb_state(to), bound(now)) {
                self.tell(notice);
            }
            self.settle_anchor(&key);
        }
        self.leases_moved(now);
    }

    /// The room waited for under `room` is there: ask again what waits on it.
    pub fn room_ready(&mut self, room: u64, now: Duration64) {
        let Some(at) = self.rooms.iter().position(|held| held.id == room) else {
            return;
        };
        let room = self.rooms.swap_remove(at);
        self.membership += 1;
        for owner in room.waiting {
            self.resume(owner, now);
        }
    }

    /// Time has passed to `now`: a break left unacknowledged takes its lease
    /// back, and an operation whose room the bound has run on asks again.
    pub fn tick(&mut self, now: Duration64) {
        for expired in self.leases.expire(now) {
            self.settle_anchor(&expired.key);
        }
        let due: Vec<u64> = self
            .rooms
            .iter()
            .filter(|room| bound(room.since) <= now)
            .map(|room| room.id)
            .collect();
        for room in due {
            self.room_ready(room, now);
        }
        self.leases_moved(now);
    }

    /// The monotonic time the worker next needs a [`tick`](Self::tick) at.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration64> {
        let rooms = self.rooms.iter().map(|room| bound(room.since)).min();
        match (self.leases.deadline(), rooms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Every room an operation waits for: its id, the descriptor naming its
    /// file, and the level another process's lease must come within.
    pub fn rooms(&self) -> impl Iterator<Item = (u64, u32, LeaseLevel)> + '_ {
        self.rooms
            .iter()
            .map(|room| (room.id, self.fs.descriptor(&room.node), room.within))
    }

    /// How many opens are held.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.opens.len()
    }

    /// A count that moves whenever [`rooms`](Self::rooms) or
    /// [`watched_folders`](Self::watched_folders) could answer otherwise.
    #[must_use]
    pub const fn membership(&self) -> u64 {
        self.membership
    }

    /// Every folder a watch follows: its id, and the descriptor whose watch
    /// reports it.
    pub fn watched_folders(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.folders
            .values()
            .map(|folder| (folder.id, self.fs.descriptor(&folder.node)))
    }

    /// The folder followed under `id` changed: what changed is held for its
    /// watch's request, which is answered if one waits.
    pub fn folder_changed(&mut self, id: u64) {
        let Some(&handle) = self.folder_watch.get(&id) else {
            return;
        };
        let Some((node, path)) = self
            .folders
            .get(&id)
            .map(|folder| (Arc::clone(&folder.node), folder.path.clone()))
        else {
            return;
        };
        let mut seen = Vec::new();
        let drained = self.fs.drain_watch(&node, &mut seen);
        let is_root = self
            .watches
            .get(&handle)
            .is_some_and(|watching| watching.folders.first() == Some(&id));
        match drained {
            Ok(Drained::Changes) => {
                for seen in seen {
                    self.noticed(handle, &path, &seen);
                }
            }
            Ok(Drained::Gone) if is_root => {
                self.end_watch(handle, NtStatus::DELETE_PENDING);
                return;
            }
            Ok(Drained::Gone) => self.unfollow(handle, &path),
            Ok(Drained::Rescan) | Err(_) => self.overflow(handle),
        }
        self.deliver(handle);
    }

    /// Watch the folder open `handle` for `token`: what changed since its
    /// last request answers it at once, else it waits for the next change.
    fn notify(&mut self, token: Token, handle: Handle, filter: NotifyFilter, tree: bool) {
        if !self.watches.contains_key(&handle) {
            if let Err(status) = self.start_watch(handle, filter, tree) {
                self.done(token, Err(status));
                return;
            }
        }
        let Some(watching) = self.watches.get_mut(&handle) else {
            self.done(token, Err(NtStatus::INSUFFICIENT_RESOURCES));
            return;
        };
        watching.filter = filter;
        if watching.waiting.try_reserve(1).is_err() {
            self.done(token, Err(NtStatus::INSUFFICIENT_RESOURCES));
            return;
        }
        watching.waiting.push(token);
        self.deliver(handle);
    }

    fn start_watch(
        &mut self,
        handle: Handle,
        filter: NotifyFilter,
        tree: bool,
    ) -> Result<(), NtStatus> {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        if !held.directory {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        let node = Arc::clone(&held.node);
        self.fs.watch(&node, NOTIFY_LATENCY_NS).map_err(status)?;
        self.watches
            .try_reserve(1)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        let root = self
            .follow(handle, Vec::new(), node)
            .ok_or(NtStatus::INSUFFICIENT_RESOURCES)?;
        let watching = Watching {
            tree,
            filter,
            folders: Vec::from([root]),
            partial: false,
            waiting: Vec::new(),
            held: Vec::new(),
            overflowed: false,
        };
        let _ = self.watches.try_insert(handle, watching);
        if tree {
            self.follow_subtree(handle, 0);
        }
        Ok(())
    }

    /// Record `node`, `path` beneath the watch of `handle`'s folder, as a
    /// folder the watch follows.
    fn follow(&mut self, handle: Handle, path: Vec<u8>, node: Arc<F::Node>) -> Option<u64> {
        self.folders.try_reserve(1).ok()?;
        self.folder_watch.try_reserve(1).ok()?;
        self.next_folder += 1;
        self.membership += 1;
        let id = self.next_folder;
        let _ = self
            .folders
            .try_insert(id, WatchedFolder { id, path, node });
        let _ = self.folder_watch.try_insert(id, handle);
        Some(id)
    }

    /// Follow every folder beneath the watch's folders from `from` on, as far
    /// as the bound allows; arming before listing, so nothing made between is
    /// missed.
    fn follow_subtree(&mut self, handle: Handle, from: usize) {
        let mut next = from;
        loop {
            let Some(id) = self
                .watches
                .get(&handle)
                .and_then(|watching| watching.folders.get(next).copied())
            else {
                return;
            };
            next += 1;
            let Some((node, path)) = self
                .folders
                .get(&id)
                .map(|folder| (Arc::clone(&folder.node), folder.path.clone()))
            else {
                continue;
            };
            // Listed through a description of the worker's own, never the
            // client's, whose listing would lose its place.
            let Ok(listing) = self.fs.open(&node, b"", How::Directory) else {
                continue;
            };
            let mut batch = Vec::new();
            let mut restart = true;
            loop {
                batch.clear();
                if self.fs.list(&listing, restart, &mut batch).is_err() || batch.is_empty() {
                    break;
                }
                restart = false;
                for listed in batch.drain(..) {
                    if listed.kind != FileKind::Directory {
                        continue;
                    }
                    if !self.follow_folder(handle, &node, &path, &listed.name) {
                        return;
                    }
                }
            }
        }
    }

    /// Follow the folder `name` of the followed folder `parent`, at `path`;
    /// `false` once the watch follows all it may.
    fn follow_folder(
        &mut self,
        handle: Handle,
        parent: &Arc<F::Node>,
        path: &[u8],
        name: &str,
    ) -> bool {
        let followed = self
            .watches
            .get(&handle)
            .map_or(TREE_FOLDERS_MAX, |watching| watching.folders.len());
        if followed >= TREE_FOLDERS_MAX {
            if let Some(watching) = self.watches.get_mut(&handle) {
                watching.partial = true;
            }
            return false;
        }
        let Ok(node) = self.fs.open(parent, name.as_bytes(), How::Directory) else {
            return true;
        };
        if self.fs.watch(&node, NOTIFY_LATENCY_NS).is_err() {
            return true;
        }
        let mut child = path.to_vec();
        if push_name(&mut child, name).is_err() {
            return true;
        }
        let Some(id) = self.follow(handle, child, Arc::new(node)) else {
            return true;
        };
        let recorded = self.watches.get_mut(&handle).is_some_and(|watching| {
            watching.folders.try_reserve(1).is_ok() && {
                watching.folders.push(id);
                true
            }
        });
        if !recorded {
            self.folders.remove(&id);
            self.folder_watch.remove(&id);
        }
        true
    }

    /// Stop following the folder at `path`, and every folder beneath it.
    fn unfollow(&mut self, handle: Handle, path: &[u8]) {
        let Some(watching) = self.watches.get_mut(&handle) else {
            return;
        };
        self.membership += 1;
        let folders = &mut self.folders;
        let folder_watch = &mut self.folder_watch;
        watching.folders.retain(|id| {
            let beneath = folders.get(id).is_some_and(|folder| {
                folder.path == path
                    || folder
                        .path
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.first() == Some(&b'/'))
            });
            if beneath {
                folders.remove(id);
                folder_watch.remove(id);
            }
            !beneath
        });
    }

    /// Take in one name a followed folder at `path` reported.
    fn noticed(&mut self, handle: Handle, path: &[u8], seen: &Seen) {
        let mut name = path.to_vec();
        if push_name(&mut name, &seen.name).is_err() {
            self.overflow(handle);
            return;
        }
        let Some(watching) = self.watches.get(&handle) else {
            return;
        };
        let (tree, partial, filter) = (watching.tree, watching.partial, watching.filter);
        if tree {
            match (seen.became, seen.folder) {
                (Became::Arrived, Some(true)) => {
                    let parent = self
                        .folders
                        .values()
                        .find(|folder| folder.path == path)
                        .map(|folder| Arc::clone(&folder.node));
                    if let Some(parent) = parent {
                        let from = self
                            .watches
                            .get(&handle)
                            .map_or(0, |watching| watching.folders.len());
                        if self.follow_folder(handle, &parent, path, &seen.name) {
                            self.follow_subtree(handle, from);
                        }
                    }
                }
                (Became::Gone, _) => self.unfollow(handle, &name),
                (Became::Changed, Some(true)) if partial => {
                    let followed = self.folders.values().any(|folder| folder.path == name);
                    if !followed {
                        // Something changed inside a folder too deep to follow.
                        self.overflow(handle);
                    }
                }
                _ => {}
            }
        }
        let names = match seen.folder {
            Some(true) => NotifyFilter::DIR_NAME,
            Some(false) => NotifyFilter::FILE_NAME,
            None => NotifyFilter::FILE_NAME.with(NotifyFilter::DIR_NAME),
        };
        let (action, wanted) = match seen.became {
            Became::Arrived => (Action::Added, filter.intersects(names)),
            Became::Gone => (Action::Removed, filter.intersects(names)),
            Became::Changed => (Action::Modified, filter.intersects(IN_PLACE)),
        };
        if !wanted {
            return;
        }
        let Some(spelled) = core::str::from_utf8(&name)
            .ok()
            .map(|name| name.replace('/', "\\"))
            .and_then(|name| SharePath::parse(&name).ok())
        else {
            // A name a client could not spell is one it could not see.
            return;
        };
        let Some(watching) = self.watches.get_mut(&handle) else {
            return;
        };
        if watching.held.len() >= HELD_CHANGES_MAX || watching.held.try_reserve(1).is_err() {
            watching.overflowed = true;
            return;
        }
        watching.held.push(Noticed {
            action: Some(action),
            path: spelled,
        });
    }

    fn overflow(&mut self, handle: Handle) {
        if let Some(watching) = self.watches.get_mut(&handle) {
            watching.overflowed = true;
            watching.held.clear();
        }
    }

    /// Answer the oldest request waiting on `handle`'s watch with what it
    /// holds, if anything.
    fn deliver(&mut self, handle: Handle) {
        let Some(watching) = self.watches.get_mut(&handle) else {
            return;
        };
        let something = watching.overflowed || !watching.held.is_empty();
        if watching.waiting.is_empty() || !something {
            return;
        }
        let token = watching.waiting.remove(0);
        let result = if watching.overflowed {
            watching.overflowed = false;
            watching.held.clear();
            Err(NtStatus::NOTIFY_ENUM_DIR)
        } else {
            Ok(FileAnswer::Changes(core::mem::take(&mut watching.held)))
        };
        self.done(token, result);
    }

    /// End `handle`'s watch: its waiting requests are answered `status`.
    fn end_watch(&mut self, handle: Handle, status: NtStatus) {
        let Some(watching) = self.watches.remove(&handle) else {
            return;
        };
        self.membership += 1;
        for id in &watching.folders {
            self.folders.remove(id);
            self.folder_watch.remove(id);
        }
        for token in watching.waiting {
            self.done(token, Err(status));
        }
    }

    /// Take the folder delegated for `tree`.
    ///
    /// # Errors
    ///
    /// `STATUS_BAD_NETWORK_NAME` for a folder that cannot be taken or is not
    /// a directory; `STATUS_INSUFFICIENT_RESOURCES` where memory runs out.
    fn folder(
        &mut self,
        tree: u32,
        grantor: ProcId,
        handle: u64,
        access: TreeAccess,
        volume: VolumeName,
    ) -> Result<(), NtStatus> {
        let root = self
            .fs
            .redeem(grantor, handle)
            .map_err(|_| NtStatus::BAD_NETWORK_NAME)?;
        let held = Tree {
            root: Arc::new(root),
            access,
            volume,
        };
        self.trees
            .try_insert(tree, held)
            .map(|_| ())
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)
    }

    fn op(&mut self, token: Token, tree: u32, op: FileOp, now: Duration64) {
        match op {
            FileOp::Open(open) => self.open_start(token, tree, open, now),
            FileOp::Close { handle, metadata } => {
                self.close(Owner::Request(token), handle, metadata, now);
            }
            FileOp::List(list) => {
                let result = self.list(&list);
                self.done(token, result);
            }
            FileOp::Set { handle, change } => self.set(token, handle, change, now),
            FileOp::LeaseAck { key, state } => self.lease_ack(token, key, state, now),
            FileOp::Notify {
                handle,
                filter,
                tree,
                ..
            } => self.notify(token, handle, filter, tree),
            op => {
                let target = match &op {
                    FileOp::Copy { target, .. } => Some(*target),
                    _ => None,
                };
                let result = handle_of(&op)
                    .ok_or(NtStatus::INVALID_PARAMETER)
                    .and_then(|handle| self.route(handle, target))
                    .and_then(|route| data(&self.fs, &route, &op));
                self.done(token, result);
            }
        }
    }

    fn done(&mut self, token: Token, result: FileResult) {
        self.out.push(FromFiles::Done { token, result });
    }

    fn end(&mut self, owner: Owner, result: FileResult) {
        if let Owner::Request(token) = owner {
            self.done(token, result);
        }
    }

    /// A tree is gone: its opens close as a close would, and its folder goes.
    fn tree_closed(&mut self, tree: u32, now: Duration64) {
        let handles: Vec<Handle> = self
            .opens
            .iter()
            .filter(|(_, held)| held.tree == tree)
            .map(|(handle, _)| *handle)
            .collect();
        for handle in handles {
            self.next_teardown += 1;
            self.close(Owner::Teardown(self.next_teardown), handle, false, now);
        }
        let abandoned: Vec<Token> = self
            .admitting
            .iter()
            .filter(|(_, admitting)| admitting.tree == tree)
            .map(|(token, _)| *token)
            .collect();
        for token in abandoned {
            if let Some(admitting) = self.admitting.remove(&token) {
                self.abandon(&admitting);
            }
        }
        let stranded: Vec<Owner> = self
            .parked
            .iter()
            .filter(|(_, parked)| matches!(&parked.op, Deferred::Open(o) if o.tree == tree))
            .map(|(owner, _)| *owner)
            .collect();
        for owner in stranded {
            if let Some(parked) = self.unpark(owner) {
                self.drop_deferred(parked.op);
                self.end(owner, Err(NtStatus::NETWORK_NAME_DELETED));
            }
        }
        self.trees.remove(&tree);
    }

    /// The client cancelled `token`: an open still held back by a lease is
    /// answered cancelled. A close or a name change ends within its bound and
    /// is let finish.
    fn cancel(&mut self, token: Token) {
        if let Some(watching) = self
            .watches
            .values_mut()
            .find(|watching| watching.waiting.contains(&token))
        {
            watching.waiting.retain(|waiting| *waiting != token);
            self.done(token, Err(NtStatus::CANCELLED));
            return;
        }
        let owner = Owner::Request(token);
        if !matches!(
            self.parked.get(&owner),
            Some(Parked {
                op: Deferred::Open(_),
                ..
            })
        ) {
            return;
        }
        if let Some(parked) = self.unpark(owner) {
            self.drop_deferred(parked.op);
            self.done(token, Err(NtStatus::CANCELLED));
        }
    }

    /// Let go of what an operation ended without finishing held.
    fn drop_deferred(&mut self, op: Deferred<F::Node>) {
        if let Deferred::Open(opening) = op {
            if let Some(ask) = &opening.open.lease {
                if opening.found.is_some() {
                    self.release_lease(&ask.key, false);
                }
            }
        }
    }

    /// Begin an open: find its file and open it as its access asks, then ask
    /// to be admitted to it.
    fn open_start(&mut self, token: Token, tree: u32, open: Open, now: Duration64) {
        match self.opening(tree, open) {
            Ok(opening) => self.advance(
                Owner::Request(token),
                Deferred::Open(Box::new(opening)),
                now,
            ),
            Err(status) => self.done(token, Err(status)),
        }
    }

    /// Find an open's file and decide what its disposition does to it. A
    /// lease asked for an existing file is bound to it here, before anything
    /// changes; one whose key names a lease on another file is refused.
    fn opening(&mut self, tree_id: u32, open: Open) -> Result<Opening<F::Node>, NtStatus> {
        let tree = self
            .trees
            .get(&tree_id)
            .ok_or(NtStatus::NETWORK_NAME_DELETED)?;
        let root = Arc::clone(&tree.root);
        let (path, found) = self.resolve(&root, &open.path)?;
        let action = match (open.disposition, found.is_some()) {
            (Disposition::Open | Disposition::Overwrite, false) => {
                return Err(NtStatus::OBJECT_NAME_NOT_FOUND);
            }
            (Disposition::Create, true) => return Err(NtStatus::OBJECT_NAME_COLLISION),
            (Disposition::Open | Disposition::OpenIf, true) => CreateAction::Opened,
            (Disposition::Overwrite | Disposition::OverwriteIf, true) => CreateAction::Overwritten,
            (Disposition::Supersede, true) => CreateAction::Superseded,
            (_, false) => CreateAction::Created,
        };
        let found = match found {
            None => {
                if open
                    .lease
                    .as_ref()
                    .is_some_and(|ask| self.leases.get(&ask.key).is_some())
                {
                    return Err(NtStatus::INVALID_PARAMETER);
                }
                None
            }
            Some(probe) => {
                let stat = self.fs.stat(&probe).map_err(status)?;
                match (open.shape, stat.kind) {
                    (Shape::Directory, FileKind::Regular) => {
                        return Err(NtStatus::NOT_A_DIRECTORY);
                    }
                    (Shape::File, FileKind::Directory) => {
                        return Err(NtStatus::FILE_IS_A_DIRECTORY);
                    }
                    _ => {}
                }
                if stat.kind == FileKind::Directory && action != CreateAction::Opened {
                    return Err(NtStatus::FILE_IS_A_DIRECTORY);
                }
                if let Some(ask) = &open.lease {
                    self.leases.begin(ask, file_key(stat.id))?;
                }
                Some((Arc::new(probe), stat))
            }
        };
        Ok(Opening {
            tree: tree_id,
            open,
            path,
            action,
            found,
        })
    }

    /// Carry `op` as far as it goes now, parking it where a lease holds it
    /// back.
    fn advance(&mut self, owner: Owner, op: Deferred<F::Node>, now: Duration64) {
        self.advance_from(owner, op, false, now);
    }

    fn advance_from(
        &mut self,
        owner: Owner,
        op: Deferred<F::Node>,
        announced: bool,
        now: Duration64,
    ) {
        let turn = match op {
            Deferred::Open(opening) => self.open_turn(owner, opening, now),
            Deferred::Close(closing) => self.close_turn(owner, closing, now),
            Deferred::Rename(renaming) => self.rename_turn(owner, renaming, now),
            Deferred::Link(linking) => self.link_turn(owner, linking, now),
        };
        match turn {
            Turn::Ended => {}
            Turn::Own(op) => self.park(owner, op, Vec::new(), announced, now),
            Turn::Rooms(op, rooms) => self.park(owner, op, rooms, announced, now),
        }
    }

    /// Park `op` on the session's own leases, or on `rooms`; a request is
    /// answered pending the first time, so its client waits as long as the
    /// lease holds it.
    fn park(
        &mut self,
        owner: Owner,
        op: Deferred<F::Node>,
        rooms: Vec<(Arc<F::Node>, LeaseLevel)>,
        announced: bool,
        now: Duration64,
    ) {
        let mut ids = Vec::new();
        for (node, within) in rooms {
            let fd = self.fs.descriptor(&node);
            let at = self
                .rooms
                .iter()
                .position(|room| room.within == within && self.fs.descriptor(&room.node) == fd);
            let at = if let Some(at) = at {
                at
            } else {
                self.next_room += 1;
                self.membership += 1;
                self.rooms.push(Room {
                    id: self.next_room,
                    node,
                    within,
                    since: now,
                    waiting: Vec::new(),
                });
                self.rooms.len() - 1
            };
            self.rooms[at].waiting.push(owner);
            ids.push(self.rooms[at].id);
        }
        if self.parked.try_reserve(1).is_err() {
            self.forget_rooms(owner);
            self.drop_deferred(op);
            self.end(owner, Err(NtStatus::INSUFFICIENT_RESOURCES));
            return;
        }
        if let (Owner::Request(token), false) = (owner, announced) {
            self.out.push(FromFiles::Pending { token });
        }
        let parked = Parked {
            op,
            rooms: ids,
            announced: true,
        };
        let _ = self.parked.try_insert(owner, parked);
    }

    /// Take `owner`'s operation off the shelf, off every room it waited on.
    fn unpark(&mut self, owner: Owner) -> Option<Parked<F::Node>> {
        let parked = self.parked.remove(&owner)?;
        self.forget_rooms(owner);
        Some(parked)
    }

    fn forget_rooms(&mut self, owner: Owner) {
        for room in &mut self.rooms {
            room.waiting.retain(|waiting| *waiting != owner);
        }
        let before = self.rooms.len();
        self.rooms.retain(|room| !room.waiting.is_empty());
        if self.rooms.len() != before {
            self.membership += 1;
        }
    }

    fn resume(&mut self, owner: Owner, now: Duration64) {
        if let Some(parked) = self.unpark(owner) {
            self.advance_from(owner, parked.op, parked.announced, now);
        }
    }

    /// The session's leases moved: what waited on them asks again, and the
    /// front's handle askings are answered once nothing is left to break.
    fn leases_moved(&mut self, now: Duration64) {
        let waiting: Vec<Owner> = self
            .parked
            .iter()
            .filter(|(_, parked)| parked.rooms.is_empty())
            .map(|(owner, _)| *owner)
            .collect();
        for owner in waiting {
            self.resume(owner, now);
        }
        self.settle_handle_breaks();
    }

    /// Break every lease of the session's on `file` but `spared` that caches
    /// more than `need` leaves, answering whether one still does.
    fn own_room(
        &mut self,
        file: FileKey,
        spared: Option<LeaseKey>,
        need: Need,
        now: Duration64,
    ) -> bool {
        let allowed = need.allows();
        let keys: Vec<LeaseKey> = self
            .leases
            .on(file)
            .filter(|key| Some(*key) != spared)
            .collect();
        let mut clear = true;
        for key in keys {
            let Some(state) = self.leases.get(&key).map(|lease| lease.state) else {
                continue;
            };
            if !exceeds(state, allowed) {
                continue;
            }
            if let Some(notice) = self.leases.break_to(&key, allowed, bound(now)) {
                self.tell(notice);
            }
            clear &= !self
                .leases
                .get(&key)
                .is_some_and(|lease| exceeds(lease.state, allowed));
        }
        clear
    }

    /// Tell a lease's client of its break; one it need not acknowledge has
    /// already dropped, and its kernel lease drops with it.
    fn tell(&mut self, notice: LeaseBreak) {
        let key = notice.key;
        let acknowledged = !notice.ack_required;
        self.out.push(FromFiles::Break { notice });
        if acknowledged {
            self.settle_anchor(&key);
        }
    }

    /// Bring `key`'s kernel lease down to the caching its client holds, and
    /// let go of the anchoring description once it holds none.
    fn settle_anchor(&mut self, key: &LeaseKey) {
        let Some(state) = self.leases.get(key).map(|lease| lease.state) else {
            return;
        };
        let level = kernel_level(state);
        let Some(slot) = self.leases.holder_mut(key) else {
            return;
        };
        let Some(anchor) = slot.as_mut() else {
            return;
        };
        if anchor.level == level {
            return;
        }
        if self.fs.lease(&anchor.node, level).is_ok() {
            anchor.level = level;
        }
        if level.is_none() {
            if let Some(anchor) = slot.take() {
                self.anchors.remove(&self.fs.descriptor(&anchor.node));
            }
        }
    }

    /// An open made, or begun, under `key` is gone: the lease's last lets its
    /// kernel lease go.
    fn release_lease(&mut self, key: &LeaseKey, made: bool) {
        let gone = if made {
            self.leases.closed(key)
        } else {
            self.leases.abandon(key)
        };
        if let Some(Some(anchor)) = gone {
            let _ = self.fs.lease(&anchor.node, LeaseLevel::NONE);
            self.anchors.remove(&self.fs.descriptor(&anchor.node));
        }
    }

    fn open_turn(
        &mut self,
        owner: Owner,
        mut opening: Box<Opening<F::Node>>,
        now: Duration64,
    ) -> Turn<F::Node> {
        let truncates = opening.action != CreateAction::Opened;
        let need = Need::of_open(opening.open.access, truncates);
        if let (Some((_, stat)), Some(need)) = (&opening.found, need) {
            let file = file_key(stat.id);
            let spared = opening.open.lease.as_ref().map(|ask| ask.key);
            if stat.kind == FileKind::Regular && !self.own_room(file, spared, need, now) {
                return Turn::Own(Deferred::Open(opening));
            }
        }
        let (node, how) = match self.open_node(&opening) {
            Ok(opened) => opened,
            Err(Errno::WouldBlock) => {
                let Some((probe, _)) = &opening.found else {
                    return self.fail_open(owner, &opening, Errno::WouldBlock);
                };
                let within = need.map_or(LeaseLevel::NONE, Need::room);
                let rooms = Vec::from([(Arc::clone(probe), within)]);
                return Turn::Rooms(Deferred::Open(opening), rooms);
            }
            Err(err) => return self.fail_open(owner, &opening, err),
        };
        let stat = match self.fs.stat(&node) {
            Ok(stat) => stat,
            Err(err) => return self.fail_open(owner, &opening, err),
        };
        if opening.found.is_none() {
            if let Some(ask) = &opening.open.lease {
                if let Err(status) = self.leases.begin(ask, file_key(stat.id)) {
                    self.unlink_made(opening.tree, &opening.path, &stat);
                    self.end(owner, Err(status));
                    return Turn::Ended;
                }
                // Begun now, so a failure from here on lets it go.
                opening.found = Some((Arc::clone(&node), stat));
            }
        }
        let (Owner::Request(token), Some(tree)) = (owner, self.trees.get(&opening.tree)) else {
            if opening.action == CreateAction::Created {
                self.unlink_made(opening.tree, &opening.path, &stat);
            }
            return self.fail_open(owner, &opening, Errno::NotFound);
        };
        let read_only = tree.access == TreeAccess::ReadOnly;
        let options = opening.open.options;
        let wants_maximal =
            options.intersects(OpenOptions::MAXIMUM_ALLOWED.with(OpenOptions::MAXIMAL_ACCESS));
        let root = Arc::clone(&tree.root);
        let maximal = wants_maximal.then(|| self.maximal(&root, &opening.path, read_only));
        let granted = match maximal {
            Some(maximal) if options.contains(OpenOptions::MAXIMUM_ALLOWED) => {
                opening.open.access.with(maximal)
            }
            _ => opening.open.access,
        };
        let opening = *opening;
        let admitting = Admitting {
            tree: opening.tree,
            handle: opening.open.handle,
            node,
            path: opening.path,
            stat,
            action: opening.action,
            granted,
            maximal: maximal.filter(|_| options.contains(OpenOptions::MAXIMAL_ACCESS)),
            disk_id: options.contains(OpenOptions::DISK_ID),
            delete_on_close: options.contains(OpenOptions::DELETE_ON_CLOSE),
            attributes: opening.open.attributes,
            lease: opening.open.lease,
            how,
        };
        let admit = FromFiles::Admit {
            token,
            key: file_key(stat.id),
            access: granted,
            share: opening.open.share,
            directory: stat.kind == FileKind::Directory,
        };
        if self.admitting.try_reserve(1).is_err() {
            self.abandon(&admitting);
            self.done(token, Err(NtStatus::INSUFFICIENT_RESOURCES));
            return Turn::Ended;
        }
        if self.admitting.try_insert(token, admitting).is_ok() {
            self.out.push(admit);
        }
        Turn::Ended
    }

    /// End an open refused before admission, letting go of the lease it
    /// began.
    fn fail_open(&mut self, owner: Owner, opening: &Opening<F::Node>, err: Errno) -> Turn<F::Node> {
        if let (Some(ask), Some(_)) = (&opening.open.lease, &opening.found) {
            self.release_lease(&ask.key, false);
        }
        self.end(owner, Err(status(err)));
        Turn::Ended
    }

    /// Open an opening's file as its access asks: made where its disposition
    /// makes it. An open that writes while asking to cache reads is opened
    /// to read too where the account may, so its description can hold the
    /// lease.
    fn open_node(&self, opening: &Opening<F::Node>) -> Result<(Arc<F::Node>, How), Errno> {
        let tree = self.trees.get(&opening.tree).ok_or(Errno::NotFound)?;
        let root = &tree.root;
        let Some((probe, stat)) = &opening.found else {
            let how = if opening.open.shape == Shape::Directory {
                How::CreateDirectory
            } else {
                How::CreateFile
            };
            return self
                .fs
                .open(root, &opening.path, how)
                .map(|node| (Arc::new(node), how));
        };
        let truncates = opening.action != CreateAction::Opened;
        let how = open_how(stat.kind, opening.open.access, truncates);
        let caches_reads = opening
            .open
            .lease
            .as_ref()
            .is_some_and(|ask| ask.state.contains(LeaseState::READ));
        match how {
            How::Probe => Ok((Arc::clone(probe), how)),
            How::Write if caches_reads => match self.fs.open(root, &opening.path, How::ReadWrite) {
                Ok(node) => Ok((Arc::new(node), How::ReadWrite)),
                Err(Errno::PermissionDenied) => self
                    .fs
                    .open(root, &opening.path, How::Write)
                    .map(|node| (Arc::new(node), How::Write)),
                Err(err) => Err(err),
            },
            how => self
                .fs
                .open(root, &opening.path, how)
                .map(|node| (Arc::new(node), how)),
        }
    }

    /// Remove a file an open made and could not finish.
    fn unlink_made(&self, tree: u32, path: &[u8], stat: &FileStat) {
        if let Some(tree) = self.trees.get(&tree) {
            let directory = stat.kind == FileKind::Directory;
            let _ = self.fs.unlink(&tree.root, path, directory, stat.id);
        }
    }

    /// Let go of an open the front will not finish: its lease, and a file it
    /// made.
    fn abandon(&mut self, admitting: &Admitting<F::Node>) {
        if let Some(ask) = &admitting.lease {
            self.release_lease(&ask.key, false);
        }
        if admitting.action == CreateAction::Created {
            self.unlink_made(admitting.tree, &admitting.path, &admitting.stat);
        }
    }

    /// Finish the open `token` once the front has answered its admission.
    fn open_finish(&mut self, token: Token, admitted: Result<(), NtStatus>, now: Duration64) {
        let Some(admitting) = self.admitting.remove(&token) else {
            self.done(token, Err(NtStatus::INVALID_PARAMETER));
            return;
        };
        if let Err(status) = admitted {
            self.abandon(&admitting);
            self.done(token, Err(status));
            return;
        }
        let result = self.finish(admitting, now);
        self.done(token, result);
    }

    fn finish(&mut self, admitting: Admitting<F::Node>, now: Duration64) -> FileResult {
        let Admitting {
            tree,
            handle,
            node,
            path,
            mut stat,
            action,
            granted,
            maximal,
            disk_id,
            delete_on_close,
            attributes,
            lease,
            how,
        } = admitting;
        let release = |files: &mut Self| {
            if let Some(ask) = &lease {
                files.release_lease(&ask.key, false);
            }
        };
        if matches!(action, CreateAction::Overwritten | CreateAction::Superseded) {
            if let Err(err) = self.fs.truncate(&node, 0) {
                release(self);
                return Err(status(err));
            }
        }
        if matches!(
            action,
            CreateAction::Created | CreateAction::Overwritten | CreateAction::Superseded
        ) && attributes.intersects(KEPT.without(FileAttributes::ARCHIVE))
        {
            // Attributes asked for at creation are kept where the format can.
            let dos = Dos {
                attributes: FileAttributes::from_bits(attributes.bits() & KEPT.bits()),
                created: None,
            };
            let _ = self.fs.set_attr(&node, DOS_KEY, &dos.encode());
        }
        if action != CreateAction::Opened {
            stat = match self.fs.stat(&node) {
                Ok(stat) => stat,
                Err(err) => {
                    release(self);
                    return Err(status(err));
                }
            };
        }
        let name = last_name(&path);
        let metadata = metadata(&self.fs, &node, &name, &stat);
        let directory = stat.kind == FileKind::Directory;
        let file = file_key(stat.id);
        let (_, writes) = how.data();
        if self.by_file.try_insert((file, handle)).is_err() {
            release(self);
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        let grant = match &lease {
            Some(ask) => match self.grant(ask, file, &node, how, directory) {
                Ok(grant) => Some(grant),
                Err(status) => {
                    self.by_file.remove(&(file, handle));
                    release(self);
                    return Err(status);
                }
            },
            None => None,
        };
        let held = Held {
            tree,
            node,
            path,
            id: stat.id,
            directory,
            delete_on_close,
            listing: ListState::default(),
            lease: lease.as_ref().map(|ask| ask.key),
            writes,
        };
        if self.opens.try_insert(handle, held).is_err() {
            self.by_file.remove(&(file, handle));
            if let Some(ask) = &lease {
                self.release_lease(&ask.key, true);
            }
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        self.leases_moved(now);
        Ok(FileAnswer::Opened(Opened {
            action,
            metadata,
            granted,
            maximal_access: maximal,
            disk_id: disk_id.then_some(DiskId {
                file: stat.id.node,
                volume: fold_volume(&stat.id.volume),
            }),
            lease: grant,
        }))
    }

    /// Record an open of `file` under `ask`, promoting the lease to the most
    /// the session's other opens of the file and the kernel leave: a lease
    /// never caches what another of the session's opens of the file would
    /// break in another process's, and rides on a kernel lease that holds
    /// another process off.
    fn grant(
        &mut self,
        ask: &LeaseAsk,
        file: FileKey,
        node: &Arc<F::Node>,
        how: How,
        directory: bool,
    ) -> Result<LeaseGrant, NtStatus> {
        let (state, breaking) = self
            .leases
            .get(&ask.key)
            .map(|lease| (lease.state, lease.breaking.is_some()))
            .ok_or(NtStatus::INVALID_PARAMETER)?;
        let asked = valid(ask.state);
        let mut granted = state;
        if !directory && !breaking && asked.contains(state) && asked != state {
            let room = self.own_cap(file, ask.key);
            let (reads, writes) = how.data();
            for candidate in GRANTABLE {
                let usable = asked.contains(candidate)
                    && room.contains(candidate)
                    && candidate.contains(state)
                    && candidate != state;
                if !usable {
                    continue;
                }
                match self.anchor(&ask.key, node, reads, writes, candidate) {
                    Ok(()) => {
                        granted = candidate;
                        break;
                    }
                    Err(Refusal::Lower) => {}
                    Err(Refusal::Stop) => break,
                }
            }
        }
        self.leases.opened(&ask.key, ask.state, granted)
    }

    /// What the session's opens of `file` not made under `key` leave a lease
    /// of `key` to cache: no write caching beside any, no caching at all
    /// beside one that writes.
    fn own_cap(&self, file: FileKey, key: LeaseKey) -> LeaseState {
        let mut room = LeaseState::ALL;
        for (_, handle) in self.by_file.range((file, 0)..=(file, Handle::MAX)) {
            let Some(held) = self.opens.get(handle) else {
                continue;
            };
            if held.lease == Some(key) {
                continue;
            }
            room = room.without(LeaseState::WRITE);
            if held.writes {
                return LeaseState::from_bits(0);
            }
        }
        room
    }

    /// Hold the kernel lease `caching` asks on a description of `key`'s that
    /// can carry it: its anchor where that can, else `node`, which becomes
    /// the anchor.
    fn anchor(
        &mut self,
        key: &LeaseKey,
        node: &Arc<F::Node>,
        reads: bool,
        writes: bool,
        caching: LeaseState,
    ) -> Result<(), Refusal> {
        let level = kernel_level(caching);
        let wants_write = caching.contains(LeaseState::WRITE);
        let carries = |r: bool, w: bool| r && (w || !wants_write);
        // Another process's open in the way may leave room for less; the
        // account not owning the file, or a volume holding no lease, leaves
        // none.
        let refused = |err: Errno| match err {
            Errno::Busy => Refusal::Lower,
            _ => Refusal::Stop,
        };
        let existing = self
            .leases
            .get(key)
            .and_then(|lease| lease.holder.as_ref())
            .filter(|anchor| carries(anchor.reads, anchor.writes))
            .map(|anchor| Arc::clone(&anchor.node));
        if let Some(existing) = existing {
            self.fs.lease(&existing, level).map_err(refused)?;
            if let Some(Some(anchor)) = self.leases.holder_mut(key) {
                anchor.level = level;
            }
            return Ok(());
        }
        if !carries(reads, writes) {
            return Err(Refusal::Lower);
        }
        self.fs.lease(node, level).map_err(refused)?;
        let fd = self.fs.descriptor(node);
        if self.anchors.try_insert(fd, *key).is_err() {
            let _ = self.fs.lease(node, LeaseLevel::NONE);
            return Err(Refusal::Stop);
        }
        let fresh = Anchor {
            node: Arc::clone(node),
            level,
            reads,
            writes,
        };
        let previous = self
            .leases
            .holder_mut(key)
            .and_then(|slot| slot.replace(fresh));
        if let Some(previous) = previous {
            let _ = self.fs.lease(&previous.node, LeaseLevel::NONE);
            self.anchors.remove(&self.fs.descriptor(&previous.node));
        }
        Ok(())
    }

    /// The client acknowledged a break of `key`.
    fn lease_ack(&mut self, token: Token, key: LeaseKey, state: LeaseState, now: Duration64) {
        let deadline = bound(now);
        match self.leases.ack(&key, state, deadline) {
            Ok(acked) => {
                self.done(token, Ok(FileAnswer::LeaseAcked(acked.state)));
                if let Some(notice) = acked.further {
                    self.tell(notice);
                }
                self.settle_anchor(&key);
                self.leases_moved(now);
            }
            Err(status) => self.done(token, Err(status)),
        }
    }

    /// Break the handle caching of the session's leases on `file`, then answer
    /// the front's asking `ticket` once none is held.
    fn break_handles(&mut self, file: FileKey, ticket: u64, now: Duration64) {
        let spared: Vec<LeaseKey> = self
            .admitting
            .values()
            .filter(|admitting| file_key(admitting.stat.id) == file)
            .filter_map(|admitting| admitting.lease.as_ref().map(|ask| ask.key))
            .collect();
        let keys: Vec<LeaseKey> = self
            .leases
            .on(file)
            .filter(|key| !spared.contains(key))
            .collect();
        let deadline = bound(now);
        for key in keys {
            let Some(state) = self.leases.get(&key).map(|lease| lease.state) else {
                continue;
            };
            if state.contains(LeaseState::HANDLE) {
                if let Some(notice) =
                    self.leases
                        .break_to(&key, state.without(LeaseState::HANDLE), deadline)
                {
                    self.tell(notice);
                }
            }
        }
        if self.handle_breaks.try_reserve(1).is_err() {
            self.out.push(FromFiles::HandlesBroken { ticket });
            return;
        }
        self.handle_breaks.push(HandleBreak {
            file,
            ticket,
            spared,
        });
        self.settle_handle_breaks();
    }

    fn settle_handle_breaks(&mut self) {
        let leases = &self.leases;
        let mut settled = Vec::new();
        self.handle_breaks.retain(|asked| {
            let held = leases.on(asked.file).any(|key| {
                !asked.spared.contains(&key)
                    && leases
                        .get(&key)
                        .is_some_and(|lease| lease.state.contains(LeaseState::HANDLE))
            });
            if !held {
                settled.push(asked.ticket);
            }
            held
        });
        for ticket in settled {
            self.out.push(FromFiles::HandlesBroken { ticket });
        }
    }

    /// The most the account may do with `path`.
    fn maximal(&self, root: &F::Node, path: &[u8], read_only: bool) -> Access {
        let mut access = Access::from_bits(0);
        if self.fs.may(root, path, Want::Read) {
            access = access.with(READ_RIGHTS).with(Access::EXECUTE);
        }
        if !read_only && self.fs.may(root, path, Want::Write) {
            access = access.with(WRITE_RIGHTS);
        }
        if !read_only && self.fs.may(root, parent(path), Want::Write) {
            access = access.with(Access::DELETE);
        }
        access
    }

    /// The path `share_path` names beneath `root`, each name matched exactly
    /// or else ignoring case, and what resolves it where its last name is
    /// there.
    fn resolve(
        &self,
        root: &F::Node,
        share_path: &SharePath,
    ) -> Result<(Vec<u8>, Option<F::Node>), NtStatus> {
        let exact = tairix_path(share_path)?;
        match self.fs.open(root, &exact, How::Probe) {
            Ok(found) => return Ok((exact, Some(found))),
            Err(Errno::NotFound) => {}
            Err(Errno::NotADirectory) => return Err(NtStatus::OBJECT_PATH_NOT_FOUND),
            Err(err) => return Err(status(err)),
        }
        let names: Vec<&str> = share_path.names().collect();
        let mut path = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let last = index + 1 == names.len();
            match (self.find(root, &path, name)?, last) {
                (Some(actual), _) => push_name(&mut path, &actual)?,
                (None, true) => {
                    push_name(&mut path, name)?;
                    return Ok((path, None));
                }
                (None, false) => return Err(NtStatus::OBJECT_PATH_NOT_FOUND),
            }
        }
        let found = self.fs.open(root, &path, How::Probe).map_err(path_status)?;
        Ok((path, Some(found)))
    }

    /// The name in the directory `dir` that is `name`, exactly or ignoring
    /// case.
    fn find(&self, root: &F::Node, dir: &[u8], name: &str) -> Result<Option<String>, NtStatus> {
        let mut candidate = Vec::from(dir);
        push_name(&mut candidate, name)?;
        match self.fs.open(root, &candidate, How::Probe) {
            Ok(_) => return Ok(Some(String::from(name))),
            Err(Errno::NotFound) => {}
            Err(Errno::NotADirectory) => return Err(NtStatus::OBJECT_PATH_NOT_FOUND),
            Err(err) => return Err(status(err)),
        }
        let directory = self
            .fs
            .open(root, dir, How::Directory)
            .map_err(path_status)?;
        let mut batch = Vec::new();
        let mut restart = true;
        loop {
            batch.clear();
            self.fs
                .list(&directory, restart, &mut batch)
                .map_err(status)?;
            restart = false;
            if batch.is_empty() {
                return Ok(None);
            }
            if let Some(found) = batch
                .drain(..)
                .find(|listed| tairix_unicode::eq_ignoring_case_bmp(&listed.name, name))
            {
                return Ok(Some(found.name));
            }
        }
    }

    /// Close an open, deleting its file where it was to be deleted on close.
    fn close(&mut self, owner: Owner, handle: Handle, want: bool, now: Duration64) {
        let Some(held) = self.opens.remove(&handle) else {
            self.end(owner, Err(NtStatus::FILE_CLOSED));
            return;
        };
        self.end_watch(handle, NtStatus::NOTIFY_CLEANUP);
        self.by_file.remove(&(file_key(held.id), handle));
        let metadata = if want {
            self.fs
                .stat(&held.node)
                .ok()
                .map(|stat| metadata(&self.fs, &held.node, &last_name(&held.path), &stat))
        } else {
            None
        };
        let root = match self.trees.get(&held.tree) {
            Some(tree) if held.delete_on_close => Arc::clone(&tree.root),
            _ => return self.closed(owner, held.lease, metadata, now),
        };
        self.advance(
            owner,
            Deferred::Close(Box::new(Closing {
                root,
                held,
                metadata,
            })),
            now,
        );
    }

    fn close_turn(
        &mut self,
        owner: Owner,
        closing: Box<Closing<F::Node>>,
        now: Duration64,
    ) -> Turn<F::Node> {
        let file = file_key(closing.held.id);
        if !self.own_room(file, closing.held.lease, Need::Name, now) {
            return Turn::Own(Deferred::Close(closing));
        }
        let held = &closing.held;
        // The handle closes whatever the deletion meets; a name that went
        // elsewhere meanwhile is left as it is.
        if self
            .fs
            .unlink(&closing.root, &held.path, held.directory, held.id)
            == Err(Errno::WouldBlock)
        {
            let rooms = Vec::from([(Arc::clone(&held.node), Need::Name.room())]);
            return Turn::Rooms(Deferred::Close(closing), rooms);
        }
        let Closing { held, metadata, .. } = *closing;
        self.closed(owner, held.lease, metadata, now);
        Turn::Ended
    }

    fn closed(
        &mut self,
        owner: Owner,
        lease: Option<LeaseKey>,
        metadata: Option<Metadata>,
        now: Duration64,
    ) {
        if let Some(key) = lease {
            self.release_lease(&key, true);
        }
        self.end(owner, Ok(FileAnswer::Closed(metadata)));
        self.leases_moved(now);
    }

    /// List the next entries of an open directory.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_CLOSED` for no such open, `STATUS_INVALID_PARAMETER` for
    /// one that is not a directory, `STATUS_INFO_LENGTH_MISMATCH` where not
    /// even the next entry fits, and the filesystem's refusal.
    fn list(&mut self, list: &List) -> FileResult {
        let held = self
            .opens
            .get_mut(&list.handle)
            .ok_or(NtStatus::FILE_CLOSED)?;
        if !held.directory {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        let state = &mut held.listing;
        if list.restart || !state.begun {
            *state = ListState {
                dots: 2,
                begun: true,
                ..ListState::default()
            };
        }
        let node = Arc::clone(&held.node);
        let mut entries = Vec::new();
        let mut used = 0;
        while let Some(next) = next_listed(&self.fs, &node, state)? {
            if !matches(&list.pattern, &next.name) {
                continue;
            }
            state.matched = true;
            let length = list.class.entry_len(&next.name);
            if used + length > list.max_bytes {
                state.pending.push_front(next);
                if entries.is_empty() {
                    return Err(NtStatus::INFO_LENGTH_MISMATCH);
                }
                break;
            }
            used += length;
            let child = entry_path(&next.name);
            let probe = match child.as_deref() {
                None => self.fs.open(&node, b"", How::Probe),
                Some(child) => self.fs.open(&node, child, How::Probe),
            };
            // A name gone since it was listed is left out.
            let Ok(probe) = probe else { continue };
            let Ok(stat) = self.fs.stat(&probe) else {
                continue;
            };
            entries.push(Entry {
                metadata: metadata(&self.fs, &probe, &next.name, &stat),
                name: next.name,
            });
            if list.single {
                break;
            }
        }
        let no_match = entries.is_empty() && state.reading == Reading::Exhausted && !state.matched;
        Ok(FileAnswer::Listing(Listing { entries, no_match }))
    }

    /// Change an open's file: a rename or a replacing link may wait on a
    /// lease, the rest is done at once.
    fn set(&mut self, token: Token, handle: Handle, change: Change, now: Duration64) {
        let owner = Owner::Request(token);
        match change {
            Change::Rename { to, replace } => match self.renaming(handle, &to, replace) {
                Ok(Some(renaming)) => {
                    self.advance(owner, Deferred::Rename(Box::new(renaming)), now);
                }
                Ok(None) => self.done(token, Ok(FileAnswer::Done)),
                Err(status) => self.done(token, Err(status)),
            },
            Change::Link { to, replace } => match self.linking(handle, &to, replace) {
                Ok(linking) => self.advance(owner, Deferred::Link(Box::new(linking)), now),
                Err(status) => self.done(token, Err(status)),
            },
            change => {
                let result = self.set_now(handle, &change);
                self.done(token, result);
            }
        }
    }

    /// The changes that wait on nothing.
    fn set_now(&mut self, handle: Handle, change: &Change) -> FileResult {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        let (node, directory) = (Arc::clone(&held.node), held.directory);
        match change {
            Change::Basic {
                created,
                accessed,
                written,
                attributes,
                ..
            } => {
                if accessed.is_some() || written.is_some() {
                    self.fs
                        .set_times(&node, *accessed, *written)
                        .map_err(status)?;
                }
                if created.is_some() || attributes.is_some() {
                    let mut dos = read_dos(&self.fs, &node);
                    if let Some(created) = created {
                        dos.created = Some(*created);
                    }
                    if let Some(attributes) = attributes {
                        dos.attributes = FileAttributes::from_bits(attributes.bits() & KEPT.bits());
                    }
                    self.fs
                        .set_attr(&node, DOS_KEY, &dos.encode())
                        .map_err(status)?;
                }
            }
            Change::Disposition(delete) => {
                if *delete && directory {
                    let mut names = Vec::new();
                    self.fs.list(&node, true, &mut names).map_err(status)?;
                    if !names.is_empty() {
                        return Err(NtStatus::DIRECTORY_NOT_EMPTY);
                    }
                }
                if let Some(held) = self.opens.get_mut(&handle) {
                    held.delete_on_close = *delete;
                }
            }
            Change::EndOfFile(size) => self.fs.truncate(&node, *size).map_err(status)?,
            Change::Allocation(size) => {
                // Storage is allocated as it is written; only an allocation
                // below the end shortens the file.
                let current = self.fs.stat(&node).map_err(status)?.size;
                if *size < current {
                    self.fs.truncate(&node, *size).map_err(status)?;
                }
            }
            Change::Rename { .. } | Change::Link { .. } => return Err(NtStatus::INVALID_PARAMETER),
        }
        Ok(FileAnswer::Done)
    }

    /// The rename of the open `handle` to `to`; none where the name is the
    /// open's own already.
    fn renaming(
        &self,
        handle: Handle,
        to: &SharePath,
        replace: bool,
    ) -> Result<Option<Renaming<F::Node>>, NtStatus> {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        let tree = self
            .trees
            .get(&held.tree)
            .ok_or(NtStatus::NETWORK_NAME_DELETED)?;
        let (resolved, found) = self.resolve(&tree.root, to)?;
        let target = match found {
            Some(found) => {
                let id = self.fs.stat(&found).map_err(status)?.id;
                Some((Arc::new(found), id))
            }
            None => None,
        };
        // A name that already names this file is a change of case, or
        // no change at all.
        let same = target.as_ref().is_some_and(|(_, id)| *id == held.id);
        let to = if same { tairix_path(to)? } else { resolved };
        if to == held.path {
            return Ok(None);
        }
        Ok(Some(Renaming {
            root: Arc::clone(&tree.root),
            tree: held.tree,
            source: Arc::clone(&held.node),
            id: held.id,
            lease: held.lease,
            from: held.path.clone(),
            to,
            replace: replace || same,
            target: target.filter(|_| !same),
        }))
    }

    fn rename_turn(
        &mut self,
        owner: Owner,
        renaming: Box<Renaming<F::Node>>,
        now: Duration64,
    ) -> Turn<F::Node> {
        let source_clear = self.own_room(file_key(renaming.id), renaming.lease, Need::Name, now);
        let target_clear = match &renaming.target {
            Some((_, id)) if renaming.replace => {
                self.own_room(file_key(*id), None, Need::Name, now)
            }
            _ => true,
        };
        if !(source_clear && target_clear) {
            return Turn::Own(Deferred::Rename(renaming));
        }
        match self.fs.rename(
            &renaming.root,
            &renaming.from,
            &renaming.to,
            renaming.replace,
        ) {
            Ok(()) => {}
            Err(Errno::WouldBlock) => {
                let mut rooms = Vec::from([(Arc::clone(&renaming.source), Need::Name.room())]);
                if let Some((target, _)) = &renaming.target {
                    rooms.push((Arc::clone(target), Need::Name.room()));
                }
                return Turn::Rooms(Deferred::Rename(renaming), rooms);
            }
            Err(err) => {
                self.end(owner, Err(status(err)));
                return Turn::Ended;
            }
        }
        // Opens beneath a moved directory move with it.
        let (from, to) = (&renaming.from, &renaming.to);
        for other in self
            .opens
            .values_mut()
            .filter(|other| other.tree == renaming.tree)
        {
            if other.path == *from {
                other.path.clone_from(to);
            } else if let Some(rest) = other.path.strip_prefix(from.as_slice()) {
                if rest.first() == Some(&b'/') {
                    let mut moved = to.clone();
                    moved.extend_from_slice(rest);
                    other.path = moved;
                }
            }
        }
        self.end(owner, Ok(FileAnswer::Done));
        Turn::Ended
    }

    /// A further name `to` for the open `handle`, replacing what it names
    /// where `replace` says.
    fn linking(
        &self,
        handle: Handle,
        to: &SharePath,
        replace: bool,
    ) -> Result<Linking<F::Node>, NtStatus> {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        let tree = self
            .trees
            .get(&held.tree)
            .ok_or(NtStatus::NETWORK_NAME_DELETED)?;
        let (new, found) = self.resolve(&tree.root, to)?;
        let target = match found {
            Some(_) if !replace => return Err(NtStatus::OBJECT_NAME_COLLISION),
            Some(found) => {
                let id = self.fs.stat(&found).map_err(status)?.id;
                Some((Arc::new(found), id))
            }
            None => None,
        };
        Ok(Linking {
            root: Arc::clone(&tree.root),
            existing: held.path.clone(),
            new,
            target,
        })
    }

    fn link_turn(
        &mut self,
        owner: Owner,
        mut linking: Box<Linking<F::Node>>,
        now: Duration64,
    ) -> Turn<F::Node> {
        if let Some((target, id)) = &linking.target {
            if !self.own_room(file_key(*id), None, Need::Name, now) {
                return Turn::Own(Deferred::Link(linking));
            }
            match self.fs.unlink(&linking.root, &linking.new, false, *id) {
                Ok(()) => {}
                Err(Errno::WouldBlock) => {
                    let rooms = Vec::from([(Arc::clone(target), Need::Name.room())]);
                    return Turn::Rooms(Deferred::Link(linking), rooms);
                }
                Err(err) => {
                    self.end(owner, Err(status(err)));
                    return Turn::Ended;
                }
            }
            linking.target = None;
        }
        let result = self
            .fs
            .link(&linking.root, &linking.existing, &linking.new)
            .map(|()| FileAnswer::Done)
            .map_err(status);
        self.end(owner, result);
        Turn::Ended
    }

    /// What a data operation on `handle` needs, with `target` for a copy.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_CLOSED` for no such open.
    pub fn route(
        &self,
        handle: Handle,
        target: Option<Handle>,
    ) -> Result<Route<F::Node>, NtStatus> {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        let tree = self
            .trees
            .get(&held.tree)
            .ok_or(NtStatus::NETWORK_NAME_DELETED)?;
        let target = match target {
            Some(target) => Some(Arc::clone(
                &self.opens.get(&target).ok_or(NtStatus::FILE_CLOSED)?.node,
            )),
            None => None,
        };
        Ok(Route {
            node: Arc::clone(&held.node),
            target,
            volume: tree.volume.clone(),
            read_only: tree.access == TreeAccess::ReadOnly,
            name: last_name(&held.path),
        })
    }
}

/// Perform an operation that only moves bytes, on the open `route` names.
///
/// # Errors
///
/// The filesystem's refusal; `STATUS_INVALID_PARAMETER` for an operation that
/// is not one of these.
pub fn data<F: Fs>(fs: &F, route: &Route<F::Node>, op: &FileOp) -> FileResult {
    let node = &*route.node;
    match op {
        FileOp::Read { offset, length, .. } => {
            let mut buf = Vec::new();
            buf.try_reserve_exact(*length as usize)
                .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
            buf.resize(*length as usize, 0);
            let mut read = 0;
            while read < buf.len() {
                let offset = offset.saturating_add(read as u64);
                match fs.read(node, offset, &mut buf[read..]).map_err(status)? {
                    0 => break,
                    n => read += n,
                }
            }
            buf.truncate(read);
            Ok(FileAnswer::Data(buf))
        }
        FileOp::Write { at, data, .. } => {
            let offset = match at {
                At::Offset(offset) => *offset,
                At::End => fs.stat(node).map_err(status)?.size,
            };
            let mut written = 0;
            while written < data.len() {
                let at = offset.saturating_add(written as u64);
                match fs.write(node, at, &data[written..]).map_err(status)? {
                    0 => return Err(NtStatus::DISK_FULL),
                    n => written += n,
                }
            }
            Ok(FileAnswer::Written(
                u32::try_from(written).map_err(|_| NtStatus::INVALID_PARAMETER)?,
            ))
        }
        FileOp::Flush { .. } => fs.sync(node).map(|()| FileAnswer::Done).map_err(status),
        FileOp::Stat { .. } => {
            let stat = fs.stat(node).map_err(status)?;
            Ok(FileAnswer::Metadata(metadata(fs, node, &route.name, &stat)))
        }
        FileOp::StatVolume { .. } => {
            let (unit, total_units, free_units, available_units) =
                fs.volume(node).map_err(status)?;
            let created = fs
                .stat(node)
                .map_or(Time64::UNIX_EPOCH, |stat| stat.times.created);
            Ok(FileAnswer::Volume(Volume {
                label: route.volume.label.clone(),
                serial: route.volume.serial,
                created,
                filesystem: route.volume.filesystem.clone(),
                unit,
                sector: unit.min(512),
                total_units,
                free_units,
                available_units,
                max_name: MAX_NAME,
                case_sensitive: false,
                sparse: true,
                read_only: route.read_only,
            }))
        }
        // Every file the worker writes may hold holes: sparseness is how its
        // formats keep data, not a mode.
        FileOp::SetSparse { .. } => Ok(FileAnswer::Done),
        FileOp::Zero { offset, end, .. } => zero(fs, node, *offset, *end),
        FileOp::Allocated {
            offset,
            length,
            max,
            ..
        } => allocated(fs, node, *offset, *length, *max),
        FileOp::Copy { chunks, .. } => {
            let target = route.target.as_deref().ok_or(NtStatus::FILE_CLOSED)?;
            copy(fs, node, target, chunks)
        }
        _ => Err(NtStatus::INVALID_PARAMETER),
    }
}

/// The open an operation names first; none for one naming no open.
const fn handle_of(op: &FileOp) -> Option<Handle> {
    Some(match op {
        FileOp::Close { handle, .. }
        | FileOp::Read { handle, .. }
        | FileOp::Write { handle, .. }
        | FileOp::Flush { handle }
        | FileOp::Stat { handle }
        | FileOp::StatVolume { handle }
        | FileOp::Set { handle, .. }
        | FileOp::Lock { handle, .. }
        | FileOp::Unlock { handle, .. }
        | FileOp::SetSparse { handle, .. }
        | FileOp::Zero { handle, .. }
        | FileOp::Allocated { handle, .. }
        | FileOp::Notify { handle, .. } => *handle,
        FileOp::List(list) => list.handle,
        FileOp::Open(open) => open.handle,
        FileOp::Copy { source, .. } => *source,
        FileOp::LeaseAck { .. } => return None,
    })
}

/// Zero `offset..end`, deallocating where the format can.
fn zero<F: Fs>(fs: &F, node: &F::Node, offset: u64, end: u64) -> FileResult {
    if end <= offset {
        return Ok(FileAnswer::Done);
    }
    match fs.punch(node, offset, end - offset) {
        Ok(()) => return Ok(FileAnswer::Done),
        Err(Errno::NotSupported) => {}
        Err(err) => return Err(status(err)),
    }
    // A format without holes has its data zeroed, though only within the file:
    // past the end there is nothing to zero.
    let size = fs.stat(node).map_err(status)?.size;
    let end = end.min(size);
    let zeros = [0u8; 4096];
    let mut at = offset;
    while at < end {
        let len = usize::try_from((end - at).min(zeros.len() as u64)).unwrap_or(zeros.len());
        let written = fs.write(node, at, &zeros[..len]).map_err(status)?;
        if written == 0 {
            return Err(NtStatus::DISK_FULL);
        }
        at += written as u64;
    }
    Ok(FileAnswer::Done)
}

/// The ranges of `offset..offset + length` holding data, at most `max`.
fn allocated<F: Fs>(fs: &F, node: &F::Node, offset: u64, length: u64, max: usize) -> FileResult {
    let end = offset.saturating_add(length);
    let mut ranges = Vec::new();
    let mut at = offset;
    while at < end && ranges.len() < max {
        let Some(start) = fs.region(node, at, true).map_err(status)? else {
            break;
        };
        if start >= end {
            break;
        }
        let stop = fs
            .region(node, start, false)
            .map_err(status)?
            .unwrap_or(end)
            .min(end);
        if stop <= start {
            break;
        }
        ranges
            .try_reserve(1)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        ranges.push((start, stop - start));
        at = stop;
    }
    Ok(FileAnswer::Ranges(ranges))
}

/// Copy `chunks` from `source` to `target`, stopping at the first that fails.
fn copy<F: Fs>(fs: &F, source: &F::Node, target: &F::Node, chunks: &[Chunk]) -> FileResult {
    let mut copied = Copied {
        chunks: 0,
        partial: 0,
        total: 0,
    };
    let mut buf = Vec::new();
    for chunk in chunks {
        let length = chunk.length as usize;
        buf.clear();
        buf.try_reserve_exact(length)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        buf.resize(length, 0);
        let mut read = 0;
        while read < length {
            match fs
                .read(
                    source,
                    chunk.source.saturating_add(read as u64),
                    &mut buf[read..],
                )
                .map_err(status)?
            {
                0 => break,
                n => read += n,
            }
        }
        let mut written = 0;
        while written < read {
            match fs.write(
                target,
                chunk.target.saturating_add(written as u64),
                &buf[written..read],
            ) {
                Ok(0) | Err(_) => break,
                Ok(n) => written += n,
            }
        }
        copied.total += written as u64;
        if written < length {
            copied.partial = u32::try_from(written).unwrap_or(u32::MAX);
            break;
        }
        copied.chunks += 1;
    }
    Ok(FileAnswer::Copied(copied))
}

/// The next name a listing answers: `.` and `..`, then the directory's own.
fn next_listed<F: Fs>(
    fs: &F,
    node: &F::Node,
    state: &mut ListState,
) -> Result<Option<Listed>, NtStatus> {
    if state.dots > 0 {
        let name = if state.dots == 2 { "." } else { ".." };
        state.dots -= 1;
        return Ok(Some(Listed {
            name: String::from(name),
            kind: FileKind::Directory,
        }));
    }
    if let Some(next) = state.pending.pop_front() {
        return Ok(Some(next));
    }
    if state.reading == Reading::Exhausted {
        return Ok(None);
    }
    let mut batch = Vec::new();
    fs.list(node, state.reading == Reading::NotStarted, &mut batch)
        .map_err(status)?;
    if batch.is_empty() {
        state.reading = Reading::Exhausted;
        return Ok(None);
    }
    state.reading = Reading::Partly;
    state.pending.extend(batch);
    Ok(state.pending.pop_front())
}

/// The path `.`, `..` or a child of a listed directory is opened by, from it:
/// none for the directory itself.
fn entry_path(name: &str) -> Option<Vec<u8>> {
    match name {
        "." => None,
        ".." => Some(Vec::from(&b".."[..])),
        name => Some(Vec::from(name.as_bytes())),
    }
}

/// Metadata as every class is made from it.
fn metadata<F: Fs>(fs: &F, node: &F::Node, name: &str, stat: &FileStat) -> Metadata {
    let dos = read_dos(fs, node);
    let directory = stat.kind == FileKind::Directory;
    let mut attributes = dos.attributes;
    if directory {
        attributes = attributes.with(FileAttributes::DIRECTORY);
    }
    if name.starts_with('.') && name != "." && name != ".." {
        attributes = attributes.with(FileAttributes::HIDDEN);
    }
    if attributes.bits() == 0 {
        attributes = FileAttributes::NORMAL;
    }
    Metadata {
        created: dos.created.unwrap_or(stat.times.created),
        accessed: stat.times.accessed,
        written: stat.times.modified,
        changed: stat.times.changed,
        size: stat.size,
        allocation: stat.allocated,
        attributes,
        file_id: stat.id.node,
        volume: fold_volume(&stat.id.volume),
        links: stat.nlink,
        delete_pending: false,
        owner: stat.uid,
        group: stat.gid,
        // The mode's permission bits are what a security descriptor is made
        // from; the type bits above them are not.
        mode: u16::try_from(stat.mode & 0o7777).unwrap_or(0),
    }
}

/// What a client set on a node beyond what its format keeps.
fn read_dos<F: Fs>(fs: &F, node: &F::Node) -> Dos {
    let mut buf = [0u8; Dos::LEN];
    match fs.attr(node, DOS_KEY, &mut buf) {
        Ok(Some(len)) => buf.get(..len).and_then(Dos::decode).unwrap_or_default(),
        _ => Dos::default(),
    }
}

/// A volume's 16-byte identity folded into the 64 bits SMB carries.
fn fold_volume(volume: &[u8; 16]) -> u64 {
    let (low, high) = volume.split_at(8);
    let low = u64::from_le_bytes(low.try_into().unwrap_or([0; 8]));
    let high = u64::from_le_bytes(high.try_into().unwrap_or([0; 8]));
    low ^ high
}

/// How an existing node is opened for `access`.
fn open_how(kind: FileKind, access: Access, truncates: bool) -> How {
    if kind == FileKind::Directory {
        return if access.contains(Access::READ_DATA) {
            How::Directory
        } else {
            How::Probe
        };
    }
    let reads = access.intersects(Access::READ_DATA.with(Access::EXECUTE));
    let writes = truncates || access.intersects(Access::WRITE_DATA.with(Access::APPEND_DATA));
    match (reads, writes) {
        (true, true) => How::ReadWrite,
        (true, false) => How::Read,
        (false, true) => How::Write,
        (false, false) => How::Probe,
    }
}

/// A share path spelled as TAIRiX spells it beneath a folder.
fn tairix_path(path: &SharePath) -> Result<Vec<u8>, NtStatus> {
    let mut out = Vec::new();
    for name in path.names() {
        push_name(&mut out, name)?;
    }
    Ok(out)
}

fn push_name(path: &mut Vec<u8>, name: &str) -> Result<(), NtStatus> {
    path.try_reserve(name.len() + 1)
        .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name.as_bytes());
    Ok(())
}

/// The directory a path lies in.
fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|&byte| byte == b'/')
        .map_or(&b""[..], |at| &path[..at])
}

/// A path's last name, the empty string for a folder's own root.
fn last_name(path: &[u8]) -> String {
    let start = path
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(0, |at| at + 1);
    String::from(core::str::from_utf8(&path[start..]).unwrap_or(""))
}

/// The status an error on a path's own parent comes to.
fn path_status(err: Errno) -> NtStatus {
    match err {
        Errno::NotFound | Errno::NotADirectory => NtStatus::OBJECT_PATH_NOT_FOUND,
        err => status(err),
    }
}

/// The status a filesystem refusal comes to.
#[must_use]
pub fn status(err: Errno) -> NtStatus {
    match err {
        Errno::NotFound | Errno::Stale => NtStatus::OBJECT_NAME_NOT_FOUND,
        Errno::AlreadyExists => NtStatus::OBJECT_NAME_COLLISION,
        Errno::PermissionDenied | Errno::Declined => NtStatus::ACCESS_DENIED,
        Errno::NotADirectory => NtStatus::NOT_A_DIRECTORY,
        Errno::IsADirectory => NtStatus::FILE_IS_A_DIRECTORY,
        Errno::NotEmpty => NtStatus::DIRECTORY_NOT_EMPTY,
        Errno::NoSpace | Errno::LimitExceeded => NtStatus::DISK_FULL,
        Errno::ReadOnly => NtStatus::MEDIA_WRITE_PROTECTED,
        Errno::LengthOutOfRange => NtStatus::NAME_TOO_LONG,
        Errno::CrossVolume => NtStatus::NOT_SAME_DEVICE,
        Errno::NotSupported | Errno::NotImplemented => NtStatus::NOT_SUPPORTED,
        Errno::OutOfMemory => NtStatus::INSUFFICIENT_RESOURCES,
        Errno::Busy => NtStatus::SHARING_VIOLATION,
        Errno::TimedOut => NtStatus::IO_TIMEOUT,
        Errno::LinkLoop => NtStatus::OBJECT_PATH_NOT_FOUND,
        Errno::TooManyLinks => NtStatus::TOO_MANY_LINKS,
        _ => NtStatus::IO_DEVICE_ERROR,
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
