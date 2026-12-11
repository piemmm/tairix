//! What the server engine asks of the program serving a session's files, and
//! what that program answers (`plans/SHARING.md` §5).
//!
//! Every operation is SMB's own, decoded and validated by the engine: a path
//! is a [`SharePath`] beneath the tree's folder, a handle is the engine's own
//! number for an open, and nothing a client sent reaches the answering program
//! unchecked. That program maps each operation onto its filesystem as the
//! session's account and answers in these terms, or with the [`NtStatus`] that
//! says why not; the engine encodes the reply.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::Time64;
use tairix_util::flags;

use crate::file::create::{Access, CreateAction, DiskId, Disposition, ShareAccess};
pub use crate::file::dir::ListClass;
use crate::file::lease::{LeaseKey, LeaseState, LeaseVersion};
use crate::file::name::SharePath;
pub use crate::file::notify::{Change as Noticed, NotifyFilter};
use crate::file::FileAttributes;
use crate::status::NtStatus;

/// The engine's number for an open, unique on its connection for the open's
/// life.
pub type Handle = u64;

/// What an open must be.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Shape {
    /// Either.
    Any,
    /// A directory.
    Directory,
    /// Not a directory.
    File,
}

flags! {
    /// How an open is made, and what it answers beyond the open itself.
    pub struct OpenOptions(u8) {
        /// The client asked for whatever the most is.
        const MAXIMUM_ALLOWED = 0x01;
        /// Delete the object when this open closes.
        const DELETE_ON_CLOSE = 0x02;
        /// Writes reach storage before they complete.
        const WRITE_THROUGH = 0x04;
        /// Answer the most the account may do with the object.
        const MAXIMAL_ACCESS = 0x08;
        /// Answer the object's on-disk identity.
        const DISK_ID = 0x10;
    }
}

/// The lease a create asks for (MS-SMB2 §2.2.13.2.8, §2.2.13.2.10).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LeaseAsk {
    /// The client's key for the lease, shared by every open it caches.
    pub key: LeaseKey,
    /// The caching asked for.
    pub state: LeaseState,
    /// The lease on the parent directory a new lease records.
    pub parent: Option<LeaseKey>,
    /// The epoch a new lease starts from; `0` in the first version.
    pub epoch: u16,
    /// The context it was asked in, which its answer and breaks keep.
    pub version: LeaseVersion,
}

/// The lease an open holds once made: whatever the asking open's lease now
/// stands at, which may be none.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LeaseGrant {
    /// The caching held.
    pub state: LeaseState,
    /// The lease's epoch.
    pub epoch: u16,
    /// The parent directory's lease the lease recorded when it was made.
    pub parent: Option<LeaseKey>,
    /// A break of it is under way.
    pub breaking: bool,
}

/// Open or create the object at a path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Open {
    /// The number the open is known by from now on.
    pub handle: Handle,
    /// Where, beneath the tree's folder; the root for the folder itself.
    pub path: SharePath,
    /// Whether to open, create, or replace.
    pub disposition: Disposition,
    /// What the object must be.
    pub shape: Shape,
    /// The access asked for, generic rights already mapped; on a read-only
    /// tree it holds no right to change anything.
    pub access: Access,
    /// What other opens may do meanwhile.
    pub share: ShareAccess,
    /// How the open is made, and what it answers.
    pub options: OpenOptions,
    /// The attributes of an object this creates.
    pub attributes: FileAttributes,
    /// The bytes to reserve for a file this creates or replaces.
    pub allocation: Option<u64>,
    /// The lease asked for, if any.
    pub lease: Option<LeaseAsk>,
}

/// An object's metadata, as every information class is made from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Metadata {
    /// When it was created.
    pub created: Time64,
    /// When it was last read.
    pub accessed: Time64,
    /// When its data was last written.
    pub written: Time64,
    /// When it last changed at all.
    pub changed: Time64,
    /// Its size in bytes.
    pub size: u64,
    /// The bytes allocated to it.
    pub allocation: u64,
    /// Its attributes, `DIRECTORY` among them for a directory.
    pub attributes: FileAttributes,
    /// Its identity within its volume.
    pub file_id: u64,
    /// Its volume's serial number.
    pub volume: u64,
    /// The names it has.
    pub links: u32,
    /// Whether it is to be deleted when its last open closes.
    pub delete_pending: bool,
    /// Its owner, group and permission bits, which its security descriptor
    /// is made from.
    pub owner: u32,
    /// Its group.
    pub group: u32,
    /// Its permission bits.
    pub mode: u16,
}

impl Metadata {
    /// Whether it is a directory.
    #[must_use]
    pub const fn is_directory(&self) -> bool {
        self.attributes.contains(FileAttributes::DIRECTORY)
    }
}

/// An open made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Opened {
    /// What the open did.
    pub action: CreateAction,
    /// The object, as it stands after the open.
    pub metadata: Metadata,
    /// The access the open holds: what was asked, or the most for
    /// [`OpenOptions::MAXIMUM_ALLOWED`].
    pub granted: Access,
    /// The most the account may do with the object, when it was asked.
    pub maximal_access: Option<Access>,
    /// The object's on-disk identity, when it was asked.
    pub disk_id: Option<DiskId>,
    /// The lease, exactly when one was asked.
    pub lease: Option<LeaseGrant>,
}

/// One entry of a directory listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// Its name.
    pub name: String,
    /// Its metadata.
    pub metadata: Metadata,
}

/// List the next entries of an open directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct List {
    /// The directory.
    pub handle: Handle,
    /// The pattern names must match (`*`, `?` and the DOS wildcards),
    /// compared ignoring case.
    pub pattern: String,
    /// Whether to start again from the first entry.
    pub restart: bool,
    /// Whether to answer at most one entry.
    pub single: bool,
    /// The class the entries are written in, which sizes them.
    pub class: ListClass,
    /// The most bytes the written entries may take: the answer stops before
    /// the entry that would pass it, measured with [`ListClass::entry_len`],
    /// and is [`NtStatus::INFO_LENGTH_MISMATCH`] where not even the next
    /// entry fits.
    pub max_bytes: usize,
}

/// Entries listed, in order. None at all means the listing has ended.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Listing {
    /// The entries.
    pub entries: Vec<Entry>,
    /// Whether the pattern matched nothing at all since the listing began,
    /// rather than the listing having ended.
    pub no_match: bool,
}

/// A change made through an open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    /// Set times and attributes; `None` leaves one as it is.
    Basic {
        /// When it was created.
        created: Option<Time64>,
        /// When it was last read.
        accessed: Option<Time64>,
        /// When its data was last written.
        written: Option<Time64>,
        /// When it last changed.
        changed: Option<Time64>,
        /// Its attributes.
        attributes: Option<FileAttributes>,
    },
    /// Move it to another path beneath the tree's folder.
    Rename {
        /// Where.
        to: SharePath,
        /// Whether to replace an object already there.
        replace: bool,
    },
    /// Give it another name beneath the tree's folder.
    Link {
        /// Where.
        to: SharePath,
        /// Whether to replace an object already there.
        replace: bool,
    },
    /// Delete it, or not, when its last open closes.
    Disposition(bool),
    /// Set its size.
    EndOfFile(u64),
    /// Set the bytes allocated to it.
    Allocation(u64),
}

/// A byte range locked, or to be.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LockRange {
    /// Where it starts.
    pub offset: u64,
    /// How long it is; zero locks nothing but still conflicts as a point.
    pub length: u64,
    /// Whether no other open may lock any of it.
    pub exclusive: bool,
}

/// One range of a server-side copy.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Chunk {
    /// Where to read from in the source.
    pub source: u64,
    /// Where to write in the target.
    pub target: u64,
    /// How many bytes.
    pub length: u32,
}

/// Where a write goes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum At {
    /// At this offset.
    Offset(u64),
    /// At the end, wherever it is when the write lands.
    End,
}

/// An operation the engine asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileOp {
    /// Open or create.
    Open(Open),
    /// Close an open, answering the object's metadata as it closed when
    /// `metadata` asks.
    Close {
        /// The open.
        handle: Handle,
        /// Whether to answer the metadata.
        metadata: bool,
    },
    /// Read.
    Read {
        /// The open.
        handle: Handle,
        /// Where.
        offset: u64,
        /// How many bytes at most.
        length: u32,
    },
    /// Write.
    Write {
        /// The open.
        handle: Handle,
        /// Where.
        at: At,
        /// The bytes.
        data: Vec<u8>,
    },
    /// Bring what was written to storage.
    Flush {
        /// The open.
        handle: Handle,
    },
    /// List a directory.
    List(List),
    /// Answer an object's metadata.
    Stat {
        /// The open.
        handle: Handle,
    },
    /// Answer the volume the tree lies on.
    StatVolume {
        /// An open on it.
        handle: Handle,
    },
    /// Change an object.
    Set {
        /// The open.
        handle: Handle,
        /// What to change.
        change: Change,
    },
    /// Lock ranges, all or none; wait for a conflicting lock to go when
    /// `wait` says, which only a single range may.
    Lock {
        /// The open.
        handle: Handle,
        /// The ranges.
        ranges: Vec<LockRange>,
        /// Whether to wait.
        wait: bool,
    },
    /// Unlock ranges this open locked, each exactly as it was locked.
    Unlock {
        /// The open.
        handle: Handle,
        /// The ranges, by offset and length.
        ranges: Vec<(u64, u64)>,
    },
    /// Mark a file sparse, or not.
    SetSparse {
        /// The open.
        handle: Handle,
        /// Whether it is to be sparse.
        sparse: bool,
    },
    /// Zero a byte range, deallocating what can be.
    Zero {
        /// The open.
        handle: Handle,
        /// Where it starts.
        offset: u64,
        /// Where it ends, exclusive.
        end: u64,
    },
    /// Answer which ranges of a file hold data.
    Allocated {
        /// The open.
        handle: Handle,
        /// Where to start looking.
        offset: u64,
        /// How far to look.
        length: u64,
        /// The most ranges to answer.
        max: usize,
    },
    /// Copy ranges from one open to another on the same session.
    Copy {
        /// The open read.
        source: Handle,
        /// The open written.
        target: Handle,
        /// The ranges, in order.
        chunks: Vec<Chunk>,
    },
    /// Acknowledge a lease break, keeping `state` at most.
    LeaseAck {
        /// The lease.
        key: LeaseKey,
        /// The caching kept.
        state: LeaseState,
    },
    /// Watch a directory, answering once it has changed.
    Notify {
        /// The directory's open.
        handle: Handle,
        /// What to report.
        filter: NotifyFilter,
        /// Whether changes anywhere beneath it count.
        tree: bool,
        /// The most output the answer may carry.
        length: u32,
    },
}

/// What a copy wrote: whole chunks, and the bytes of the last.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Copied {
    /// How many chunks were written whole.
    pub chunks: u32,
    /// How many bytes of the chunk after them were written.
    pub partial: u32,
    /// The bytes written in all.
    pub total: u64,
}

/// A volume's description.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Volume {
    /// Its label.
    pub label: String,
    /// Its serial number.
    pub serial: u32,
    /// When it was created.
    pub created: Time64,
    /// Its filesystem's name.
    pub filesystem: String,
    /// Bytes in one allocation unit.
    pub unit: u32,
    /// Bytes in one sector.
    pub sector: u32,
    /// Allocation units in all.
    pub total_units: u64,
    /// Allocation units free.
    pub free_units: u64,
    /// Allocation units the account may still use.
    pub available_units: u64,
    /// The longest name, in UTF-16 units.
    pub max_name: u32,
    /// Whether names are compared exactly.
    pub case_sensitive: bool,
    /// Whether files may be sparse.
    pub sparse: bool,
    /// Whether it is read-only.
    pub read_only: bool,
}

/// What an operation came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileAnswer {
    /// An open made.
    Opened(Opened),
    /// Closed, with the metadata asked for.
    Closed(Option<Metadata>),
    /// Bytes read; fewer than asked at the end of the file.
    Data(Vec<u8>),
    /// Bytes written.
    Written(u32),
    /// Entries listed.
    Listing(Listing),
    /// An object's metadata.
    Metadata(Metadata),
    /// A volume's description.
    Volume(Volume),
    /// The ranges holding data, in order.
    Ranges(Vec<(u64, u64)>),
    /// What a copy wrote.
    Copied(Copied),
    /// A lease break acknowledged, the lease now at this state.
    LeaseAcked(LeaseState),
    /// What changed in a watched directory, in order.
    Changes(Vec<Noticed>),
    /// Done, with nothing to answer.
    Done,
}

/// The answer to an operation: what it came to, or why not.
pub type FileResult = Result<FileAnswer, NtStatus>;
