//! The runtime volume attach/detach service (`plans/DEVICES.md` D3b,
//! `plans/FSSERVE.md` FSS5).
//!
//! The production [`VolumeService`] behind the `volume_attach` /
//! `volume_detach` syscalls: it connects the kernel blkio client to the
//! block-service endpoint + shared window a user-space block driver serves
//! (the USB mass-storage per-LUN nodes), windows the probed partition
//! extent, and publishes a volume node its format's user-space filesystem
//! driver binds. When that driver serves the volume (`volume_serve`), the
//! kernel's proxy for it is mounted under its `/Storage/<name>` catalog view
//! location with the removable-media flags, and the volume's stable identity
//! is published into the volume forest so `id::<volume-id>/…` paths resolve.
//! Detach reverses it: flush, unmount, unregister, unpublish — failing closed
//! (the volume stays attached) rather than discarding uncommitted data or a
//! node a descriptor holds.
//!
//! The syscall layer has already verified `CAP_FS_MOUNT` and the caller's
//! endpoint/window resource grants; this service re-validates everything
//! against live state and audits every attach/detach decision with a
//! stable event id (the drives.md `fs.hotplug.root_{added,removed}`
//! events; root publication itself flows through the shared
//! `publish_volume_identity` definition in `crate::system_mount`).
//!
//! An attach, recovery, serve or detach parks on device I/O or orders against
//! one that does, so each runs under its *device's* own sleeping lock
//! (`DeviceSlot`): the volumes of one disk
//! take its one client in turn and never interleave a half-built volume,
//! while a disk that stops answering holds up only the volumes that live on
//! it. What concerns every device is settled atomically where it lives — a
//! volume's key and catalog name as it enters the registry, and again in the
//! volume forest and the mount table as it is served, and a volume another
//! operation is building, recovering or retracting by that operation's claim
//! on its registry entry — never by one device's lock held over another's.
//! The attached-volume registry itself lives behind a
//! spin lock so the surprise-removal path can walk it from the
//! endpoint-teardown context without parking.
//!
//! # Surprise removal (`plans/DEVICES.md` D4)
//!
//! Every attach threads the device through a
//! [`JournaledBlock`], so the volume carries a bounded [`RetainedWrites`]
//! journal of the writes the device has accepted since its last committed
//! flush. The service implements
//! [`tairix_kernel_core::callreg::EndpointVanishObserver`]: when a
//! volume's serving block driver dies (the stick was yanked and the HCD
//! retracted its nodes), the vanished endpoint drives the transition —
//!
//! * **clean** (nothing uncommitted): the volume is simply retracted —
//!   unmounted, unregistered, unpublished — with one audit event; no
//!   drama (drives.md §10). A descriptor held across it answers stale.
//! * **dirty**: the volume enters *unavailable-dirty* — the root, alias,
//!   and mount stay visible but every operation, a held descriptor's
//!   included, fails closed with a typed device fault (the dead endpoint
//!   guarantees it), the retained write set is kept for the verified
//!   re-insert replay or an explicit force-discard, and the event records
//!   how many bytes are held.
//! * **lost** (retention was abandoned under the budget/pressure gate, or
//!   a failed write left the medium state unknown): *unavailable-lost*,
//!   and the event says so — uncommitted data existed that is not held.
//!
//! A plain `volume_detach` of an unavailable volume is refused: discarding
//! the retained set is the deliberate, separately-audited **force-unmount**
//! (`plans/DEVICES.md` D4b), never an implicit side effect. A force detach
//! (`DetachMode::Force`, or `DetachMode::Lost` of a volume recorded lost)
//! still commits a healthy volume cleanly when it can; only when nothing can
//! be committed — the volume is unavailable, or its flush fails — does it
//! discard the retained set, logging the deliberate data loss with its own
//! event id.
//!
//! A plain detach is also refused while a descriptor holds one of the
//! volume's nodes, or a bind stands within the volume. A force detach revokes
//! the descriptors — the driver completing each deletion they deferred — so a
//! revoked descriptor answers stale, and withdraws the binds within the
//! volume first, as a medium that leaves does.
//!
//! # Verified re-insert (`plans/DEVICES.md` D4c)
//!
//! An attach whose probed identity (`lib/fsprobe`) matches an unavailable
//! volume of that identity is a **re-insert** and is recovered in place
//! rather than re-attached as a duplicate. The candidates are the unavailable
//! volumes of its identity, narrowed to the one whose device the medium's
//! states it is, where it states one; of two or more none is recovered, and
//! the medium attaches afresh, read-only, so no write of its own strands
//! theirs. The journal carries a dual-acceptance
//! shadow of the volume's mutation-evidence window (the region any
//! foreign mutation must rewrite: the `ARXFS` superblock ring, the ext4
//! superblock, the FAT32 boot+`FSInfo` head — honestly weaker for weaker
//! formats), seeded at attach and maintained on every write. When the
//! re-read window proves non-mutation — every evidence block equals its
//! last-committed or latest shadow copy — and the device states the identity
//! the volume's device stated (`Block::device_identity`), the retained writes
//! are replayed, the device cache committed, and the volume returns to full
//! service under its original mount, name, and published root. Proven
//! unmutated on a device that proves nothing — none stated, or another's — the
//! medium may be a lookalike: the volume returns **read-only** with its writes
//! held until it is answered for — by the mount authority, or for a removable
//! device's volume by the user at the seat — whether to write them to it or
//! discard them (`volume_replay.rs`), and nothing is written unasked. Any doubt
//! (foreign mutation, a moved extent, abandoned retention, a replay or
//! flush failure) fails closed: the volume returns **read-only** in the
//! *recovery-conflict* state with the retained set still held for
//! explicit salvage or the audited force-discard — never a silent merge.
//! Either way the volume returns under a fresh registration, so a
//! descriptor held across the removal answers stale.
//!
//! # Twins (`docs/src/filesystem/drives.md` §8)
//!
//! Media formatted alike carry one identity. Each attachment is published
//! under a key of its own — the identity while no attached volume holds it,
//! else a twin key derived from the identity and the attachment's handle — so
//! `id::` of an identity names the volume attached first, and a twin asking a
//! name a volume of its identity holds is shown under that name with `_<n>`.
//! Key and name are decided under the registry guard as the volume enters.
//! The same medium attached again, an extent meeting one a volume still on
//! its device is served over, is refused busy.
//!
//! # Titles (`docs/src/filesystem/drives.md` §8)
//!
//! A retitle writes the label a volume's filesystem records through its
//! driver, under the volume's claim: a disk image's owner retitles it, the
//! mount authority any device's volume, and the user at the seat a removable
//! one whose root they may write. It changes neither the volume's key nor its
//! identity, and the catalog name follows the new title at the next attach.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::blkio::{BlkDeviceIdentity, BlkMedium};
use tairix_abi::driver::block::Block;
use tairix_abi::driver::filesystem::{
    DirEntry, DirVisit, FilesystemAttrs, FilesystemAttrsFs, FilesystemAttrsProvider,
    FilesystemLabel, FilesystemRead, FilesystemSecurity, FilesystemStats, FilesystemWrite,
    MountFlags, NameMatching, NodeId, NodeIdentity, NodeInfo, NodeKind, NodeSecurity, Unpinned,
    VolumeStats, VolumeTitle, WriteRefusal, VOLUME_TITLE_MAX,
};
use tairix_abi::fs::{Access as Wanted, STORAGE_CATALOG};
use tairix_abi::fsserve::{is_served_endpoint, ServeOffer};
use tairix_abi::hwtree::HwDeviceClass;
use tairix_abi::imageattach::ImageAttach;
use tairix_abi::netattach::{FsserveCtl, NetworkAttach, NetworkAttachReply, NetworkOffer, OfferId};
use tairix_abi::sysinfo::{
    MountAvailability, RemovedWrites, VolumeClass, VolumeRemovalRecord, VOLUME_REMOVALS_KEPT,
};
use tairix_abi::volume::{
    DetachMode, FormatName, ReplayAnswer, VolumeAttachRequest, VolumeCtl, VolumeDetachRequest,
    VolumeFsType, VolumeInfo, VolumeReplayRequest, VOLUME_NAME_MAX, VOLUME_TWINS_MAX,
};
use tairix_abi::{
    CapabilityId, DriverError, DriverHandle, Errno, HwMatchKey, HwNode, HwResource, ProcId,
    SeekRegion,
};
use tairix_bytedev::ByteDevice;
use tairix_fsprobe::name::{candidates, NameBase, VolumeName};
use tairix_fsprobe::{twin_identity, Evidence, ProbedVolume, Recognised};
use tairix_inline::{ArrayString, RingBuf};
use tairix_kernel_core::callreg::EndpointVanishObserver;
use tairix_kernel_core::devres::installed_shared_mem_facility;
use tairix_kernel_core::fs::blkclient::BlkClient;
use tairix_kernel_core::fs::blkmeter::VolumeIoSource;
use tairix_kernel_core::fs::served::ServedFs;
use tairix_kernel_core::fs::{
    AnswerSink, At, ChunkSink, ChunkSource, FinalLink, ImageSource, JournaledBlock, OfferingServer,
    Principal, RegisterError, RetainedWrites, ServeChannel, Start, Titling, VolumeNames,
    VolumeNodes,
};
use tairix_kernel_core::fswatch::{ClaimRef, WatchRegistry};
use tairix_kernel_core::sharedreg::kernel_hold;
use tairix_kernel_core::{
    Attachment, BindsWithin, DriverLock, FilesystemService, Metadata, Mode, Path, SleepLock, Vfs,
    VfsError, VolumeService,
};
use tairix_kernel_ipc::EndpointId;
use tairix_kernel_sec::{GroupId, UserId};
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};
use tairix_partition::PartitionBlock;
use tairix_reclaim::{CacheBudget, MemoryPressure};
use tairix_sync::{OnceCell, SpinLock};
use tairix_util::fallible::concatenated;

use crate::block_cache::{BlockCache, REMOVABLE_DISK_OWNER};
use crate::hwtree_store::HwTreeStore;
use crate::kernel_fs::KernelFs;
use crate::served_volume::{Granted, ServedVolume, Window};
use crate::shared_block::{OwnedBlockWindow, SharedBlock};
use crate::system_mount::{
    cached, publish_volume_identity, FS_SERVICE, LATE_FILESYSTEM, VOLUME_FOREST,
};
use crate::volume_policy::{Presented, PresentedFs, LATE_STORAGE_GID};

#[path = "network_volume.rs"]
mod network;

#[path = "image_volume.rs"]
mod image;

#[path = "volume_replay.rs"]
mod replay;

pub(crate) use image::image_volumes_node;

/// Audit event: a runtime volume was first served by its driver, mounted,
/// and its root published (drives.md `fs.hotplug.root_added`).
const VOLUME_ATTACHED: EventId = EventId(4172);

/// Audit event: a runtime volume was attached read-only because its
/// filesystem driver refuses to write it, or because volumes of its identity
/// hold writes it may be the medium of. The `cause` field names why — a
/// feature it does not maintain, errors a checker recorded, a crash that
/// left the volume for a checker, `lookalikes_hold_writes` — so a user told a
/// write failed learns what to do about it.
const VOLUME_ATTACHED_READ_ONLY: EventId = EventId(4180);

/// Audit event: a runtime volume's requested catalog name is already taken.
/// Not a refusal of the volume: the volume manager tries its next candidate
/// name on this answer, so it is recorded at `Info`.
const VOLUME_NAME_TAKEN: EventId = EventId(4181);

/// Audit event: a volume carrying the identity of one attached already was
/// attached beside it as its twin, under a key and a catalog name of its own,
/// so `id::` of the identity still names the volume attached first (drives.md
/// `fs.root.twin_attached`). Carries the name it asked.
const VOLUME_TWIN_ATTACHED: EventId = EventId(4219);

/// Why a volume was not shown in the catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refused {
    /// The name asked for, or every name the policy gives, some other volume
    /// shows or asked for first.
    NameInUse,
    /// Refused for the cause given.
    Because(&'static str, Errno),
}

impl Refused {
    /// The cause an audit records, and the refusal answered.
    pub(super) const fn parts(self) -> (&'static str, Errno) {
        match self {
            Self::NameInUse => ("name_in_use", Errno::AlreadyExists),
            Self::Because(cause, errno) => (cause, errno),
        }
    }
}

impl From<(&'static str, Errno)> for Refused {
    fn from((cause, errno): (&'static str, Errno)) -> Self {
        Self::Because(cause, errno)
    }
}

/// The name an audit gives a volume it has no name of to copy.
const UNKNOWN_VOLUME: &str = "unknown";

/// How many twin names a catalog name has, from `_2` up.
const TWIN_NAMES: usize = VOLUME_TWINS_MAX as usize - 1;

/// Audit event: a runtime volume attach was refused; nothing was mounted
/// (drives.md `fs.hotplug.root_added` deny half). The `cause` field names
/// the check that declined, secret-free.
const VOLUME_ATTACH_REFUSED: EventId = EventId(4173);

/// Audit event: a runtime volume was flushed, unmounted, and its root
/// withdrawn (drives.md `fs.hotplug.root_removed`).
const VOLUME_DETACHED: EventId = EventId(4174);

/// Audit event: a runtime volume detach was refused; the volume stays
/// attached and no data was discarded.
const VOLUME_DETACH_REFUSED: EventId = EventId(4175);

/// Audit event: a removable device's volume was detached on the authority of
/// the user at the seat rather than the mount authority.
const VOLUME_EJECTED_AT_SEAT: EventId = EventId(4213);

/// What a [`VOLUME_DETACH_REFUSED`] record says, whatever refused the detach.
const DETACH_REFUSED: &str = "volume-service: runtime volume detach refused";

/// Audit event: a volume was retitled, its filesystem's label written and made
/// durable (drives.md `fs.volume.retitled`). `cause` names the authority it
/// rested on: `owner`, `mount_authority` or `seat`.
const VOLUME_RETITLED: EventId = EventId(4220);

/// Audit event: a retitle was refused and nothing was written (drives.md
/// `fs.volume.retitled_refused`); `cause` says why.
const VOLUME_RETITLE_REFUSED: EventId = EventId(4221);

/// What a [`VOLUME_RETITLE_REFUSED`] record says, whatever refused it.
const RETITLE_REFUSED: &str = "volume-service: retitle refused";

/// The cause and refusal of an operation no authority the caller holds
/// reaches.
const NO_MOUNT_AUTHORITY: (&str, Errno) = ("no_mount_authority", Errno::PermissionDenied);

/// Audit event: a volume's serving driver vanished with nothing
/// uncommitted; the volume was retracted cleanly (drives.md §10 — a
/// clean surprise removal is no drama).
const VOLUME_SURPRISE_REMOVED_CLEAN: EventId = EventId(4176);

/// Audit event: a volume's serving driver vanished with uncommitted
/// writes; the volume is unavailable-dirty and the retained set is held
/// for verified re-insert or an explicit force-discard. Carries the
/// retained byte count.
const VOLUME_SURPRISE_REMOVED_DIRTY: EventId = EventId(4177);

/// Audit event: a volume's serving driver vanished after retention was
/// abandoned (budget/pressure refusal or a failed write): uncommitted
/// data existed that is **not** held. The volume is unavailable-lost.
const VOLUME_SURPRISE_REMOVED_LOST: EventId = EventId(4178);

/// Audit event: a volume was force-unmounted, revoking the descriptors still
/// holding its nodes and deliberately discarding whatever uncommitted data
/// its journal retained (or had already lost). Carries the number of nodes
/// revoked, the discarded byte count, and why a plain detach was refused
/// (drives.md `fs.hotplug.force_unmount`).
const VOLUME_FORCE_UNMOUNTED: EventId = EventId(4179);

/// Audit event: a re-inserted volume was proven unmutated and its
/// retained uncommitted writes were replayed and committed; the volume is
/// back in service (drives.md `fs.hotplug.reinsert_replayed`). Carries the
/// replayed byte count.
const VOLUME_REINSERT_REPLAYED: EventId = EventId(4185);

/// Audit event: a re-inserted volume's non-mutation could not be proven
/// (or retention had been abandoned): it is mounted fresh and read-only
/// with the retained set kept for explicit salvage or force-discard
/// (drives.md `fs.hotplug.reinsert_conflict`). Carries the refusing cause
/// and the retained byte count still held.
const VOLUME_REINSERT_CONFLICT: EventId = EventId(4186);

/// Audit event: a re-inserted volume's content proved it unmutated but its
/// device proved nothing — none stated, or another's — so it is mounted
/// read-only with its retained writes held until it is answered for (drives.md
/// `fs.hotplug.reinsert_unconfirmed`). Carries the retained byte count.
const VOLUME_REINSERT_UNCONFIRMED: EventId = EventId(4237);

/// Audit event: an answer for a re-inserted volume's held writes was carried
/// out (drives.md `fs.hotplug.replay_answered`): `cause` is `written` with the
/// replayed byte count, or `discarded` with the byte count given up, and
/// `authority` the one it rested on, `mount_authority` or `seat`.
const VOLUME_REPLAY_ANSWERED: EventId = EventId(4238);

/// Audit event: a runtime volume was attached and its node published; it
/// is mounted once its format's driver serves it (drives.md
/// `fs.serve.awaiting`).
const VOLUME_AWAITING_DRIVER: EventId = EventId(4192);

/// Audit event: a driver serves a volume again, after the last one was lost
/// or its medium came back (drives.md `fs.serve.resumed`).
const VOLUME_SERVE_RESUMED: EventId = EventId(4193);

/// Audit event: a volume could not be served — its driver could not open it,
/// or the kernel could not mount what the driver offered — and was retracted
/// (drives.md `fs.serve.refused`). `cause` says which, `error` why, and
/// `discarded_bytes` what of its device writes could not be committed; a
/// volume holding writes is kept instead, the writes its answer's or the
/// force-unmount's.
const VOLUME_SERVE_REFUSED: EventId = EventId(4194);

/// Audit event: the driver serving a volume is gone; the volume stays
/// mounted behind the fail-closed stand-in until a driver serves it again
/// (drives.md `fs.serve.lost`). The `cause` field says whether writes it held
/// unpublished were lost with it.
const VOLUME_SERVER_LOST: EventId = EventId(4195);

/// Base of the runtime volume mount-handle space (`"VOL"` tagged). Fresh
/// handles are minted from here, disjoint from the boot volumes' fixed
/// handles by construction.
const VOLUME_HANDLE_BASE: u64 = 0x564F_4C00_0000_0000;

/// One attached runtime volume's availability.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Availability {
    /// The serving driver is live; the volume operates normally.
    Available,
    /// The serving driver vanished with uncommitted writes retained in
    /// the journal: the root stays visible, new I/O fails closed, and
    /// the retained set awaits verified re-insert or force-discard.
    UnavailableDirty,
    /// The serving driver vanished after retention was abandoned:
    /// uncommitted data existed that the journal does not hold.
    UnavailableLost,
    /// The volume was re-inserted but non-mutation could not be proven:
    /// it is mounted fresh and read-only over a live driver while the
    /// retained set stays held for the audited force-discard (D4c).
    RecoveryConflict,
    /// The volume was re-inserted and proven unmutated, but its device could
    /// not prove the medium the one its writes were made on: read-only over a
    /// live driver with the retained set held until an answer says whether to
    /// write it or discard it.
    ReplayUnconfirmed,
}

impl Availability {
    /// Whether the device the volume was attached over is still there.
    const fn device_present(self) -> bool {
        match self {
            Self::Available | Self::RecoveryConflict | Self::ReplayUnconfirmed => true,
            Self::UnavailableDirty | Self::UnavailableLost => false,
        }
    }

    /// What a volume served while it keeps its retained set is listed as, or
    /// `None` for one that keeps none while served.
    const fn held(self) -> Option<MountAvailability> {
        match self {
            Self::RecoveryConflict => Some(MountAvailability::RecoveryConflict),
            Self::ReplayUnconfirmed => Some(MountAvailability::ReplayUnconfirmed),
            Self::Available | Self::UnavailableDirty | Self::UnavailableLost => None,
        }
    }
}

/// One attached runtime volume: the facts detach and surprise removal
/// need.
struct AttachedVolume {
    /// What it lists as, by the port its device last came in on: a removable
    /// device's, on a port it can be pulled from while the machine runs, which
    /// the user at the seat may eject, or a fixed one.
    class: VolumeClass,
    /// The key the volume is published under: its identity, or a twin's own.
    id: [u8; 16],
    /// The identity its content carries, which a twin shares with the volume
    /// it twins.
    identity: [u8; 16],
    /// The catalog name the root is projected under.
    name: String,
    /// What the mount listing titles it: its filesystem's label, as the probe
    /// read it and as a retitle set it since.
    title: VolumeTitle,
    /// The mount-table entry's path (`/Storage/<name>`).
    path: Path,
    /// The mount's driver handle in the registry.
    handle: DriverHandle,
    /// The block-service endpoint, for the detach-time device flush and
    /// the surprise-removal match.
    endpoint: u64,
    /// The shared data window's region id, for the detach-time device
    /// flush.
    window: u64,
    /// What the device it last came in on stated tells that device from
    /// every other of its kind; `None` for one that proved nothing.
    device: Option<BlkDeviceIdentity>,
    /// The node its own node is published under: the one its volume manager
    /// was loaded for when it last came in.
    publisher: u32,
    /// The volume's uncommitted-write journal, shared with the
    /// [`JournaledBlock`] its served volume writes through.
    journal: Arc<SpinLock<RetainedWrites>>,
    /// The format family the kernel's probe recognised.
    fstype: VolumeFsType,
    /// Its place in the mount table.
    mount: Mount,
    /// The object its volume grant names, until it leaves service: let go
    /// then, so the window goes with its last transfer.
    served: Option<Arc<ServedVolume>>,
    /// The volume node published for its driver, with the node it was
    /// published under; `None` once withdrawn.
    node: Option<(u32, u32)>,
    /// The attached extent's first device LBA — the frame of reference
    /// the journal's retained LBAs and evidence window live in. A
    /// re-insert may replay only onto the identical extent.
    first_lba: u64,
    /// The attached extent's block count.
    blocks: u64,
    /// The extent of its device it is served over, as its first LBA and block
    /// count: the attached one, or where a re-insert found it.
    served_extent: (u64, u64),
    /// Whether its device is still there, and how it came back if it left.
    availability: Availability,
    /// An operation is building, recovering or retracting the volume: no
    /// other acts on the entry until it ends, and a surprise removal of its
    /// device is that operation's to apply as it does ([`VolumeClaim`]).
    claimed: bool,
}

impl AttachedVolume {
    /// Whether a driver's grant on `volume` names this volume, and a driver
    /// may still serve it.
    fn granted_as(&self, volume: u64) -> bool {
        self.served
            .as_ref()
            .is_some_and(|served| served.id() == volume && !served.retired())
    }
}

/// A volume's place in the mount table.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Mount {
    /// No driver has served it yet, so it is not mounted.
    Pending,
    /// Mounted as `format`, served over the endpoint `server` while a
    /// driver serves it.
    Mounted {
        format: FormatName,
        server: Option<u64>,
    },
}

impl Mount {
    /// The endpoint a driver serves the volume over, while one does.
    const fn server(self) -> Option<u64> {
        match self {
            Self::Mounted { server, .. } => server,
            Self::Pending => None,
        }
    }

    /// What the mount table shows the volume as, once it is mounted.
    const fn format(self) -> Option<FormatName> {
        match self {
            Self::Mounted { format, .. } => Some(format),
            Self::Pending => None,
        }
    }
}

/// The fail-closed stand-in for a volume no operation may reach: registered
/// under an unavailable volume's handle, and put in a detached volume's place
/// for an operation that resolved it before it left. Every operation reports
/// a device fault, so no cached bytes, listings, or metadata of the medium are
/// ever served as live (drives.md §10 — removal fails existing handles per
/// their object semantics). Replacing the real driver also drops its
/// plaintext cache with it.
///
/// Every method of every facet is written out, including the ones the ABI
/// defaults: a default would answer `Unsupported`, reporting a vanished
/// disk as a *permanent* format limit ("this volume has no symbolic
/// links") instead of the transient fault it is, and a caller cannot tell
/// those apart.
struct UnavailableFs;

// Boxing the stand-in allocates nothing, so putting it in a driver's place
// cannot be refused for memory.
const _: () = assert!(size_of::<UnavailableFs>() == 0);

impl FilesystemRead for UnavailableFs {
    fn root(&self) -> NodeId {
        // A real-looking root, so an operation is routed *into* the stub
        // and faults honestly (`NodeId::NONE` would read as "volume not
        // online yet" instead of "device gone").
        NodeId::from_raw(1)
    }

    fn name_matching(&self) -> NameMatching {
        NameMatching::Exact
    }

    fn node_identity(&self) -> NodeIdentity {
        NodeIdentity::Stable
    }

    fn node_info(&mut self, _node: NodeId) -> Result<NodeInfo, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn lookup(&mut self, _dir: NodeId, _name: &[u8]) -> Result<NodeId, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn parent(&mut self, _dir: NodeId) -> Result<NodeId, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn read_at(
        &mut self,
        _file: NodeId,
        _offset: u64,
        _buf: &mut [u8],
    ) -> Result<usize, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn read_dir(
        &mut self,
        _dir: NodeId,
        _cursor: u64,
        _after: &[u8],
        _visit: &mut dyn FnMut(&DirEntry, &[u8]) -> DirVisit,
    ) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn seek_region(
        &mut self,
        _file: NodeId,
        _offset: u64,
        _region: SeekRegion,
    ) -> Result<Option<u64>, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn read_link(&mut self, _link: NodeId, _out: &mut [u8]) -> Result<usize, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn pin(&mut self, _node: NodeId) -> Result<NodeId, DriverError> {
        Err(DriverError::DeviceFault)
    }

    /// A hold on the driver this stands in for went with it, so letting one
    /// go always succeeds.
    fn unpin(&mut self, _pinned: NodeId) -> Result<Unpinned, DriverError> {
        Ok(Unpinned::Released)
    }

    fn release_pins(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

impl FilesystemWrite for UnavailableFs {
    fn create(
        &mut self,
        _dir: NodeId,
        _name: &[u8],
        _kind: NodeKind,
        _record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn create_link(
        &mut self,
        _dir: NodeId,
        _name: &[u8],
        _target: &[u8],
        _record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn link(&mut self, _dir: NodeId, _name: &[u8], _node: NodeId) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn write_at(
        &mut self,
        _file: NodeId,
        _offset: u64,
        _data: &[u8],
    ) -> Result<usize, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn truncate(&mut self, _file: NodeId, _size: u64) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn set_times(
        &mut self,
        _node: NodeId,
        _change: tairix_abi::TimesChange,
    ) -> Result<tairix_abi::TimesKept, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn punch(&mut self, _file: NodeId, _offset: u64, _len: u64) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn remove(&mut self, _dir: NodeId, _name: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn rename(
        &mut self,
        _src_dir: NodeId,
        _src_name: &[u8],
        _dst_dir: NodeId,
        _dst_name: &[u8],
    ) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }
}

impl FilesystemSecurity for UnavailableFs {
    fn security(&mut self, _node: NodeId) -> Result<NodeSecurity, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn set_security(&mut self, _node: NodeId, _security: NodeSecurity) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn records_ownership(&mut self, _node: NodeId) -> Result<bool, DriverError> {
        Err(DriverError::DeviceFault)
    }
}

impl FilesystemStats for UnavailableFs {
    fn stats(&mut self) -> Result<VolumeStats, DriverError> {
        Err(DriverError::DeviceFault)
    }
}

impl FilesystemLabel for UnavailableFs {
    fn label(&mut self) -> Result<VolumeTitle, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn set_label(&mut self, _title: &VolumeTitle) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }
}

impl FilesystemAttrs for UnavailableFs {
    fn get_attr(
        &mut self,
        _node: NodeId,
        _key: &[u8],
        _value_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn set_attr(&mut self, _node: NodeId, _key: &[u8], _value: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn list_attr(
        &mut self,
        _node: NodeId,
        _index: u64,
        _key_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        Err(DriverError::DeviceFault)
    }

    fn remove_attr(&mut self, _node: NodeId, _key: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::DeviceFault)
    }
}

/// The facet is handed out rather than answered `None`, for the same
/// reason [`UnavailableFs::root`] returns a real-looking id: an
/// `fs_attr_*` call is routed *into* the stub and faults honestly. `None`
/// would say "this volume's format stores no attributes", which is a
/// claim about the format rather than about the missing device.
impl FilesystemAttrsProvider for UnavailableFs {
    fn attrs_fs(&mut self) -> Option<&mut dyn FilesystemAttrsFs> {
        Some(self)
    }
}

/// The boot-installed wiring the service operates with.
struct Wiring {
    audit: &'static (dyn Sink + Sync),
    pressure: &'static MemoryPressure,
    watches: Option<&'static WatchRegistry>,
    /// The tree volume nodes are published into.
    tree: &'static HwTreeStore,
}

/// The production runtime volume attach/detach service. One static
/// instance ([`VOLUME_SERVICE`]) is handed to the boot handover; until
/// [`install`](Self::install) wires it, every operation fails closed.
pub struct RuntimeVolumeService {
    /// Set-once boot wiring; fail-closed `NotImplemented` before install.
    wiring: OnceCell<Wiring>,
    /// The attached-volume registry. A spin lock, so the surprise-removal
    /// path can walk it from the endpoint-teardown context without
    /// parking; guards are held only for lookups and brief mutations,
    /// never across device I/O.
    state: SpinLock<Vec<AttachedVolume>>,
    /// The served block devices operations reach, one entry per
    /// block-service endpoint and window ([`DeviceSlot`]). The guard is held
    /// only for lookups and brief mutations, never across device I/O, and
    /// is taken inside the registry guard, never around it.
    devices: SpinLock<Vec<DeviceSlot>>,
    /// The volumes drivers serve, device and image volumes alike, in
    /// ascending order of the id their grants name. Taken alone or inside
    /// either registry's guard, and held only for a lookup or an edit.
    served: SpinLock<Vec<Arc<dyn Granted>>>,
    /// The next mount handle to mint.
    next_handle: AtomicU64,
    /// The next served-volume id to mint.
    next_served: AtomicU64,
    /// The volumes network filesystem servers offer and serve.
    network: network::NetworkVolumes,
    /// The volumes disk-image files hold.
    images: image::ImageVolumes,
    /// The most recent surprise removals. A spin lock, taken alone, for the
    /// same reason as the registry's.
    removals: SpinLock<Removals>,
}

/// The most recent surprise removals of device-backed volumes, oldest first,
/// each numbered in the order it happened since boot.
struct Removals {
    /// The number the next removal takes.
    next: u64,
    kept: RingBuf<VolumeRemovalRecord, VOLUME_REMOVALS_KEPT>,
}

impl Removals {
    const fn new() -> Self {
        Self {
            next: 1,
            kept: RingBuf::new(),
        }
    }

    /// Record that the volume published as `id` went with its device, the
    /// writes it had not given it having come to `writes`. A volume published
    /// under no identity names nothing a reader could join, and is not
    /// recorded.
    fn record(&mut self, id: [u8; 16], writes: RemovedWrites) {
        let Ok(removal) = VolumeRemovalRecord::new(self.next, id, writes) else {
            return;
        };
        self.next = self.next.saturating_add(1);
        self.kept.push_back_overwrite(removal);
    }
}

/// One served block device's place in the registry: the lock every whole
/// operation on it holds, and its client once the first one connected it.
struct DeviceSlot {
    endpoint: u64,
    window: u64,
    /// Held across each attach, recovery and detach on this device, which
    /// all park on its I/O; an operation on another device never waits on it.
    op: Arc<SleepLock<()>>,
    /// The one client every volume on the device shares ([`SharedDevice`]).
    connected: Option<SharedDevice>,
    /// Operations holding the slot ([`DevicePin`]); a pinned slot is never
    /// retired, so its client cannot close under an operation using it.
    pins: usize,
    /// The publication the slot's window was conferred through was
    /// retracted: its medium left, though the endpoint lives on. Never
    /// cleared, so a volume an operation enters over the slot later is
    /// retracted however the two raced.
    retracted: bool,
}

/// An operation's hold on a [`DeviceSlot`], released on drop.
struct DevicePin<'a> {
    service: &'a RuntimeVolumeService,
    endpoint: u64,
    window: u64,
    op: Arc<SleepLock<()>>,
}

impl Drop for DevicePin<'_> {
    fn drop(&mut self) {
        let mut devices = self.service.devices.lock();
        if let Some(slot) = devices
            .iter_mut()
            .find(|slot| slot.endpoint == self.endpoint && slot.window == self.window)
        {
            slot.pins = slot.pins.saturating_sub(1);
        }
        drop(devices);
        self.service.retire_unused_devices();
    }
}

/// An operation's claim on one registry entry ([`AttachedVolume::claimed`]),
/// released on drop. A surprise removal the claim deferred is applied then.
struct VolumeClaim<'a> {
    service: &'a RuntimeVolumeService,
    id: [u8; 16],
}

impl Drop for VolumeClaim<'_> {
    fn drop(&mut self) {
        let (present_on, server) = {
            let mut state = self.service.state.lock();
            state
                .iter_mut()
                .find(|v| v.id == self.id)
                .map_or((None, None), |v| {
                    v.claimed = false;
                    let present_on = v
                        .availability
                        .device_present()
                        .then_some((v.endpoint, v.window));
                    (present_on, v.mount.server())
                })
        };
        // Asked outside the registry guard: the endpoint registry calls the
        // vanish observer, which takes that guard, under its own.
        if let Some((endpoint, window)) = present_on {
            if !tairix_kernel_core::callreg::contains(EndpointId(endpoint)) {
                self.service.handle_vanished(endpoint, Removal::Endpoint);
            } else if self.service.retracted(endpoint, window) {
                self.service.handle_vanished(endpoint, Removal::Publication);
            }
        }
        if let Some(server) =
            server.filter(|&server| !tairix_kernel_core::callreg::contains(EndpointId(server)))
        {
            self.service.server_lost(server);
        }
    }
}

/// What a surprise removal took from the volumes attached over an endpoint.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Removal {
    /// The serving driver died, and every publication it served with it.
    Endpoint,
    /// The driver retracted a publication and lives on: only the volumes
    /// on a retracted [`DeviceSlot`] lost their medium.
    Publication,
}

/// Whose authority a detach, a retitle or an answer for the held writes of a
/// device's volume rests on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum DeviceAuthority {
    /// The mount authority, which reaches every volume.
    Mount,
    /// The user at the seat, which reaches a removable device's volume alone.
    Seat,
}

impl DeviceAuthority {
    fn reaches(self, class: VolumeClass) -> bool {
        self == Self::Mount || class == VolumeClass::Removable
    }

    /// How an audit names it.
    const fn cause(self) -> &'static str {
        match self {
            Self::Mount => "mount_authority",
            Self::Seat => "seat",
        }
    }
}

/// How a detach's claim on its volume went.
enum DetachClaim<'a> {
    /// Claimed, with the entry's facts.
    Held(VolumeClaim<'a>, DetachTarget),
    /// The volume left the registry while the detach waited for its device.
    Gone,
    /// The detach's authority does not reach the volume; its name for the
    /// refusal.
    Unauthorised(Cow<'static, str>),
    /// Another operation holds the volume, or moved it to a device this
    /// detach does not hold; the volume's name for the refusal.
    Busy(Cow<'static, str>),
}

/// What holds a catalog name an entering volume asks for.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Holder {
    /// Nothing does.
    Free,
    /// A volume this service attached, carrying this identity.
    Volume([u8; 16]),
    /// Something else the catalog shows or holds the name for.
    Other,
}

impl Holder {
    /// Whether a volume carrying `identity` may enter asking the name held so:
    /// one nothing holds, or, as a twin, one a volume of its identity holds.
    fn admits(self, identity: Option<[u8; 16]>) -> bool {
        match self {
            Self::Free => true,
            Self::Volume(held) => identity == Some(held),
            Self::Other => false,
        }
    }
}

/// The facts of a volume awaiting its driver a serve or a refusal acts on,
/// snapshotted out of the registry so the work below never runs under its
/// guard.
struct ServeTarget {
    class: VolumeClass,
    id: [u8; 16],
    identity: [u8; 16],
    name: String,
    title: VolumeTitle,
    path: Path,
    handle: DriverHandle,
    endpoint: u64,
    window: u64,
    journal: Arc<SpinLock<RetainedWrites>>,
    fstype: VolumeFsType,
    /// What the mount table shows it as, if a driver served it before.
    mounted_as: Option<FormatName>,
    served: Arc<ServedVolume>,
    /// What it is listed as while it keeps its retained set, if it does.
    kept: Option<MountAvailability>,
}

/// What a device's volume published through hardware-tree node `publisher`
/// lists as: a removable device's when the node, or a node above it, sits on a
/// port it can be pulled from while the machine runs, as a stick on a USB hub
/// does, else a local one.
fn device_class(tree: &HwTreeStore, publisher: u32) -> VolumeClass {
    if tree.on_removable_port(publisher) {
        VolumeClass::Removable
    } else {
        VolumeClass::Local
    }
}

/// Publish into `tree` the node a volume of `fstype` is served through, as
/// [`volume_node`] builds it.
fn publish_volume_node(
    tree: &HwTreeStore,
    publisher: u32,
    fstype: VolumeFsType,
    served: u64,
) -> Result<u32, Errno> {
    tree.publish_child(publisher, volume_node(publisher, fstype, served)?)
}

/// The node under `publisher` a volume of `fstype` is served through: its
/// format's driver binds it, and inherits the grant on served volume `served`
/// alone.
fn volume_node(publisher: u32, fstype: VolumeFsType, served: u64) -> Result<HwNode, Errno> {
    let mut node = HwNode::new(0, publisher, HwDeviceClass::Storage);
    node.push_match_key(HwMatchKey::compatible(fstype.served_compatible())?)?;
    node.push_resource(HwResource::volume(served))?;
    Ok(node)
}

/// The facts of an attached volume a detach acts on, snapshotted out of the
/// registry so its device I/O never runs under the registry guard.
struct DetachTarget {
    name: Cow<'static, str>,
    handle: DriverHandle,
    endpoint: u64,
    window: u64,
    journal: Arc<SpinLock<RetainedWrites>>,
    availability: Availability,
    /// A driver serves it, whose filesystem state the detach flushes first.
    served: bool,
}

/// The facts of a device's volume a retitle acts on, snapshotted out of the
/// registry so its driver's I/O never runs under the registry guard.
struct RetitleTarget {
    name: String,
    handle: DriverHandle,
    /// The authority it rests on.
    authority: DeviceAuthority,
}

/// The one production service instance the boot handover installs.
pub static VOLUME_SERVICE: RuntimeVolumeService = RuntimeVolumeService::new();

impl RuntimeVolumeService {
    /// An unwired service; every operation fails closed until
    /// [`install`](Self::install).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            wiring: OnceCell::new(),
            state: SpinLock::new(Vec::new()),
            devices: SpinLock::new(Vec::new()),
            served: SpinLock::new(Vec::new()),
            next_handle: AtomicU64::new(VOLUME_HANDLE_BASE + 1),
            next_served: AtomicU64::new(1),
            network: network::NetworkVolumes::new(),
            images: image::ImageVolumes::new(),
            removals: SpinLock::new(Removals::new()),
        }
    }

    /// Wire the service with the boot path's audit sink, pressure gauge,
    /// directory-watch registry and hardware tree. First-wins and idempotent,
    /// like the other late-installed seams.
    pub fn install(
        &self,
        audit: &'static (dyn Sink + Sync),
        pressure: &'static MemoryPressure,
        watches: Option<&'static WatchRegistry>,
        tree: &'static HwTreeStore,
    ) {
        let _ = self.wiring.set(Wiring {
            audit,
            pressure,
            watches,
            tree,
        });
    }

    /// The installed wiring, or fail-closed before boot installs it.
    fn wiring(&self) -> Result<&Wiring, Errno> {
        match self.wiring.get() {
            Ok(Some(wiring)) => Ok(wiring),
            _ => Err(Errno::NotImplemented),
        }
    }

    /// Pin the slot of the device served over `endpoint` and `window`,
    /// registering it on first use.
    ///
    /// Slots are keyed by the endpoint **and** the window: sharing a client
    /// is only safe for consumers staging bytes in the same buffer, and a
    /// device presenting a different window is a different staging buffer,
    /// so it gets its own slot rather than being folded onto a stale one.
    /// Window ids are never reused, so a torn-down endpoint's client can
    /// never be handed to a device that later re-uses its id.
    fn pin_device(&self, endpoint: u64, window: u64) -> Result<DevicePin<'_>, Errno> {
        let mut devices = self.devices.lock();
        let found = devices
            .iter()
            .position(|slot| slot.endpoint == endpoint && slot.window == window);
        let at = if let Some(at) = found {
            at
        } else {
            devices.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
            let op = Arc::try_new(SleepLock::new(())).map_err(|_| Errno::OutOfMemory)?;
            devices.push(DeviceSlot {
                endpoint,
                window,
                op,
                connected: None,
                pins: 0,
                retracted: false,
            });
            devices.len() - 1
        };
        let slot = &mut devices[at];
        slot.pins += 1;
        Ok(DevicePin {
            service: self,
            endpoint,
            window,
            op: Arc::clone(&slot.op),
        })
    }

    /// The pinned device's shared client, connecting it on first use.
    ///
    /// Every volume on one disk shares the single connected client, because
    /// they share the one staging window the transfers move bytes through
    /// (see [`SharedDevice`]). The caller holds the device's operation lock,
    /// so no second client is ever connected over the window; the registry
    /// guard is never held across the connect.
    ///
    /// # Errors
    ///
    /// `(cause, errno)` pairs the attach path audits through its refusal
    /// helper.
    fn connected(
        &self,
        pin: &DevicePin<'_>,
        request: &VolumeAttachRequest<'_>,
        wiring: &Wiring,
    ) -> Result<SharedDevice, (&'static str, Errno)> {
        if let Some(device) = self.device_for(pin.endpoint, pin.window) {
            return Ok(device);
        }
        let device = connect_device(request, wiring)?;
        if let Some(slot) = self
            .devices
            .lock()
            .iter_mut()
            .find(|slot| slot.endpoint == pin.endpoint && slot.window == pin.window)
        {
            slot.connected = Some(device.clone());
        }
        Ok(device)
    }

    /// Whether the publication `window` was conferred through on `endpoint`
    /// was retracted.
    fn retracted(&self, endpoint: u64, window: u64) -> bool {
        slot_retracted(&self.devices.lock(), endpoint, window)
    }

    /// The connected shared device serving `endpoint` over `window`, if any.
    fn device_for(&self, endpoint: u64, window: u64) -> Option<SharedDevice> {
        let devices = self.devices.lock();
        devices
            .iter()
            .find(|slot| slot.endpoint == endpoint && slot.window == window)
            .and_then(|slot| slot.connected.clone())
    }

    /// Drop every device slot no operation holds and no volume on a present
    /// device names, closing its client and releasing its window hold. A
    /// volume held unavailable after its device vanished keeps its journal,
    /// never the device.
    ///
    /// The surprise-removal path runs in endpoint-teardown context and only
    /// marks volumes, so it never drops a client there; the next operation,
    /// or the last pin on the slot going, does.
    fn retire_unused_devices(&self) {
        // Decided under both guards, so a volume entered meanwhile cannot
        // lose its slot to a list taken before it, and each slot is taken
        // alone and dropped *outside* them: releasing the last reference
        // closes the client and its window hold, which must not run under a
        // spin lock. The slots before the one taken were judged in use, so
        // the next pass resumes there rather than judging them again.
        let mut from = 0;
        loop {
            let retired = {
                let state = self.state.lock();
                let mut devices = self.devices.lock();
                let Some(at) = devices.iter().skip(from).position(|slot| {
                    slot.pins == 0
                        && !state.iter().any(|v| {
                            v.availability.device_present()
                                && (v.endpoint, v.window) == (slot.endpoint, slot.window)
                        })
                }) else {
                    return;
                };
                from += at;
                devices.remove(from)
            };
            drop(retired);
        }
    }

    /// Enter `volume` into the registry claimed by the attach building it,
    /// keyed and named under the registry's guard so no two attaches take one
    /// key or one name: it is published under its identity while no attached
    /// volume holds that, else under a twin key of its own, and a twin asking
    /// a name a volume of its identity holds is shown under the first of that
    /// name's twin names nothing holds. What holds a key or a name outside the
    /// registry is judged before its guard is taken, so the guard is held
    /// over the registry's own entries alone. Answers the claim and, for such
    /// a twin, the name it is shown as.
    ///
    /// # Errors
    ///
    /// `(cause, errno)` pairs the attach path audits: [`VOLUME_TWINS_MAX`]
    /// volumes of its identity attached already (`LimitExceeded`), a key some
    /// root holds already (`Busy`), a name another volume holds or no twin
    /// name free (`AlreadyExists`), or a registry or a name that cannot be
    /// held.
    fn enter(
        &self,
        mut volume: AttachedVolume,
        vfs: &Vfs,
    ) -> Result<(VolumeClaim<'_>, Option<String>), (&'static str, Errno)> {
        let identity = volume.identity;
        let twin_key = twin_identity(&identity, volume.handle.as_u64());
        let published = (
            VOLUME_FOREST.publishes(&identity),
            VOLUME_FOREST.publishes(&twin_key),
        );
        let asked_outside = self.held_outside(vfs, &volume.name);
        let twins_outside = self.twins_held_outside(vfs, &volume.name);
        let mut state = self.state.lock();
        let alike = state.iter().filter(|v| v.identity == identity).count();
        if alike >= usize::from(VOLUME_TWINS_MAX) {
            return Err(("twins_full", Errno::LimitExceeded));
        }
        if key_held(&state, &identity, published.0) {
            volume.id = twin_key;
            if key_held(&state, &twin_key, published.1) {
                return Err(("identity_unpublishable", Errno::Busy));
            }
        }
        let holder = holder_among(&state, &volume.name, asked_outside);
        let shown = if holder == Holder::Free {
            None
        } else if holder.admits(Some(identity)) {
            let Some(twin) = free_twin(&state, &volume.name, twins_outside) else {
                return Err(Refused::NameInUse.parts());
            };
            let Ok(text) = core::str::from_utf8(twin.as_bytes()) else {
                return Err(Refused::NameInUse.parts());
            };
            volume.path = storage_path(text)?;
            volume.name = held_text(text)?;
            Some(held_text(text)?)
        } else {
            return Err(Refused::NameInUse.parts());
        };
        state
            .try_reserve(1)
            .map_err(|_| ("registry_full", Errno::OutOfMemory))?;
        let id = volume.id;
        state.push(AttachedVolume {
            claimed: true,
            ..volume
        });
        Ok((VolumeClaim { service: self, id }, shown))
    }

    /// What holds the catalog name `name`: an attached volume, or else an
    /// image volume or whatever the catalog shows. Only the registry's own
    /// entries are judged under its guard.
    fn holder_of(&self, vfs: &Vfs, name: &str) -> Holder {
        let outside = self.held_outside(vfs, name);
        holder_among(&self.state.lock(), name, outside)
    }

    /// Whether something other than an attached volume holds the catalog name
    /// `name`: an image volume, or whatever the catalog shows.
    fn held_outside(&self, vfs: &Vfs, name: &str) -> bool {
        self.images.reserves(name, None) || shown_in_catalog(vfs, name)
    }

    /// Which of `name`'s twin names, from `_2` up, something other than an
    /// attached volume holds.
    fn twins_held_outside(&self, vfs: &Vfs, name: &str) -> [bool; TWIN_NAMES] {
        let mut held = [false; TWIN_NAMES];
        for (slot, ordinal) in held.iter_mut().zip(2..=VOLUME_TWINS_MAX) {
            let candidate = tairix_fsprobe::name::twin(name.as_bytes(), ordinal);
            *slot = candidate.is_some_and(|twin| {
                core::str::from_utf8(twin.as_bytes()).is_ok_and(|text| self.held_outside(vfs, text))
            });
        }
        held
    }

    /// Whether a volume still on the device `request` names is served over a
    /// block of the extent it asks for: that medium is attached already.
    fn attached_over(&self, request: &VolumeAttachRequest<'_>) -> bool {
        let device = (request.endpoint, request.window);
        let asked = (request.first_lba, request.blocks);
        self.state.lock().iter().any(|v| {
            v.availability.device_present()
                && (v.endpoint, v.window) == device
                && extents_meet(v.served_extent, asked)
        })
    }

    /// Whether a device volume holds the catalog name `name`, mounted or
    /// still awaiting its driver.
    fn device_name_reserved(&self, name: &str) -> bool {
        self.state.lock().iter().any(|v| v.name == name)
    }

    /// Whether any volume this service attaches holds the catalog name
    /// `name`, or awaits its driver to take it.
    fn name_reserved(&self, name: &str) -> bool {
        self.device_name_reserved(name) || self.images.reserves(name, None)
    }

    /// Build the served volume over `window` and enter it under a fresh id.
    fn new_served<W: Window + Send + 'static>(
        &self,
        window: W,
        read_only: bool,
    ) -> Result<Arc<ServedVolume<W>>, Errno> {
        let id = self.next_served.fetch_add(1, Ordering::Relaxed);
        let served = Arc::try_new(ServedVolume::new(id, window, read_only)?)
            .map_err(|_| Errno::OutOfMemory)?;
        let mut registry = self.served.lock();
        registry.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let at = registry.partition_point(|v| v.id() < id);
        registry.insert(at, Arc::clone(&served) as Arc<dyn Granted>);
        Ok(served)
    }

    /// The served volume a grant names.
    fn served(&self, volume: u64) -> Result<Arc<dyn Granted>, Errno> {
        let registry = self.served.lock();
        registry
            .binary_search_by_key(&volume, |v| v.id())
            .map(|at| Arc::clone(&registry[at]))
            .map_err(|_| Errno::NotFound)
    }

    /// The device the volume a grant on `volume` names lives on.
    fn served_device(&self, volume: u64) -> Result<(u64, u64), Errno> {
        self.state
            .lock()
            .iter()
            .find(|v| v.granted_as(volume))
            .map(|v| (v.endpoint, v.window))
            .ok_or(Errno::NotFound)
    }

    /// Take `served` out of service and out of the registry, and withdraw
    /// `node`, so its driver is unloaded. The grant the driver holds on it
    /// names nothing from here on, and a served volume's id is never reused.
    fn retire_served<W: Window + Send>(
        &self,
        served: Option<&ServedVolume<W>>,
        node: Option<(u32, u32)>,
    ) {
        if let Some(served) = served {
            served.retire();
            let mut registry = self.served.lock();
            if let Ok(at) = registry.binary_search_by_key(&served.id(), |v| v.id()) {
                registry.remove(at);
            }
        }
        if let (Some((publisher, node)), Ok(wiring)) = (node, self.wiring()) {
            // Gone already when the device's own node left, taking it along.
            let _ = wiring.tree.remove_child(publisher, node);
        }
    }

    /// Record the node published for volume `id`.
    fn set_node(&self, id: &[u8; 16], node: Option<(u32, u32)>) {
        if let Some(volume) = self.state.lock().iter_mut().find(|v| v.id == *id) {
            volume.node = node;
        }
    }

    /// Retract volume `id` from the registry and from everywhere it reached.
    fn retract(&self, id: &[u8; 16]) {
        let entry = {
            let mut state = self.state.lock();
            state
                .iter()
                .position(|v| v.id == *id)
                .map(|at| state.remove(at))
        };
        if let Some(entry) = entry {
            self.withdraw(&entry);
        }
    }

    /// Withdraw what `entry`, out of the registry, reached: its served volume
    /// and its node, and once it was mounted its mount, its registered driver
    /// and its published identity.
    fn withdraw(&self, entry: &AttachedVolume) {
        self.retire_served(entry.served.as_deref(), entry.node);
        if entry.mount.format().is_some() {
            if let Ok(vfs) = LATE_FILESYSTEM.vfs() {
                let _ = vfs
                    .mounts_write()
                    .detach(entry.handle, BindsWithin::Withdraw);
            }
            let _ = LATE_FILESYSTEM.unregister(entry.handle);
            let _ = VOLUME_FOREST.unpublish(&entry.id);
            self.retire_images_on(entry.handle);
        }
    }

    /// Claim the volume awaiting a driver that a grant on `volume` names, on
    /// `device`.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for no such volume there; [`Errno::AlreadyExists`]
    /// for one a driver serves already; [`Errno::Busy`] for one another
    /// operation holds.
    fn claim_awaiting(
        &self,
        volume: u64,
        device: (u64, u64),
    ) -> Result<(VolumeClaim<'_>, ServeTarget), Errno> {
        let mut state = self.state.lock();
        let entry = state
            .iter_mut()
            .find(|v| v.granted_as(volume) && (v.endpoint, v.window) == device)
            .ok_or(Errno::NotFound)?;
        let served = entry.served.clone().ok_or(Errno::NotFound)?;
        if entry.mount.server().is_some() {
            return Err(Errno::AlreadyExists);
        }
        if entry.claimed {
            return Err(Errno::Busy);
        }
        let name = concatenated(&[&entry.name]).ok_or(Errno::OutOfMemory)?;
        let path = entry.path.owned().map_err(VfsError::to_errno)?;
        entry.claimed = true;
        let target = ServeTarget {
            class: entry.class,
            id: entry.id,
            identity: entry.identity,
            name,
            title: entry.title,
            path,
            handle: entry.handle,
            endpoint: entry.endpoint,
            window: entry.window,
            journal: Arc::clone(&entry.journal),
            fstype: entry.fstype,
            mounted_as: entry.mount.format(),
            served,
            kept: entry.availability.held(),
        };
        Ok((
            VolumeClaim {
                service: self,
                id: entry.id,
            },
            target,
        ))
    }

    /// Claim the volume `id` for a detach on `authority` holding the device
    /// `held` (`None` for one whose device is gone): the authority must reach
    /// it, it must still be on that device or have lost its device, and no
    /// other operation may hold it. `named` is the name the detach found it
    /// under, which the claim answers with unless another volume took the key
    /// meanwhile: only then is the name copied under the registry's guard.
    fn claim_for_detach(
        &self,
        id: &[u8; 16],
        held: Option<(u64, u64)>,
        authority: DeviceAuthority,
        named: Cow<'static, str>,
    ) -> DetachClaim<'_> {
        let mut state = self.state.lock();
        let Some(volume) = state.iter_mut().find(|v| v.id == *id) else {
            return DetachClaim::Gone;
        };
        let name = if named == volume.name.as_str() {
            named
        } else {
            stated_name(&volume.name)
        };
        if !authority.reaches(volume.class) {
            return DetachClaim::Unauthorised(name);
        }
        let on_held =
            !volume.availability.device_present() || held == Some((volume.endpoint, volume.window));
        if volume.claimed || !on_held {
            return DetachClaim::Busy(name);
        }
        volume.claimed = true;
        let target = DetachTarget {
            name,
            handle: volume.handle,
            endpoint: volume.endpoint,
            window: volume.window,
            journal: Arc::clone(&volume.journal),
            availability: volume.availability,
            served: volume.mount.server().is_some(),
        };
        DetachClaim::Held(
            VolumeClaim {
                service: self,
                id: *id,
            },
            target,
        )
    }

    /// Claim device volume `id` for a retitle by `caller`, deciding under the
    /// claim on whose authority it may go ahead ([`retitle_authority`]).
    ///
    /// # Errors
    ///
    /// The name the refusal is audited under — the volume's catalog name, or
    /// `unknown` for one that left or whose name the heap cannot copy — with
    /// its cause and errno.
    fn claim_for_retitle(
        &self,
        id: &[u8; 16],
        caller: &Principal<'_>,
    ) -> Result<(VolumeClaim<'_>, RetitleTarget), (Cow<'static, str>, &'static str, Errno)> {
        let mut state = self.state.lock();
        let Some(volume) = state.iter_mut().find(|v| v.id == *id) else {
            return Err((
                Cow::Borrowed(UNKNOWN_VOLUME),
                "identity_not_attached",
                Errno::NotFound,
            ));
        };
        let name = held_text(&volume.name)
            .map_err(|(cause, errno)| (Cow::Borrowed(UNKNOWN_VOLUME), cause, errno))?;
        let authority = match retitle_authority(volume, caller) {
            Ok(authority) => authority,
            Err((cause, errno)) => return Err((Cow::Owned(name), cause, errno)),
        };
        volume.claimed = true;
        let target = RetitleTarget {
            name,
            handle: volume.handle,
            authority,
        };
        Ok((
            VolumeClaim {
                service: self,
                id: *id,
            },
            target,
        ))
    }

    /// Title device volume `id` `title` for `caller`: on the mount authority,
    /// or on the seat's over a removable device's volume whose root they may
    /// write ([`root_writable`]) — or whose format writes its title apart from
    /// its files, whose permissions then say nothing of it.
    ///
    /// # Errors
    ///
    /// As [`VolumeService::retitle`], each refusal audited.
    fn retitle_device(
        &self,
        audit: &'static (dyn Sink + Sync),
        caller: &Principal<'_>,
        id: &[u8; 16],
        title: &VolumeTitle,
    ) -> Result<(), Errno> {
        let (claim, target) = self
            .claim_for_retitle(id, caller)
            .map_err(|(name, cause, errno)| refuse_retitle(audit, &name, cause, errno))?;
        let apart = LATE_FILESYSTEM
            .titling(target.handle)
            .is_some_and(|titling| titling.apart);
        let permitted = match target.authority {
            DeviceAuthority::Seat if apart => Ok(()),
            DeviceAuthority::Seat => root_writable(caller, &target.name),
            DeviceAuthority::Mount => Ok(()),
        };
        let written = permitted.and_then(|()| {
            write_held_title(target.handle, title, || {
                if let Some(volume) = self.state.lock().iter_mut().find(|v| v.id == *id) {
                    volume.title = *title;
                }
            })
        });
        drop(claim);
        written.map_err(|(cause, errno)| refuse_retitle(audit, &target.name, cause, errno))?;
        audit_retitled(audit, &target.name, target.authority.cause());
        Ok(())
    }

    /// Whether a device volume `id` is attached.
    fn attaches(&self, id: &[u8; 16]) -> bool {
        self.state.lock().iter().any(|volume| volume.id == *id)
    }

    /// Whether the attached device volume `id` is on a removable port.
    fn removable(&self, id: &[u8; 16]) -> bool {
        self.state
            .lock()
            .iter()
            .any(|volume| volume.id == *id && volume.class == VolumeClass::Removable)
    }

    /// The name of volume `id` and the device it is attached over: `None`
    /// when no such volume is attached, and no device when its device is
    /// gone. A name the heap cannot copy is stated as `unknown`.
    fn attached_device(&self, id: &[u8; 16]) -> Option<AttachedOn> {
        let state = self.state.lock();
        let volume = state.iter().find(|v| v.id == *id)?;
        Some((
            stated_name(&volume.name),
            volume
                .availability
                .device_present()
                .then_some((volume.endpoint, volume.window)),
        ))
    }

    /// Mount what `offer` describes, served over `channel`, for `target`: in
    /// the mount table for the first time, or in place of the stand-in of a
    /// volume a driver served before.
    ///
    /// # Errors
    ///
    /// `(cause, errno)` pairs the serve path audits as it retracts the
    /// volume.
    fn mount_served(
        target: &ServeTarget,
        offer: &ServeOffer,
        channel: ServeChannel,
        device: &SharedDevice,
        wiring: &Wiring,
    ) -> Result<(), (&'static str, Errno)> {
        // The kernel named the format from its own probe; a driver names
        // only the generation it is.
        if offer.format.family() != Some(target.fstype) {
            return Err(("format_mismatch", Errno::BadMagic));
        }
        let vfs = LATE_FILESYSTEM
            .vfs()
            .map_err(|err| ("no_mount_table", err))?;
        let fs = ServedFs::new(
            &channel.endpoint,
            channel.window,
            *offer,
            &target.served.activity(),
            wiring.audit,
        )
        .map_err(|err| ("proxy_unbuilt", err))?;
        let state = fs.state();
        let handle = target.handle.as_u64();
        let (driver, watch) = cached(
            fs,
            handle,
            target.id,
            wiring.pressure,
            wiring.audit,
            wiring.watches,
        )
        .map_err(|err| ("cache_unbuilt", err))?;
        // Presented above its cache, so a storage group the unlock publishes
        // after the attach is shown at once rather than past what was cached.
        let driver: Box<dyn KernelFs> = if records_owners(target.fstype) {
            driver
        } else {
            Box::try_new(PresentedFs::removable(driver, &LATE_STORAGE_GID))
                .map_err(|_| ("presentation_unbuilt", Errno::OutOfMemory))?
        };
        let read_only = target.served.read_only() || offer.write_refusal.is_some();
        let attachment = Attachment::new(target.handle, device.medium, mount_flags(read_only));
        let template = mount_template(target.fstype);
        let path = held_path(&target.path)?;
        let register =
            |driver, watch| register_with_health(target, offer.format, device, driver, watch);
        if target.mounted_as.is_some() {
            // The posture goes first, under the stand-in's lock while it still
            // answers the mount: no operation reaches the live driver under the
            // posture it replaces, and one that takes the lock after the move
            // finds its projection gone. The volume returns under a fresh
            // registration, so a descriptor held across the loss answers stale.
            let standing = LATE_FILESYSTEM.driver(target.handle).ok();
            let _held = standing.as_deref().map(DriverLock::lock);
            reattach(vfs, attachment, path, template)?;
            let _ = LATE_FILESYSTEM.unregister(target.handle);
            register(driver, watch)?;
        } else {
            vfs.mounts_write()
                .attach_at(attachment, path, template)
                .map_err(|_| Refused::NameInUse.parts())?;
            let unmount = || {
                let _ = vfs
                    .mounts_write()
                    .detach(target.handle, BindsWithin::Withdraw);
            };
            publish_and_register(target.id, &target.name, wiring.audit, unmount, || {
                register(driver, watch)
            })?;
        }
        let _ = LATE_FILESYSTEM.set_served_state(target.handle, Some(state));
        let titling = Titling::of(target.fstype, offer, target.served.read_only());
        let _ = LATE_FILESYSTEM.set_title(target.handle, target.title, titling);
        let _ = LATE_FILESYSTEM.set_availability(
            target.handle,
            target.kept.unwrap_or(MountAvailability::Available),
        );
        Ok(())
    }

    /// Retract `target`, which no driver will serve, for `cause` and `error`,
    /// committing first what its device holds of it.
    ///
    /// A volume keeping its retained set is kept: the set is an answer's or
    /// the audited force-unmount's to discard, never a refusal's,
    /// so only its served volume and node go and the stand-in keeps answering
    /// its mount.
    fn retract_unserved(
        &self,
        target: &ServeTarget,
        audit: &'static (dyn Sink + Sync),
        cause: &'static str,
        error: Errno,
    ) {
        let discarded = if target.kept.is_some() {
            let node = self
                .state
                .lock()
                .iter_mut()
                .find(|v| v.id == target.id)
                .and_then(|v| {
                    v.served = None;
                    v.node.take()
                });
            self.retire_served(Some(&target.served), node);
            None
        } else {
            let flushed = self
                .device_for(target.endpoint, target.window)
                .map(|device| device.window().flush());
            let bytes = {
                let mut journal = target.journal.lock();
                if matches!(flushed, Some(Ok(()) | Err(DriverError::Unsupported))) {
                    journal.commit();
                    0
                } else {
                    let bytes = journal.retained_bytes();
                    journal.discard_all();
                    bytes
                }
            };
            self.retract(&target.id);
            Some(bytes)
        };
        let volume = Field {
            key: "volume",
            value: FieldValue::Str(&target.name),
        };
        let cause = Field {
            key: "cause",
            value: FieldValue::Str(cause),
        };
        let error = Field {
            key: "error",
            value: FieldValue::Error(error),
        };
        match discarded {
            Some(bytes) => {
                let discarded = Field {
                    key: "discarded_bytes",
                    value: FieldValue::UnsignedInt(bytes),
                };
                log(
                    audit,
                    &Event {
                        level: Level::Warn,
                        id: VOLUME_SERVE_REFUSED,
                        message: "volume-service: the volume could not be served; retracted",
                        fields: &[volume, cause, error, discarded],
                    },
                );
            }
            None => {
                log(
                    audit,
                    &Event {
                        level: Level::Warn,
                        id: VOLUME_SERVE_REFUSED,
                        message: "volume-service: the volume holding writes could not be served; \
                                  kept read-only with them",
                        fields: &[volume, cause, error],
                    },
                );
            }
        }
    }

    /// Audit a refused attach and hand back its errno.
    fn refuse_attach(
        audit: &'static (dyn Sink + Sync),
        name: &str,
        cause: &'static str,
        errno: Errno,
    ) -> Errno {
        Self::audit_event(
            audit,
            VOLUME_ATTACH_REFUSED,
            "volume-service: runtime volume attach refused",
            name,
            Some(cause),
        );
        errno
    }

    /// Audit a refused detach and hand back its errno.
    fn refuse_detach(
        audit: &'static (dyn Sink + Sync),
        name: &str,
        cause: &'static str,
        errno: Errno,
        mode: DetachMode,
    ) -> Errno {
        record(
            audit,
            refusal_level(mode, errno),
            VOLUME_DETACH_REFUSED,
            DETACH_REFUSED,
            name,
            cause,
        );
        errno
    }

    /// Audit a detach in `mode` refused because descriptors hold `open` of
    /// the volume's nodes, and hand back its errno.
    fn refuse_open_nodes(
        audit: &'static (dyn Sink + Sync),
        name: &str,
        open: usize,
        mode: DetachMode,
    ) -> Errno {
        log(
            audit,
            &Event {
                level: refusal_level(mode, Errno::Busy),
                id: VOLUME_DETACH_REFUSED,
                message: DETACH_REFUSED,
                fields: &[
                    Field {
                        key: "volume",
                        value: FieldValue::Str(name),
                    },
                    Field {
                        key: "cause",
                        value: FieldValue::Str("nodes_open"),
                    },
                    Field {
                        key: "open_nodes",
                        value: FieldValue::UnsignedInt(open as u64),
                    },
                ],
            },
        );
        Errno::Busy
    }

    /// Audit a catalog name another volume holds. Not a refusal of the
    /// volume: the volume manager tries its next candidate on this answer.
    fn name_taken(audit: &'static (dyn Sink + Sync), name: &str) -> Errno {
        Self::audit_event(
            audit,
            VOLUME_NAME_TAKEN,
            "volume-service: catalog name taken; the volume manager tries its next",
            name,
            None,
        );
        Errno::AlreadyExists
    }

    /// Audit that the volume shown as `name` was attached and awaits its
    /// driver, as the twin of a volume of its identity when `twin_asked`
    /// names the name it asked, and read-only when `lookalike` says volumes
    /// of its identity hold writes it may be the medium of.
    fn audit_awaiting(
        audit: &'static (dyn Sink + Sync),
        name: &str,
        twin_asked: Option<&str>,
        lookalike: bool,
    ) {
        if lookalike {
            Self::audit_event(
                audit,
                VOLUME_ATTACHED_READ_ONLY,
                "volume-service: volumes of its identity hold writes it may be the medium of; \
                 attached read-only",
                name,
                Some("lookalikes_hold_writes"),
            );
        }
        if let Some(asked) = twin_asked {
            log(
                audit,
                &Event {
                    level: Level::Info,
                    id: VOLUME_TWIN_ATTACHED,
                    message: "volume-service: a volume of an attached volume's identity \
                              attached beside it as its twin",
                    fields: &[
                        Field {
                            key: "volume",
                            value: FieldValue::Str(name),
                        },
                        Field {
                            key: "asked",
                            value: FieldValue::Str(asked),
                        },
                    ],
                },
            );
        }
        Self::audit_event(
            audit,
            VOLUME_AWAITING_DRIVER,
            "volume-service: runtime volume attached; awaiting its filesystem driver",
            name,
            None,
        );
    }

    /// Audit why a volume asked for writable was mounted read-only, if its
    /// driver refused to write it.
    fn audit_write_refusal(
        audit: &'static (dyn Sink + Sync),
        name: &str,
        write_refusal: Option<WriteRefusal>,
    ) {
        if let Some(cause) = write_refusal {
            Self::audit_event(
                audit,
                VOLUME_ATTACHED_READ_ONLY,
                "volume-service: the filesystem refuses to write this volume; mounted read-only",
                name,
                Some(cause.as_str()),
            );
        }
    }

    /// Audit one attach/detach decision with the volume's catalog name (or
    /// its identity's short hex for a detach that never resolved a name).
    fn audit_event(
        audit: &'static (dyn Sink + Sync),
        id: EventId,
        message: &'static str,
        name: &str,
        cause: Option<&'static str>,
    ) {
        if let Some(cause) = cause {
            record(audit, Level::Warn, id, message, name, cause);
            return;
        }
        log(
            audit,
            &Event {
                level: Level::Info,
                id,
                message,
                fields: &[Field {
                    key: "volume",
                    value: FieldValue::Str(name),
                }],
            },
        );
    }
}

impl Default for RuntimeVolumeService {
    fn default() -> Self {
        Self::new()
    }
}

/// The disk stack every runtime volume is served over: its extent of the one
/// shared, cached device, behind the uncommitted-write journal.
/// A volume's name as stated, and the device — its endpoint and window — it is
/// attached over while that device is present.
type AttachedOn = (Cow<'static, str>, Option<(u64, u64)>);

pub(crate) type VolumeWindow =
    PartitionBlock<JournaledBlock<OwnedBlockWindow<BlockCache<BlkClient>>>>;

/// A copy of `path` the heap can hold.
fn held_path(path: &Path) -> Result<Path, (&'static str, Errno)> {
    path.owned()
        .map_err(|_| ("path_unallocated", Errno::OutOfMemory))
}

/// A copy of `text` the heap can hold.
fn held_text(text: &str) -> Result<String, (&'static str, Errno)> {
    concatenated(&[text]).ok_or(("name_unallocated", Errno::OutOfMemory))
}

/// A copy of the volume name `name` to state an outcome or a refusal under:
/// `unknown` where the heap cannot hold one.
fn stated_name(name: &str) -> Cow<'static, str> {
    concatenated(&[name]).map_or(Cow::Borrowed(UNKNOWN_VOLUME), Cow::Owned)
}

/// The text of the catalog path a volume named `name` is shown at.
fn storage_text(name: &str) -> Result<String, (&'static str, Errno)> {
    concatenated(&["/", STORAGE_CATALOG, "/", name]).ok_or(("path_unallocated", Errno::OutOfMemory))
}

/// The name a volume is shown at in the catalog: the one `asked` for,
/// exactly, or else the first the naming policy gives `base` and `identity`
/// that is free.
#[derive(Clone, Copy)]
pub(super) struct Naming<'a> {
    pub(super) asked: Option<&'a str>,
    pub(super) base: NameBase,
    pub(super) identity: [u8; 16],
}

/// Show a volume in the catalog under the name `naming` gives it, `show`
/// answering whether it took a name, or why it could not try. Each name is
/// held before it is shown, so a name shown is always one answered.
///
/// # Errors
///
/// [`Refused::NameInUse`] when the name asked for, or every name the policy
/// gives, is taken; `show`'s refusals.
fn show_named(
    naming: Naming<'_>,
    mut show: impl FnMut(&str) -> Result<bool, (&'static str, Errno)>,
) -> Result<ArrayString<VOLUME_NAME_MAX>, Refused> {
    let held =
        |name: &str| ArrayString::try_from(name).map_err(|_| ("name_invalid", Errno::OutOfRange));
    if let Some(name) = naming.asked {
        let kept = held(name)?;
        return if show(name)? {
            Ok(kept)
        } else {
            Err(Refused::NameInUse)
        };
    }
    for candidate in candidates(naming.base, naming.identity) {
        let name = core::str::from_utf8(candidate.as_bytes())
            .map_err(|_| ("name_invalid", Errno::OutOfRange))?;
        let kept = held(name)?;
        if show(name)? {
            return Ok(kept);
        }
    }
    Err(Refused::NameInUse)
}

/// Publish `id` as the volume the catalog shows as `name`, then `register`
/// its driver. Published before the driver is reachable, so a refusal has no
/// operation to turn away; either refusal takes the catalog entry down with
/// `unmount`, and a refused registration the publication with it.
///
/// # Errors
///
/// `identity_unpublishable` with the publication's errno; `register`'s
/// refusal.
fn publish_and_register(
    id: [u8; 16],
    name: &str,
    audit: &'static (dyn Sink + Sync),
    unmount: impl Fn(),
    register: impl FnOnce() -> Result<(), (&'static str, Errno)>,
) -> Result<(), (&'static str, Errno)> {
    publish_volume_identity(id, &["Storage", name], name, audit).map_err(|err| {
        unmount();
        ("identity_unpublishable", err.errno())
    })?;
    register().inspect_err(|_| {
        unmount();
        let _ = VOLUME_FOREST.unpublish(&id);
    })
}

/// Where the catalog shows a volume named `name`.
fn storage_path(name: &str) -> Result<Path, (&'static str, Errno)> {
    Path::parse(&storage_text(name)?).map_err(|err| match err {
        VfsError::OutOfMemory => ("path_unallocated", Errno::OutOfMemory),
        _ => ("mount_path_invalid", Errno::OutOfRange),
    })
}

/// Whether the catalog shows anything as `name`.
fn shown_in_catalog(vfs: &Vfs, name: &str) -> bool {
    vfs.mounts()
        .iter()
        .any(|mount| mount.path().components() == [STORAGE_CATALOG, name])
}

/// Whether `key` names a volume among `attached`, or, by `published`, a root
/// the forest publishes.
fn key_held(attached: &[AttachedVolume], key: &[u8; 16], published: bool) -> bool {
    published || attached.iter().any(|v| v.id == *key)
}

/// What holds the catalog name `name`: one of `attached`, or, by `outside`,
/// something else.
fn holder_among(attached: &[AttachedVolume], name: &str, outside: bool) -> Holder {
    if let Some(volume) = attached.iter().find(|v| v.name == name) {
        Holder::Volume(volume.identity)
    } else if outside {
        Holder::Other
    } else {
        Holder::Free
    }
}

/// The first of `name`'s twin names, from `_2` up, that nothing holds: none
/// of `attached`, and nothing else `outside` marks.
fn free_twin(
    attached: &[AttachedVolume],
    name: &str,
    outside: [bool; TWIN_NAMES],
) -> Option<VolumeName> {
    (2..=VOLUME_TWINS_MAX)
        .zip(outside)
        .filter(|&(_, held)| !held)
        .filter_map(|(ordinal, _)| tairix_fsprobe::name::twin(name.as_bytes(), ordinal))
        .find(|twin| {
            core::str::from_utf8(twin.as_bytes())
                .is_ok_and(|text| attached.iter().all(|v| v.name != text))
        })
}

/// Whether two extents, each a first LBA and a block count, share a block.
const fn extents_meet((start, len): (u64, u64), (other, other_len): (u64, u64)) -> bool {
    start < other.saturating_add(other_len) && other < start.saturating_add(len)
}

/// Move the mount at `path` to `attachment`'s posture. The binds standing
/// within the volume go with the projection they stood in.
///
/// A refusal leaves the path unmounted — fail closed — and cannot occur
/// while the volume's claim is held: only that operation touches the handle,
/// and the path is unmounted and mounted again under one mount-table guard.
fn reattach(
    vfs: &Vfs,
    attachment: Attachment,
    path: Path,
    template: Metadata,
) -> Result<(), (&'static str, Errno)> {
    let mut mounts = vfs.mounts_write();
    let _ = mounts.detach(attachment.driver(), BindsWithin::Withdraw);
    mounts
        .attach_at(attachment, path, template)
        .map_err(|_| ("mount_path_invalid", Errno::Busy))
}

/// Register `driver`, a user-space server's proxy serving `target` as
/// `format`, under its handle, its releases reaped by the operations on the
/// volume, and attach the live block-health overlay of its `device` the mount
/// snapshot reads (`plans/FIX-IO.md` IO2/IO3): the one place a served volume
/// is registered, so the wiring cannot diverge between a first serve and a
/// later one. A refused registration answers its cause and errno (fail closed
/// — the caller unwinds); the `set_io_source` cannot miss, the handle having
/// just been registered by the one operation that holds it.
fn register_with_health(
    target: &ServeTarget,
    format: FormatName,
    device: &SharedDevice,
    driver: Box<dyn KernelFs>,
    watch: Option<ClaimRef>,
) -> Result<(), (&'static str, Errno)> {
    let names = VolumeNames {
        source: &target.name,
        fstype: format.as_str(),
        volume_id: target.id,
        identity: target.identity,
    };
    LATE_FILESYSTEM
        .register_served(target.handle, driver, names, watch, None, target.class)
        .map_err(RegisterError::refusal)?;
    let _ = LATE_FILESYSTEM.set_io_source(target.handle, device.health.clone());
    Ok(())
}

/// One served block device, connected once and shared by every runtime
/// volume that lives on it.
///
/// A disk carries several volumes (its partitions), and each of them drives
/// the **same** served device over the **same** single shared data window:
/// the block-service protocol stages each transfer's bytes in that window, so
/// two clients issuing requests over it concurrently would overwrite each
/// other's staged bytes and hand a reader another volume's data. The device
/// is therefore connected once per block-service endpoint and reached through
/// [`SharedBlock`], whose sleeping lock serialises whole device operations —
/// so the window holds exactly one transfer at a time by construction.
///
/// Sharing the client also gives a disk one health fold rather than a
/// divergent copy per volume: the reported-health overlay and the I/O
/// counters are properties of the device, not of a mount.
#[derive(Clone)]
struct SharedDevice {
    /// The block-service endpoint the device is served over, whose
    /// registration tells a vanished device from a failing one.
    endpoint: u64,
    /// The one client, shared and serialised, behind the disk cache.
    device: Arc<SharedBlock<BlockCache<BlkClient>>>,
    /// The device's write policy, read once at connect.
    read_only: bool,
    /// The storage medium the device declared at connect, carried onto every
    /// mount that lives on it so a volume reports the drive it is really on.
    /// `None` is a device that declared no medium this build recognises,
    /// which the mount reports as unknown rather than as a guessed one.
    medium: Option<BlkMedium>,
    /// The device's reported-health overlay, folded once for every volume
    /// on the device.
    health: VolumeIoSource,
    /// What the device states tells it from every other of its kind, asked
    /// once at connect; `None` for one that proves nothing.
    identity: Option<BlkDeviceIdentity>,
}

impl SharedDevice {
    /// A fresh window onto the shared device for one mount to own.
    fn window(&self) -> OwnedBlockWindow<BlockCache<BlkClient>> {
        self.device.owned_handle()
    }

    /// The device's block size, from the geometry cached at connect.
    fn block_size(&self) -> u32 {
        self.device.geometry().block_size
    }
}

/// Why a block client could not be connected: want of memory, as every other
/// allocation an attach makes is, or else the endpoint's own refusal.
const fn client_refusal(errno: Errno) -> (&'static str, Errno) {
    match errno {
        Errno::OutOfMemory => ("device_unallocated", Errno::OutOfMemory),
        errno => ("endpoint_unusable", errno),
    }
}

/// Connect the kernel blkio client for `request` and validate the
/// requested extent against the live geometry.
///
/// # Errors
///
/// `(cause, errno)` pairs the attach path audits through its refusal
/// helper.
fn connect_device(
    request: &VolumeAttachRequest<'_>,
    wiring: &Wiring,
) -> Result<SharedDevice, (&'static str, Errno)> {
    // Reach the shared data window through the kernel's counted hold.
    let hold = kernel_hold(installed_shared_mem_facility(), request.window)
        .map_err(|err| ("window_unreachable", err))?;
    // Connect the kernel blkio client and validate the device geometry.
    let mut client =
        BlkClient::connect(request.endpoint, hold, wiring.audit).map_err(client_refusal)?;
    let read_only = client.read_only();
    let medium = client.medium();
    let health = client.io_source();
    let identity = client.identify();
    // Every volume on the disk reads through one coherent cache of its
    // recently used blocks, on the device side of the sharing lock, so a
    // filesystem's metadata reads stop costing a device round trip each.
    let client = BlockCache::for_disk(client, REMOVABLE_DISK_OWNER, wiring.pressure, wiring.audit)
        .map_err(|err| match err {
            DriverError::OutOfMemory => ("device_unallocated", Errno::OutOfMemory),
            fault => ("geometry_unreadable", fault.as_errno()),
        })?;
    if let Some(ledger) = client.ledger() {
        tairix_kernel_core::memstats::MEM_STATS
            .register_ledger(ledger)
            .map_err(|_| ("device_unallocated", Errno::OutOfMemory))?;
    }
    // Wrapping caches the geometry, so the shared device answers it
    // lock-free; a device whose geometry cannot be read is never wrapped.
    let device = SharedBlock::new(client).map_err(|err| ("geometry_unreadable", err.as_errno()))?;
    Ok(SharedDevice {
        endpoint: request.endpoint,
        device: Arc::try_new(device).map_err(|_| ("device_unallocated", Errno::OutOfMemory))?,
        read_only,
        medium,
        health,
        identity,
    })
}

/// Bound the requested extent by the device's live geometry.
///
/// # Errors
///
/// The `(cause, errno)` pair the attach path audits when the extent runs
/// past the end of the device (fail closed — never a clamped window).
fn validate_extent(
    request: &VolumeAttachRequest<'_>,
    device: &SharedDevice,
) -> Result<(), (&'static str, Errno)> {
    let block_count = device.device.geometry().block_count;
    if request
        .first_lba
        .checked_add(request.blocks)
        .is_none_or(|end| end > block_count)
    {
        return Err(("extent_out_of_range", Errno::LengthOutOfRange));
    }
    Ok(())
}

/// Read `len` bytes of whole blocks from device-absolute `lba`. `None` when
/// the allocation is refused or the device refuses the read — the caller
/// fails closed, never guesses.
fn read_blocks_at<B: Block>(client: &mut B, lba: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = tairix_util::fallible::filled(len, 0u8)?;
    client.read_blocks(lba, &mut buf).ok()?;
    Some(buf)
}

/// The mount-policy flags every runtime volume carries: `noexec`, so a
/// program carried in on removable media is not run, plus `ro` when the
/// device's write policy or the recovery posture demands it.
fn mount_flags(read_only: bool) -> MountFlags {
    if read_only {
        MountFlags::NOEXEC.union(MountFlags::READ_ONLY)
    } else {
        MountFlags::NOEXEC
    }
}

/// The mount point's permission template (a runtime mount point has no
/// node in the boot layout tree, so the template travels with the
/// mount). An ownerless format's is its presentation as it stands
/// ([`Presented::removable_now`]), so the mount point is as reachable as its
/// content; every other volume gets the system-owned world-traversable
/// default, writes gated per inode by the volume's own records.
fn mount_template(fstype: VolumeFsType) -> Metadata {
    if records_owners(fstype) {
        Metadata::new(UserId(0), GroupId(0), Mode::from_bits(0o755))
    } else {
        Presented::removable_now(&LATE_STORAGE_GID).template()
    }
}

/// Whether `fstype` records an owner model of its own for every node.
const fn records_owners(fstype: VolumeFsType) -> bool {
    match fstype {
        VolumeFsType::ARXFS | VolumeFsType::Ext4 => true,
        // An archive's owners, where it records any, are its members'
        // writers' and are presented as the attacher's.
        VolumeFsType::Fat32
        | VolumeFsType::Adfs
        | VolumeFsType::Iso9660
        | VolumeFsType::Udf
        | VolumeFsType::Affs
        | VolumeFsType::Zip
        | VolumeFsType::Tar
        | VolumeFsType::Gzip
        | VolumeFsType::Bzip2
        | VolumeFsType::Spark
        | VolumeFsType::ArcFs
        | VolumeFsType::Rar
        | VolumeFsType::Dfs
        | VolumeFsType::Squash => false,
    }
}

/// A fresh uncommitted-write journal for the extent, its
/// mutation-evidence shadow seeded from the window the recognised volume
/// declares (D4c). A volume with no declared window (or an unreadable one)
/// simply holds no evidence; a later re-insert then fails closed to the
/// conflict path. `None` when the journal cannot be allocated.
fn seeded_journal<B: Block>(
    client: &mut B,
    request: &VolumeAttachRequest<'_>,
    block_size: u32,
    evidence: Option<Evidence>,
) -> Option<Arc<SpinLock<RetainedWrites>>> {
    let journal = Arc::try_new(SpinLock::new(RetainedWrites::new(
        block_size,
        // Budget from discovered physical RAM (the growable kernel heap's
        // bootstrap size is no longer the memory to size a cache against);
        // falls back to the bootstrap size before RAM is published.
        CacheBudget::from_backing(tairix_kernel_core::memstats::cache_backing_bytes()),
    )))
    .ok()?;
    if let Some((lba, len)) =
        evidence.and_then(|evidence| evidence_blocks(request, block_size, evidence))
    {
        if let Some(bytes) = read_blocks_at(client, lba, len) {
            journal.lock().set_evidence(lba, &bytes);
        }
    }
    Some(journal)
}

/// The device blocks covering `evidence` in the requested extent, as the
/// first device-absolute LBA and the byte length: rounded out to whole
/// blocks, since the shadow compares blocks. `None` for a window the extent
/// cannot hold.
pub(crate) fn evidence_blocks(
    request: &VolumeAttachRequest<'_>,
    block_size: u32,
    evidence: Evidence,
) -> Option<(u64, usize)> {
    let bs = u64::from(block_size);
    let first = evidence.offset.checked_div(bs)?;
    let end = evidence.offset.checked_add(evidence.len)?.div_ceil(bs);
    if end <= first || end > request.blocks {
        return None;
    }
    let len = usize::try_from((end - first).checked_mul(bs)?).ok()?;
    Some((request.first_lba.checked_add(first)?, len))
}

/// What the requested extent holds, recognised exactly as the volume manager
/// recognised it. `None` for nothing attachable, a RAID member, or an extent
/// that cannot be read — the caller then holds no evidence and claims no
/// re-insert, failing closed.
fn recognise_extent<B: Block>(
    client: &mut B,
    request: &VolumeAttachRequest<'_>,
) -> Option<ProbedVolume> {
    let window = PartitionBlock::new(client, request.first_lba, request.blocks).ok()?;
    let mut extent = ByteDevice::new(window).ok()?;
    match tairix_fsprobe::recognise(&mut extent).ok()?? {
        Recognised::Volume(volume) => Some(volume),
        Recognised::RaidMember(_) | Recognised::RigidDiskBlock => None,
    }
}

/// Audit how a recovery of the volume `name` resolved: a re-insert's replay or
/// an answer carried out (`proof`), a conflict, or a medium held for an
/// answer, each with the byte count it concerns.
fn audit_recovery_outcome(
    audit: &'static (dyn Sink + Sync),
    name: &str,
    outcome: &RecoveryOutcome,
    journal: &Arc<SpinLock<RetainedWrites>>,
    proof: Proof,
) {
    let retained = || journal.lock().retained_bytes();
    match *outcome {
        RecoveryOutcome::Replayed(bytes) => match proof {
            Proof::Answer(by) => audit_answer(audit, name, (by, ReplayAnswer::Write), bytes),
            Proof::Device | Proof::Unproven => audit_bytes(
                audit,
                (VOLUME_REINSERT_REPLAYED, Level::Info),
                "volume-service: re-inserted volume proven unmutated on its own device; \
                 retained writes replayed and committed",
                name,
                (None, "replayed_bytes", bytes),
            ),
        },
        RecoveryOutcome::Discarded(bytes, by) => {
            audit_answer(audit, name, (by, ReplayAnswer::Discard), bytes);
        }
        RecoveryOutcome::Unconfirmed => audit_bytes(
            audit,
            (VOLUME_REINSERT_UNCONFIRMED, Level::Warn),
            "volume-service: re-inserted volume proven unmutated on a device that does not \
             prove it its own; mounted read-only until it is answered for",
            name,
            (None, "retained_bytes", retained()),
        ),
        RecoveryOutcome::Conflict(cause) => audit_bytes(
            audit,
            (VOLUME_REINSERT_CONFLICT, Level::Warn),
            "volume-service: re-inserted volume could not be proven \
             unmutated; mounted read-only with the retained set kept",
            name,
            (Some(cause), "retained_bytes", retained()),
        ),
    }
}

/// Record the answer `answer`, on `by`'s authority, carried out for the held
/// writes of the volume `name`, with the `bytes` it wrote or gave up.
fn audit_answer(
    audit: &'static (dyn Sink + Sync),
    name: &str,
    (by, answer): (DeviceAuthority, ReplayAnswer),
    bytes: u64,
) {
    let (message, cause, key) = match answer {
        ReplayAnswer::Write => (
            "volume-service: held writes written to the medium on an answer",
            "written",
            "replayed_bytes",
        ),
        ReplayAnswer::Discard => (
            "volume-service: held writes discarded on an answer",
            "discarded",
            "discarded_bytes",
        ),
    };
    log(
        audit,
        &Event {
            level: Level::Warn,
            id: VOLUME_REPLAY_ANSWERED,
            message,
            fields: &[
                Field {
                    key: "volume",
                    value: FieldValue::Str(name),
                },
                Field {
                    key: "cause",
                    value: FieldValue::Str(cause),
                },
                Field {
                    key: "authority",
                    value: FieldValue::Str(by.cause()),
                },
                Field {
                    key,
                    value: FieldValue::UnsignedInt(bytes),
                },
            ],
        },
    );
}

/// Record `id` at `level`, `message`, about the volume `name`: its `cause`
/// where it carries one, then the byte count `key` names.
fn audit_bytes(
    audit: &'static (dyn Sink + Sync),
    (id, level): (EventId, Level),
    message: &'static str,
    name: &str,
    (cause, key, bytes): (Option<&str>, &'static str, u64),
) {
    let volume = Field {
        key: "volume",
        value: FieldValue::Str(name),
    };
    let count = Field {
        key,
        value: FieldValue::UnsignedInt(bytes),
    };
    match cause {
        Some(cause) => {
            let cause = Field {
                key: "cause",
                value: FieldValue::Str(cause),
            };
            log(
                audit,
                &Event {
                    level,
                    id,
                    message,
                    fields: &[volume, cause, count],
                },
            );
        }
        None => {
            log(
                audit,
                &Event {
                    level,
                    id,
                    message,
                    fields: &[volume, count],
                },
            );
        }
    }
}

impl VolumeService for RuntimeVolumeService {
    fn attach(
        &self,
        request: &VolumeAttachRequest<'_>,
        publisher: Option<u32>,
    ) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        let audit = wiring.audit;
        // The frame validated the name as short ASCII; re-derive the &str.
        let name = core::str::from_utf8(request.name).map_err(|_| Errno::OutOfRange)?;
        let refused = |cause, errno| Self::refuse_attach(audit, name, cause, errno);

        // The live mount table must exist (the boot volumes are up).
        let vfs = LATE_FILESYSTEM
            .vfs()
            .map_err(|err| refused("no_mount_table", err))?;
        self.retire_unused_devices();
        // Every volume on this disk drives the one shared client over the
        // one staging window, one operation at a time (see `DeviceSlot`).
        let pin = self
            .pin_device(request.endpoint, request.window)
            .map_err(|errno| refused("registry_full", errno))?;
        let _op = pin.op.lock();
        // A window outlives its publication only while an operation holds
        // it, and its client is answered nothing but stale.
        if self.retracted(pin.endpoint, pin.window) {
            return Err(refused("publication_retracted", Errno::Stale));
        }
        let device = self
            .connected(&pin, request, wiring)
            .map_err(|(cause, errno)| refused(cause, errno))?;
        validate_extent(request, &device).map_err(|(cause, errno)| refused(cause, errno))?;
        // Judged under the device's lock, which every attach and recovery on it
        // holds: no other name would help a medium attached already.
        if self.attached_over(request) {
            return Err(refused("volume_attached", Errno::Busy));
        }
        let mut disk = device.window();

        // The kernel names the volume from its own probe, never from the
        // driver that will serve it, so no driver can claim another
        // volume's identity.
        let recognised =
            recognise_extent(&mut disk, request).filter(|volume| volume.fstype == request.fstype);
        // A re-insert of a surprise-removed volume is recovered in place —
        // replayed where its device proves it, else held read-only with its
        // retained set — never re-attached as a duplicate (D4c); a medium two
        // or more could be attaches afresh, read-only.
        let lookalike = match self
            .claim_reinsert_target(recognised.as_ref(), device.identity)
            .map_err(|errno| refused("recovery_unclaimed", errno))?
        {
            Reinsert::Fresh => false,
            Reinsert::Lookalikes => true,
            Reinsert::One(target, _claim, proof) => {
                return self.recover(request, publisher, wiring, &device, (&target, proof));
            }
        };
        // A name another volume holds is answered before the volume is judged,
        // so the volume manager tries its next candidate at once; a twin of
        // the volume holding it is named beside it as it enters.
        let holder = self.holder_of(vfs, name);
        if !holder.admits(recognised.as_ref().map(|volume| volume.identity)) {
            return Err(Self::name_taken(audit, name));
        }
        let Some(probed) = recognised else {
            return Err(refused("volume_unrecognised", Errno::BadMagic));
        };
        let publisher =
            publisher.ok_or_else(|| refused("no_publisher", Errno::PermissionDenied))?;
        if probed.identity == [0; 16] {
            return Err(refused("identity_unpublishable", Errno::OutOfRange));
        }
        let (volume, served) = self
            .fresh_volume(
                request,
                wiring,
                (&device, disk),
                (&probed, name, publisher, lookalike),
            )
            .map_err(|(cause, errno)| refused(cause, errno))?;
        // Released as the attach returns, when a surprise removal that
        // landed while the volume was built is applied.
        let (claim, renamed) = self.enter(volume, vfs).map_err(|(cause, errno)| {
            self.retire_served(Some(&served), None);
            if errno == Errno::AlreadyExists {
                Self::name_taken(audit, name)
            } else {
                refused(cause, errno)
            }
        })?;
        let shown = renamed.as_deref().unwrap_or(name);
        let node = publish_volume_node(wiring.tree, publisher, request.fstype, served.id())
            .map_err(|err| {
                self.retract(&claim.id);
                Self::refuse_attach(audit, shown, "volume_node_unpublished", err)
            })?;
        self.set_node(&claim.id, Some((publisher, node)));
        Self::audit_awaiting(
            audit,
            shown,
            (claim.id != probed.identity).then_some(name),
            lookalike,
        );
        Ok(())
    }

    fn detach(&self, request: &VolumeDetachRequest, caller: &Principal<'_>) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        if self.images.holds(&request.volume_id) {
            return self.detach_image(
                wiring.audit,
                &request.volume_id,
                request.mode,
                Some(caller),
                "ejected",
            );
        }
        if self.network.holds(&request.volume_id) {
            return self.with_held_on(wiring, |held| {
                self.network.detach(wiring, request, caller, held)
            });
        }
        // The user at the seat may eject a removable device's volume, and
        // only as a plain detach: a volume still in use is refused as one is.
        // The claim decides; this refuses short of the device's lock a detach
        // the claim would refuse.
        let authority = if caller.may_mount() {
            DeviceAuthority::Mount
        } else if caller.at_seat
            && request.mode == DetachMode::Plain
            && self.removable(&request.volume_id)
        {
            DeviceAuthority::Seat
        } else {
            let Some((name, _)) = self.attached_device(&request.volume_id) else {
                return Err(Errno::NotFound);
            };
            return Err(Self::refuse_detach(
                wiring.audit,
                &name,
                "no_mount_authority",
                Errno::PermissionDenied,
                request.mode,
            ));
        };
        self.detach_volume(&request.volume_id, request.mode, authority, wiring.audit)
    }

    fn read(
        &self,
        volume: u64,
        lba: u64,
        len: usize,
        deliver: &mut ChunkSink<'_>,
    ) -> Result<(), Errno> {
        self.wiring()?;
        self.served(volume)?.read(lba, len, deliver)
    }

    fn write(
        &self,
        volume: u64,
        lba: u64,
        len: usize,
        fill: &mut ChunkSource<'_>,
    ) -> Result<(), Errno> {
        self.wiring()?;
        self.served(volume)?.write(lba, len, fill)
    }

    fn ctl(&self, volume: u64, ctl: &VolumeCtl) -> Result<Option<VolumeInfo>, Errno> {
        self.wiring()?;
        self.served(volume)?.ctl(ctl)
    }

    fn archive_read(
        &self,
        volume: u64,
        region: u8,
        offset: u64,
        len: usize,
        deliver: &mut ChunkSink<'_>,
    ) -> Result<usize, Errno> {
        self.wiring()?;
        self.served(volume)?
            .archive_read(region, offset, len, deliver)
    }

    fn archive_write(
        &self,
        volume: u64,
        region: u8,
        offset: u64,
        len: usize,
        fill: &mut ChunkSource<'_>,
    ) -> Result<(), Errno> {
        self.wiring()?;
        self.served(volume)?
            .archive_write(region, offset, len, fill)
    }

    fn awaiting_server(&self, volume: u64) -> Result<(), Errno> {
        self.wiring()?;
        if self.images.serves(volume) {
            return self.images.awaiting_server(volume);
        }
        let state = self.state.lock();
        let entry = state
            .iter()
            .find(|v| v.granted_as(volume))
            .ok_or(Errno::NotFound)?;
        match entry.mount.server() {
            None => Ok(()),
            Some(_) => Err(Errno::AlreadyExists),
        }
    }

    fn serve(&self, volume: u64, offer: &ServeOffer, channel: ServeChannel) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        if self.images.serves(volume) {
            return self.serve_image(wiring, volume, offer, channel);
        }
        // Taken in turn with the attaches, recoveries and detaches on the
        // volume's device, so a serve never races one.
        let (endpoint, window) = self.served_device(volume)?;
        let pin = self.pin_device(endpoint, window)?;
        let _op = pin.op.lock();
        let (_claim, target) = self.claim_awaiting(volume, (endpoint, window))?;
        let device = self
            .device_for(endpoint, window)
            .ok_or(Errno::DeviceOffline)?;
        let server = channel.endpoint.id().0;
        if let Err((cause, errno)) = Self::mount_served(&target, offer, channel, &device, wiring) {
            self.retract_unserved(&target, wiring.audit, cause, errno);
            return Err(errno);
        }
        if let Some(entry) = self.state.lock().iter_mut().find(|v| v.id == target.id) {
            entry.mount = Mount::Mounted {
                format: offer.format,
                server: Some(server),
            };
        }
        let (event, message) = if target.mounted_as.is_some() {
            (
                VOLUME_SERVE_RESUMED,
                "volume-service: a filesystem driver serves the volume again",
            )
        } else {
            (
                VOLUME_ATTACHED,
                "volume-service: runtime volume served, mounted and published",
            )
        };
        Self::audit_event(wiring.audit, event, message, &target.name, None);
        if !target.served.read_only() {
            Self::audit_write_refusal(wiring.audit, &target.name, offer.write_refusal);
        }
        Ok(())
    }

    fn refuse(&self, volume: u64, why: DriverError) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        if self.images.serves(volume) {
            return self.refuse_image(wiring, volume, why);
        }
        let (endpoint, window) = self.served_device(volume)?;
        let pin = self.pin_device(endpoint, window)?;
        let _op = pin.op.lock();
        let (_claim, target) = self.claim_awaiting(volume, (endpoint, window))?;
        self.retract_unserved(&target, wiring.audit, "driver_refused", why.as_errno());
        Ok(())
    }

    fn offer(
        &self,
        server: &OfferingServer<'_>,
        offer: &NetworkOffer<'_>,
        id: OfferId,
        channel: ServeChannel,
    ) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        self.network.offer(wiring, server, offer, id, channel)
    }

    fn process_ended(&self, process: ProcId) {
        if let Ok(wiring) = self.wiring() {
            self.network.process_ended(wiring, process);
        }
    }

    fn attach_offered(
        &self,
        caller: &Principal<'_>,
        process: ProcId,
        offer: OfferId,
        attach: &NetworkAttach<'_>,
    ) -> Result<NetworkAttachReply, Errno> {
        let wiring = self.wiring()?;
        self.with_held_on(wiring, |held| {
            self.network.attach(
                wiring,
                network::Attacher { caller, process },
                offer,
                attach,
                &|name| self.name_reserved(name),
                held,
            )
        })
    }

    fn offer_ctl(&self, server: u64, offer: OfferId, op: FsserveCtl) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        self.network.ctl(wiring, server, offer, op, &|gone| {
            self.retire_images_on(gone);
        })
    }

    fn attach_image(
        &self,
        caller: &Principal<'_>,
        source: ImageSource,
        attach: &ImageAttach<'_>,
        answer: AnswerSink<'_>,
    ) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        self.attach_image_volume(wiring, caller, source, attach, answer)
    }

    fn removals(&self) -> Result<Vec<VolumeRemovalRecord>, Errno> {
        self.wiring()?;
        let mut kept = Vec::new();
        kept.try_reserve_exact(VOLUME_REMOVALS_KEPT)
            .map_err(|_| Errno::OutOfMemory)?;
        kept.extend(self.removals.lock().kept.iter().copied());
        Ok(kept)
    }

    fn retitle(
        &self,
        caller: &Principal<'_>,
        volume_id: &[u8; 16],
        title: &VolumeTitle,
    ) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        let audit = wiring.audit;
        if self.images.holds(volume_id) {
            return self.retitle_image(audit, caller, volume_id, title);
        }
        if self.attaches(volume_id) {
            return self.retitle_device(audit, caller, volume_id, title);
        }
        // A share's title is its server's, and a boot volume is the system's.
        let (cause, errno) = if self.network.holds(volume_id) {
            ("share_titled_by_server", Errno::NotSupported)
        } else if LATE_FILESYSTEM.volume_of(volume_id).is_some() {
            ("system_volume", Errno::NotSupported)
        } else {
            ("identity_not_attached", Errno::NotFound)
        };
        Err(refuse_retitle(audit, &shown_name(volume_id), cause, errno))
    }

    fn replay(&self, caller: &Principal<'_>, request: &VolumeReplayRequest) -> Result<(), Errno> {
        let wiring = self.wiring()?;
        self.answer_held(wiring, caller, request)
    }
}

impl RuntimeVolumeService {
    /// The volume `probed` is over a fresh attach of `request` as `name`: its
    /// journal seeded from the evidence window it declares, its extent
    /// windowed through that journal under a fresh handle, and the served
    /// volume its driver is granted — read-only where the device is, or where
    /// volumes of its identity hold writes it may be the medium of
    /// (`lookalike`).
    ///
    /// # Errors
    ///
    /// `(cause, errno)` pairs the attach path audits.
    fn fresh_volume(
        &self,
        request: &VolumeAttachRequest<'_>,
        wiring: &Wiring,
        (device, mut disk): (&SharedDevice, OwnedBlockWindow<BlockCache<BlkClient>>),
        (probed, name, publisher, lookalike): (&ProbedVolume, &str, u32, bool),
    ) -> Result<(AttachedVolume, Arc<ServedVolume>), (&'static str, Errno)> {
        // Everything that can fail comes before the served volume is filed,
        // so a refusal leaves nothing in service.
        let name = held_text(name)?;
        let path = storage_path(&name)?;
        let journal = seeded_journal(&mut disk, request, device.block_size(), probed.evidence)
            .ok_or(("journal_unallocated", Errno::OutOfMemory))?;
        let journaled = JournaledBlock::new(disk, Arc::clone(&journal), wiring.pressure);
        let window = PartitionBlock::new(journaled, request.first_lba, request.blocks)
            .map_err(|err| ("window_invalid", err.as_errno()))?;
        let handle = DriverHandle::from_raw(self.next_handle.fetch_add(1, Ordering::Relaxed))
            .map_err(|_| ("handle_invalid", Errno::OutOfRange))?;
        let served = self
            .new_served(window, device.read_only || lookalike)
            .map_err(|err| ("served_volume_unbuilt", err))?;
        let volume = AttachedVolume {
            class: device_class(wiring.tree, publisher),
            id: probed.identity,
            identity: probed.identity,
            name,
            title: probed_title(probed.label()),
            path,
            handle,
            endpoint: request.endpoint,
            window: request.window,
            device: device.identity,
            publisher,
            journal,
            fstype: request.fstype,
            mount: Mount::Pending,
            served: Some(Arc::clone(&served)),
            node: None,
            first_lba: request.first_lba,
            blocks: request.blocks,
            served_extent: (request.first_lba, request.blocks),
            availability: Availability::Available,
            claimed: true,
        };
        Ok((volume, served))
    }

    /// The commit a detach makes of a volume in `availability`, or why it
    /// cannot. A surprise-removed volume never detaches implicitly: giving up
    /// its retained (or already lost) writes is the deliberate, separately
    /// audited force, which still commits a healthy volume when it can.
    fn final_commit(
        &self,
        availability: Availability,
        live: (bool, Option<&mut Box<dyn KernelFs>>),
        device: (u64, u64),
        journal: &Arc<SpinLock<RetainedWrites>>,
    ) -> Option<(&'static str, Errno)> {
        match availability {
            Availability::Available => self.commit_live(live, device, journal).err(),
            Availability::UnavailableDirty => writes_refusal(
                "volume_unavailable_dirty",
                MountAvailability::UnavailableDirty,
            ),
            Availability::UnavailableLost => writes_refusal(
                "volume_unavailable_lost",
                MountAvailability::UnavailableLost,
            ),
            // A conflicted volume's device is live, but its journal still
            // holds the retained set: a plain detach would discard it
            // silently.
            Availability::RecoveryConflict => writes_refusal(
                "volume_recovery_conflict",
                MountAvailability::RecoveryConflict,
            ),
            // Nor may a plain detach give up what still awaits an answer.
            Availability::ReplayUnconfirmed => writes_refusal(
                "volume_replay_unconfirmed",
                MountAvailability::ReplayUnconfirmed,
            ),
        }
    }

    /// Flush and commit a live volume before it detaches, through the device
    /// at `(endpoint, window)` and, where a driver `served` it, its driver's
    /// filesystem `fs`. A volume no driver serves has no filesystem state to
    /// flush: what a lost driver held unpublished went with it.
    fn commit_live(
        &self,
        (served, fs): (bool, Option<&mut Box<dyn KernelFs>>),
        (endpoint, window): (u64, u64),
        journal: &Arc<SpinLock<RetainedWrites>>,
    ) -> Result<(), (&'static str, Errno)> {
        let live = if served {
            Some(fs.ok_or(("driver_missing", Errno::NotImplemented))?)
        } else {
            None
        };
        commit_for_detach(live, self.device_for(endpoint, window).as_ref(), journal)
    }

    /// `op`, given what the volumes held on a network volume need as it
    /// leaves: the image volumes on it settled first, and retired after.
    fn with_held_on<T>(&self, wiring: &Wiring, op: impl FnOnce(network::HeldOn<'_>) -> T) -> T {
        op(network::HeldOn {
            settle: &|on, force| self.settle_image_dependents(on, force, wiring.audit),
            departed: &|gone| self.retire_images_on(gone),
        })
    }

    /// Detach the volume `id`; when `mode` forces it, revoke the descriptors
    /// holding its nodes, withdraw the binds standing within it, and discard
    /// what cannot be committed. Only a volume recorded lost is forced by
    /// [`DetachMode::Lost`]: a dirty or conflicted one keeps its retained set.
    ///
    /// # Errors
    ///
    /// As [`VolumeService::detach`]: a plain detach is refused while a
    /// descriptor holds a node or a bind stands within the volume.
    fn detach_volume(
        &self,
        id: &[u8; 16],
        mode: DetachMode,
        authority: DeviceAuthority,
        audit: &'static (dyn Sink + Sync),
    ) -> Result<(), Errno> {
        let refuse = |name: &str, cause: &'static str, errno: Errno| -> Errno {
            Self::refuse_detach(audit, name, cause, errno, mode)
        };
        self.retire_unused_devices();
        let Some((named, device)) = self.attached_device(id) else {
            return Err(refuse(
                UNKNOWN_VOLUME,
                "identity_not_attached",
                Errno::NotFound,
            ));
        };
        // A volume still on its device is detached under that device's lock,
        // so its final commit takes the disk's one client in turn with the
        // other volumes on it; one whose device is gone has nothing to commit
        // to.
        let pin = device
            .map(|(endpoint, window)| self.pin_device(endpoint, window))
            .transpose()
            .map_err(|errno| refuse(&named, "registry_full", errno))?;
        let _op = pin.as_ref().map(|pin| pin.op.lock());
        let (_claim, target) = match self.claim_for_detach(id, device, authority, named) {
            DetachClaim::Held(claim, target) => (claim, target),
            // Detached, or retracted by a surprise removal, while this waited:
            // the goal state is reached.
            DetachClaim::Gone => return Ok(()),
            DetachClaim::Busy(name) => return Err(refuse(&name, "volume_busy", Errno::Busy)),
            DetachClaim::Unauthorised(name) => {
                return Err(refuse(&name, "no_mount_authority", Errno::PermissionDenied))
            }
        };
        let DetachTarget {
            name,
            handle,
            endpoint,
            window,
            journal,
            availability,
            served,
        } = target;
        let force = mode.forces(availability == Availability::UnavailableLost);
        let refused = |cause: &'static str, errno: Errno| -> Errno { refuse(&name, cause, errno) };
        // Ahead of this volume's own locks: an image volume's flush reaches
        // the file it holds on this one.
        self.settle_image_dependents(handle, force, audit)
            .map_err(|(cause, errno)| refused(cause, errno))?;
        let vfs = LATE_FILESYSTEM
            .vfs()
            .map_err(|err| refused("no_mount_table", err))?;
        // The table's own word, not the registry's: a reattach the heap
        // refused leaves a volume once mounted out of it, still detachable.
        let mounted = vfs.mounts().attachment(handle).is_some();
        let binds = if force {
            BindsWithin::Withdraw
        } else {
            BindsWithin::Refuse
        };
        // Asked before anything is revoked or discarded, so a volume the table
        // would keep loses nothing to a detach that cannot happen.
        if mounted {
            vfs.mounts()
                .detachable(handle, binds)
                .map_err(|err| refused("not_detachable", err.to_errno()))?;
        }

        // Held from the count of the volume's open nodes to the retraction:
        // no pin is taken meanwhile, no write lands between the final commit
        // and the retraction, and an operation that resolved the volume
        // before it left finds its projection gone, or reaches the
        // fail-closed stand-in instead of a driver whose writes would be
        // acknowledged and then dropped with it.
        let driver = LATE_FILESYSTEM.driver(handle).ok();
        let nodes = LATE_FILESYSTEM.nodes(handle);
        let mut fs = driver.as_deref().map(DriverLock::lock);
        let open = settle_holds(nodes.as_deref(), fs.as_deref_mut(), force);
        if open != 0 && !force {
            return Err(Self::refuse_open_nodes(audit, &name, open, mode));
        }

        let commit_refusal = self.final_commit(
            availability,
            (served, fs.as_deref_mut()),
            (endpoint, window),
            &journal,
        );
        let discarded = match commit_refusal {
            None => None,
            Some((cause, errno)) => {
                if !force {
                    return Err(refused(cause, errno));
                }
                // The audited force-discard: read what is being given up
                // before wiping it, so the loss is never silent. A lost
                // journal reports zero retained bytes — that loss was
                // already on record at the surprise-removal transition.
                let mut journal = journal.lock();
                let bytes = journal.retained_bytes();
                journal.discard_all();
                Some((cause, bytes))
            }
        };

        // Retract, still under the driver's lock: the projections leave the
        // table and the stand-in takes the driver's place, so a held
        // descriptor answers stale; then the volume leaves the registry, the
        // tree and the namespace. The claim kept a surprise removal off the
        // entry, and the disk's client closes once no operation holds its
        // slot.
        if mounted {
            vfs.mounts_write()
                .detach(handle, binds)
                .map_err(|err| refused("not_detachable", err.to_errno()))?;
        }
        if let Some(fs) = fs.as_deref_mut() {
            *fs = Box::new(UnavailableFs);
        }
        self.retract(id);
        drop(fs);
        audit_detach_outcome(audit, &name, Forced::of(discarded, open), authority);
        Ok(())
    }
}

/// The refusal, audited for `cause`, that a plain detach of a volume listed
/// as `listed` earns from its writes.
fn writes_refusal(cause: &'static str, listed: MountAvailability) -> Option<(&'static str, Errno)> {
    listed
        .plain_detach_refusal()
        .map(|(errno, _)| (cause, errno))
}

/// What a departing volume's unpublished writes need of its detach.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Writes {
    /// A driver serves the volume: it flushes first, refused without a force
    /// where the flush fails.
    Served,
    /// Its driver went, and took what it held unpublished with it: there is
    /// nothing to flush, and a plain detach goes ahead.
    Gone,
    /// They were lost with the volume's backing: refused without a force,
    /// so the loss is acknowledged.
    Lost,
}

/// What a force detach gave up beyond a plain one: the open nodes it revoked
/// and the retained writes it discarded.
struct Forced {
    /// Why a plain detach was refused.
    cause: &'static str,
    discarded_bytes: u64,
    revoked: usize,
}

impl Forced {
    /// What a detach that discarded `discarded` — the refused commit's cause
    /// and the bytes given up — and revoked `revoked` open nodes gave up, or
    /// `None` for one that gave up nothing.
    fn of(discarded: Option<(&'static str, u64)>, revoked: usize) -> Option<Self> {
        match (discarded, revoked) {
            (None, 0) => None,
            (None, revoked) => Some(Self {
                cause: "nodes_open",
                discarded_bytes: 0,
                revoked,
            }),
            (Some((cause, discarded_bytes)), revoked) => Some(Self {
                cause,
                discarded_bytes,
                revoked,
            }),
        }
    }
}

/// The level a detach in `mode` refused with `errno` is recorded at: an idle
/// detach that found its volume still in use was answered, not refused.
fn refusal_level(mode: DetachMode, errno: Errno) -> Level {
    if mode.left_in_use(errno) {
        Level::Info
    } else {
        Level::Warn
    }
}

/// Record `id`, `message`, about the volume `name` for `cause`.
fn record(
    audit: &'static (dyn Sink + Sync),
    level: Level,
    id: EventId,
    message: &'static str,
    name: &str,
    cause: &str,
) {
    log(
        audit,
        &Event {
            level,
            id,
            message,
            fields: &[
                Field {
                    key: "volume",
                    value: FieldValue::Str(name),
                },
                Field {
                    key: "cause",
                    value: FieldValue::Str(cause),
                },
            ],
        },
    );
}

/// The authority `caller` retitles device volume `volume` on, decided under
/// its claim, or why not: a format taking a title, the mount authority over
/// any device's volume or the user at the seat over a removable one, and a
/// volume a driver serves writably with nothing else acting on it.
fn retitle_authority(
    volume: &AttachedVolume,
    caller: &Principal<'_>,
) -> Result<DeviceAuthority, (&'static str, Errno)> {
    if !volume.fstype.takes_title() {
        return Err(("untitled_format", Errno::NotSupported));
    }
    let authority = match (caller.may_mount(), caller.at_seat) {
        (true, _) => DeviceAuthority::Mount,
        (false, true) => DeviceAuthority::Seat,
        (false, false) => return Err(NO_MOUNT_AUTHORITY),
    };
    if !authority.reaches(volume.class) {
        return Err(NO_MOUNT_AUTHORITY);
    }
    if volume.claimed {
        return Err(("volume_busy", Errno::Busy));
    }
    match (volume.availability, volume.mount.server()) {
        (Availability::Available, Some(_)) => Ok(authority),
        (Availability::RecoveryConflict | Availability::ReplayUnconfirmed, Some(_)) => {
            Err(("read_only", Errno::ReadOnly))
        }
        _ => Err(("volume_unserved", Errno::DeviceOffline)),
    }
}

/// The authority `caller` answers for a volume's held writes on, judged before
/// the volume is looked at: the mount authority's, or the seat's for the
/// process holding it while it holds the seat's own capability. The claim then
/// decides whether that authority reaches the volume.
fn answering_authority(caller: &Principal<'_>) -> Option<DeviceAuthority> {
    if caller.may_mount() {
        Some(DeviceAuthority::Mount)
    } else if caller.at_seat && caller.caps.holds(CapabilityId::DISPLAY) {
        Some(DeviceAuthority::Seat)
    } else {
        None
    }
}

/// Whether `caller` may write the root of the volume the catalog shows as
/// `name`, judged as any write there is: by the volume's own records, the
/// presentation it is mounted under, and its mount's posture.
fn root_writable(caller: &Principal<'_>, name: &str) -> Result<(), (&'static str, Errno)> {
    let path = storage_text(name)?;
    FS_SERVICE
        .access(
            caller.uid,
            caller.caps,
            At {
                start: Start::Root,
                path: &path,
            },
            Wanted::WRITE,
            FinalLink::Follow,
        )
        .map_err(|errno| match errno {
            Errno::ReadOnly => ("read_only", Errno::ReadOnly),
            Errno::PermissionDenied => ("root_not_writable", Errno::PermissionDenied),
            errno => ("root_unreachable", errno),
        })
}

/// Write `title` through the driver registered as `handle`, its volume held
/// by the caller's claim against every other operation: `listed` is told once
/// the driver holds the title, and the mount listing titles the volume then.
fn write_held_title(
    handle: DriverHandle,
    title: &VolumeTitle,
    listed: impl FnOnce(),
) -> Result<(), (&'static str, Errno)> {
    let driver = LATE_FILESYSTEM
        .driver(handle)
        .map_err(|_| ("volume_unserved", Errno::DeviceOffline))?;
    let mut fs = driver.lock();
    write_title(&mut *fs, title, || {
        listed();
        let _ = LATE_FILESYSTEM.retitled(handle, *title);
    })
}

/// Write `title` through `fs`, the volume's driver, and flush it, telling
/// `listed` once the driver holds the title: its writeback publishes it then,
/// whether or not the flush succeeds. The title it replaces is never read,
/// and the driver answers for its format, so one that keeps no title says so
/// before a volume that takes no writes is refused for that.
fn write_title<F: FilesystemLabel + FilesystemWrite>(
    fs: &mut F,
    title: &VolumeTitle,
    listed: impl FnOnce(),
) -> Result<(), (&'static str, Errno)> {
    fs.set_label(title).map_err(driver_refusal)?;
    listed();
    fs.flush().map_err(|why| ("flush_failed", why.as_errno()))
}

/// Why a driver's refusal of a title refuses the retitle, and what it answers
/// its caller: a format that keeps none is `NotSupported`, never the
/// `NotImplemented` of a service not yet installed.
const fn driver_refusal(why: DriverError) -> (&'static str, Errno) {
    match why {
        DriverError::Unsupported => ("untitled_format", Errno::NotSupported),
        DriverError::ReadOnly => ("read_only", Errno::ReadOnly),
        why => ("title_refused", why.as_errno()),
    }
}

/// Audit the refused retitle of the volume shown as `name`, for `cause`, and
/// hand back `errno`: a refusal of the caller's authority is a warning, any
/// other information.
fn refuse_retitle(
    audit: &'static (dyn Sink + Sync),
    name: &str,
    cause: &'static str,
    errno: Errno,
) -> Errno {
    record(
        audit,
        judged_level(errno),
        VOLUME_RETITLE_REFUSED,
        RETITLE_REFUSED,
        name,
        cause,
    );
    errno
}

/// The level a refusal answering `errno` is recorded at: one of the caller's
/// authority is a warning, any other information.
fn judged_level(errno: Errno) -> Level {
    if errno == Errno::PermissionDenied {
        Level::Warn
    } else {
        Level::Info
    }
}

/// Audit the retitle of the volume shown as `name`, on the authority `cause`
/// names: its owner's, the mount authority's or the seat's.
fn audit_retitled(audit: &'static (dyn Sink + Sync), name: &str, cause: &'static str) {
    record(
        audit,
        Level::Info,
        VOLUME_RETITLED,
        "volume-service: volume retitled",
        name,
        cause,
    );
}

/// The catalog name the volume published as `id` is shown under, for the
/// audit of one no registry here holds: `unknown` where the forest shows it
/// nowhere or its name cannot be copied.
fn shown_name(id: &[u8; 16]) -> Cow<'static, str> {
    VOLUME_FOREST
        .shown_name(id)
        .map_or(Cow::Borrowed(UNKNOWN_VOLUME), Cow::Owned)
}

/// The title a probed `label` is listed under: as much of it as a title
/// holds, cut between characters, or none for a label that is no text.
fn probed_title(label: &[u8]) -> VolumeTitle {
    let Ok(text) = core::str::from_utf8(label) else {
        return VolumeTitle::EMPTY;
    };
    let mut end = text.len().min(VOLUME_TITLE_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    VolumeTitle::new(&text[..end]).unwrap_or(VolumeTitle::EMPTY)
}

/// Record `id`, `message`: the volume `name` was retired for `cause`, and
/// what became of it.
fn record_retired(
    audit: &'static (dyn Sink + Sync),
    id: EventId,
    message: &'static str,
    name: &str,
    cause: &str,
    outcome: &str,
) {
    log(
        audit,
        &Event {
            level: Level::Warn,
            id,
            message,
            fields: &[
                Field {
                    key: "volume",
                    value: FieldValue::Str(name),
                },
                Field {
                    key: "cause",
                    value: FieldValue::Str(cause),
                },
                Field {
                    key: "outcome",
                    value: FieldValue::Str(outcome),
                },
            ],
        },
    );
}

/// Audit a completed detach on `authority`: the clean withdrawal, or the
/// force-unmount and what it gave up, and a removable device's volume ejected
/// by the user at the seat.
fn audit_detach_outcome(
    audit: &'static (dyn Sink + Sync),
    name: &str,
    forced: Option<Forced>,
    authority: DeviceAuthority,
) {
    if authority == DeviceAuthority::Seat {
        RuntimeVolumeService::audit_event(
            audit,
            VOLUME_EJECTED_AT_SEAT,
            "volume-service: removable volume ejected by the user at the seat",
            name,
            None,
        );
    }
    let Some(forced) = forced else {
        RuntimeVolumeService::audit_event(
            audit,
            VOLUME_DETACHED,
            "volume-service: runtime volume flushed, unmounted, and withdrawn",
            name,
            None,
        );
        return;
    };
    log(
        audit,
        &Event {
            level: Level::Warn,
            id: VOLUME_FORCE_UNMOUNTED,
            message: "volume-service: volume force-unmounted over what a plain detach refuses",
            fields: &[
                Field {
                    key: "volume",
                    value: FieldValue::Str(name),
                },
                Field {
                    key: "cause",
                    value: FieldValue::Str(forced.cause),
                },
                Field {
                    key: "discarded_bytes",
                    value: FieldValue::UnsignedInt(forced.discarded_bytes),
                },
                Field {
                    key: "revoked_nodes",
                    value: FieldValue::UnsignedInt(forced.revoked as u64),
                },
            ],
        },
    );
}

/// What a detach gave up to take its volume down.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct GivenUp {
    /// The descriptors it revoked.
    revoked: usize,
    /// Its driver could not flush what it held.
    unflushed: bool,
}

/// Take the volume registered for `handle`, published as `volume_id`, out of
/// the namespace under every one of its lanes: its holds settled — let go
/// when `force` — and its driver asked to flush what its `writes` still
/// hold, then its projections, registration and identity withdrawn.
///
/// # Errors
///
/// `(cause, errno)` for what kept it attached: nodes held or a refused flush
/// without `force`, writes lost without `force`, or a projection that cannot
/// leave.
fn take_down(
    handle: DriverHandle,
    volume_id: [u8; 16],
    force: bool,
    writes: Writes,
) -> Result<GivenUp, (&'static str, Errno)> {
    let vfs = LATE_FILESYSTEM
        .vfs()
        .map_err(|errno| ("no_mount_table", errno))?;
    if writes == Writes::Lost && !force {
        if let Some(refused) = writes_refusal(
            "volume_unavailable_lost",
            MountAvailability::UnavailableLost,
        ) {
            return Err(refused);
        }
    }
    let binds = if force {
        BindsWithin::Withdraw
    } else {
        BindsWithin::Refuse
    };
    // Asked before a hold is let go, so a volume the table would keep loses
    // nothing to a detach that cannot happen.
    vfs.mounts()
        .detachable(handle, binds)
        .map_err(|err| ("not_detachable", err.to_errno()))?;
    let driver = LATE_FILESYSTEM.driver(handle).ok();
    let nodes = LATE_FILESYSTEM.nodes(handle);
    let mut lanes = driver.as_deref().map(DriverLock::lock_all);
    let revoked = settle_holds(
        nodes.as_deref(),
        lanes
            .as_mut()
            .map(tairix_kernel_core::fs::node::AllLanes::first),
        force,
    );
    if revoked != 0 && !force {
        return Err(("nodes_open", Errno::Busy));
    }
    let mut unflushed = false;
    if writes == Writes::Served {
        let flushed = lanes.as_mut().map_or(Ok(()), |lanes| lanes.first().flush());
        if let Err(err) = flushed {
            if !force {
                return Err(("filesystem_flush_failed", err.as_errno()));
            }
            unflushed = true;
        }
    }
    vfs.mounts_write()
        .detach(handle, binds)
        .map_err(|err| ("not_detachable", err.to_errno()))?;
    if let Some(lanes) = lanes.as_mut() {
        for fs in lanes.each() {
            *fs = Box::new(UnavailableFs);
        }
    }
    let _ = LATE_FILESYSTEM.unregister(handle);
    let _ = VOLUME_FOREST.unpublish(&volume_id);
    Ok(GivenUp { revoked, unflushed })
}

/// How many descriptors hold pins of `nodes` once the releases waiting are
/// reaped into `fs`. When `force`, `fs` lets every hold go and the
/// registration is retired, so those descriptors answer stale.
fn settle_holds(
    nodes: Option<&VolumeNodes>,
    fs: Option<&mut Box<dyn KernelFs>>,
    force: bool,
) -> usize {
    let (Some(nodes), Some(fs)) = (nodes, fs) else {
        return 0;
    };
    nodes.reap(fs);
    let open = nodes.outstanding();
    if force {
        // A node the driver fails to free is left to the format's own
        // recovery, as after a crash.
        let _ = fs.release_pins();
        nodes.retire();
    }
    open
}

/// Commit everything a departing volume holds: flush the filesystem's own
/// state through `fs` when a driver serves it, its driver held by the
/// caller, then the device's cache, and empty the journal — after a
/// committed flush nothing is uncommitted. A vanished endpoint or window
/// (`NotFound` — the device was unplugged mid-detach) is tolerated only when
/// the journal is clean.
///
/// # Errors
///
/// `(cause, errno)` pairs the detach path audits through its refusal
/// helper; a refusal leaves the volume's state untouched (nothing is
/// discarded here — that is the caller's audited force path).
fn commit_for_detach(
    fs: Option<&mut Box<dyn KernelFs>>,
    device: Option<&SharedDevice>,
    journal: &Arc<SpinLock<RetainedWrites>>,
) -> Result<(), (&'static str, Errno)> {
    if let Some(fs) = fs {
        fs.flush()
            .map_err(|err| ("filesystem_flush_failed", err.as_errno()))?;
    }
    // The device cache is flushed through the volume's own shared window,
    // so the flush is serialised against the sibling volumes still driving
    // the same disk rather than racing them over the one staging buffer.
    //
    // A device that vanished mid-detach cannot be committed to at all, which
    // is tolerable only when nothing was uncommitted. That is asked of the
    // endpoint registry rather than inferred from the failure class, so a
    // genuine flush failure on a *live* device is never mistaken for a
    // vanished one and quietly tolerated.
    let Some(device) = device else {
        return vanished_commit(journal);
    };
    match device.window().flush() {
        Ok(()) | Err(DriverError::Unsupported) => {
            journal.lock().commit();
            Ok(())
        }
        // A stale refusal is the driver's word that the publication this
        // volume was attached over is gone: its medium left.
        Err(DriverError::Stale) => vanished_commit(journal),
        Err(err) => {
            if tairix_kernel_core::callreg::contains(EndpointId(device.endpoint)) {
                Err(("device_flush_failed", err.as_errno()))
            } else {
                vanished_commit(journal)
            }
        }
    }
}

/// The commit verdict for a volume whose device vanished before its cache
/// could be flushed: tolerated when nothing was uncommitted, refused when
/// the journal still holds writes the medium never took.
fn vanished_commit(journal: &Arc<SpinLock<RetainedWrites>>) -> Result<(), (&'static str, Errno)> {
    if journal.lock().is_dirty() {
        Err(("device_vanished_dirty", Errno::DeviceFault))
    } else {
        Ok(())
    }
}

/// The facts of a volume holding writes a recovery acts on — an unavailable
/// one a re-insert finds, or one awaiting an answer
/// (`plans/DEVICES.md` D4c) — snapshotted out of the registry so the device
/// I/O below never runs under the registry guard.
struct RecoveryTarget {
    /// The catalog name the volume keeps through recovery.
    name: String,
    /// The existing mount-table path, remounted in place.
    path: Path,
    /// The existing registry handle, re-pointed at the live driver.
    handle: DriverHandle,
    /// What the mount table calls the volume, its stand-in's included.
    format: FormatName,
    /// The format family the kernel's probe recognised.
    fstype: VolumeFsType,
    /// The key the volume is published under.
    id: [u8; 16],
    /// The identity the re-insert matched.
    identity: [u8; 16],
    /// The title the medium carries: what a volume none of whose retained
    /// writes reach the medium is listed under.
    title: VolumeTitle,
    /// The journal holding the retained set and the evidence shadow.
    journal: Arc<SpinLock<RetainedWrites>>,
    /// The original extent — the frame of reference the retained LBAs
    /// live in; replay requires the identical extent.
    first_lba: u64,
    blocks: u64,
    /// Whether retention had been abandoned (the unavailable-lost state).
    lost: bool,
}

/// Where a recovered volume is served again: the device it now lies on, that
/// device's endpoint and window, its extent there, and the node its own node
/// is published under.
struct Place<'a> {
    device: &'a SharedDevice,
    at: (u64, u64),
    extent: (u64, u64),
    publisher: u32,
}

/// How a recovery resolved.
enum RecoveryOutcome {
    /// The medium was proven unmutated and the volume's own; this many
    /// retained bytes were replayed and committed.
    Replayed(u64),
    /// Replay was refused for the named cause; the volume returns
    /// read-only with its retained set kept.
    Conflict(&'static str),
    /// The medium was proven unmutated but not the volume's own: it returns
    /// read-only with its retained set kept until it is answered for.
    Unconfirmed,
    /// An answer on this authority gave this many retained bytes up.
    Discarded(u64, DeviceAuthority),
}

impl RecoveryOutcome {
    /// What the volume is listed as while it is served holding writes it
    /// could not give its medium, or `None` once it holds none.
    const fn held(&self) -> Option<MountAvailability> {
        match self {
            Self::Conflict(_) => Some(MountAvailability::RecoveryConflict),
            Self::Unconfirmed => Some(MountAvailability::ReplayUnconfirmed),
            Self::Replayed(_) | Self::Discarded(..) => None,
        }
    }

    /// The registry's word for the volume once it is served again.
    const fn availability(&self) -> Availability {
        match self {
            Self::Conflict(_) => Availability::RecoveryConflict,
            Self::Unconfirmed => Availability::ReplayUnconfirmed,
            Self::Replayed(_) | Self::Discarded(..) => Availability::Available,
        }
    }
}

/// What an attach's medium is to the volumes held unavailable with writes it
/// could take.
// Moved once per re-insert, a cold path; boxing the target would allocate
// where the attach has nothing to unwind.
#[allow(clippy::large_enum_variant)]
enum Reinsert<'a> {
    /// None of them could be its: it attaches afresh.
    Fresh,
    /// Two or more could, and its device tells none of them apart: it
    /// attaches afresh, read-only, so a write of its own cannot strand theirs.
    Lookalikes,
    /// The one it re-inserts, claimed, and what proves the medium that one's.
    One(RecoveryTarget, VolumeClaim<'a>, Proof),
}

/// What proves a re-inserted medium the one its volume's held writes were
/// made on, beyond its content's evidence.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Proof {
    /// Its device states the identity the volume's device stated.
    Device,
    /// An answer on this authority says so.
    Answer(DeviceAuthority),
    /// Nothing does: its device states none, or another's.
    Unproven,
}

/// How many of the attached volumes a test names.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Named {
    /// None.
    Nothing,
    /// Exactly the one at this index.
    One(usize),
    /// Two or more.
    Several,
}

/// How many of `attached` `test` names.
fn named(attached: &[AttachedVolume], test: impl Fn(&AttachedVolume) -> bool) -> Named {
    let mut found = attached
        .iter()
        .enumerate()
        .filter(|&(_, volume)| test(volume))
        .map(|(at, _)| at);
    match (found.next(), found.next()) {
        (None, _) => Named::Nothing,
        (Some(at), None) => Named::One(at),
        (Some(_), Some(_)) => Named::Several,
    }
}

/// The applied surprise-removal transition [`RuntimeVolumeService::
/// handle_vanished`] reports on: the volume either retracted cleanly or
/// became unavailable with its journal's outcome on record.
// Moved once a surprise removal, a cold path; boxing the entry would allocate
// where an allocation must not fail.
#[allow(clippy::large_enum_variant)]
enum VanishOutcome {
    /// Nothing was uncommitted: the whole entry retracts.
    Clean(AttachedVolume),
    /// Uncommitted writes exist: held, with their byte count, or lost.
    Unavailable {
        name: Cow<'static, str>,
        handle: DriverHandle,
        format: FormatName,
        id: [u8; 16],
        pending: Pending,
        served: Option<Arc<ServedVolume>>,
        node: Option<(u32, u32)>,
    },
}

/// What a surprise-removed volume had not committed to its medium.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Pending {
    /// Device writes the journal holds for a re-insert to replay.
    Retained(u64),
    /// Writes nothing holds any more, and why.
    Lost(&'static str),
}

impl RuntimeVolumeService {
    /// What an attach's `recognised` extent, on a device stating `device`, is
    /// to the volumes held unavailable with writes of its identity and format.
    /// The candidates are those volumes, narrowed to the one whose device the
    /// medium's states it is where it states one: one is claimed for
    /// recovery, proven by its device or not, and two or more are lookalikes
    /// none of which is. A live volume of the identity is a twin's holder,
    /// never a candidate.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while another operation holds the one it re-inserts;
    /// [`Errno::OutOfMemory`] when the target cannot be held. The volume is
    /// left unclaimed.
    fn claim_reinsert_target(
        &self,
        recognised: Option<&ProbedVolume>,
        device: Option<BlkDeviceIdentity>,
    ) -> Result<Reinsert<'_>, Errno> {
        let Some(recognised) = recognised else {
            return Ok(Reinsert::Fresh);
        };
        let mut state = self.state.lock();
        let candidate = |v: &AttachedVolume| {
            v.identity == recognised.identity
                && v.fstype == recognised.fstype
                && matches!(
                    v.availability,
                    Availability::UnavailableDirty | Availability::UnavailableLost
                )
        };
        let proven = |v: &AttachedVolume| candidate(v) && device.is_some() && v.device == device;
        let (at, proof) = match (named(&state, proven), named(&state, candidate)) {
            (Named::One(at), _) => (at, Proof::Device),
            (_, Named::One(at)) => (at, Proof::Unproven),
            (_, Named::Nothing) => return Ok(Reinsert::Fresh),
            (_, Named::Several) => return Ok(Reinsert::Lookalikes),
        };
        let volume = &mut state[at];
        if volume.claimed {
            return Err(Errno::Busy);
        }
        let Some(format) = volume.mount.format() else {
            return Ok(Reinsert::Fresh);
        };
        let name = concatenated(&[&volume.name]).ok_or(Errno::OutOfMemory)?;
        let path = volume.path.owned().map_err(VfsError::to_errno)?;
        volume.claimed = true;
        let target = RecoveryTarget {
            name,
            path,
            handle: volume.handle,
            format,
            fstype: volume.fstype,
            id: volume.id,
            identity: volume.identity,
            title: probed_title(recognised.label()),
            journal: Arc::clone(&volume.journal),
            first_lba: volume.first_lba,
            blocks: volume.blocks,
            lost: volume.availability == Availability::UnavailableLost,
        };
        let claim = VolumeClaim {
            service: self,
            id: volume.id,
        };
        Ok(Reinsert::One(target, claim, proof))
    }

    /// Prove the re-inserted medium was not mutated elsewhere and, where
    /// `proof` makes it the volume's own, replay the retained writes onto it
    /// over `extent`; otherwise name what holds them back
    /// (`plans/DEVICES.md` D4c). Any doubt is a conflict, and a medium nothing
    /// proves the volume's own is held for an answer — never a silent merge.
    fn attempt_replay<B: Block>(
        (first_lba, blocks): (u64, u64),
        client: &mut B,
        block_size: u32,
        target: &RecoveryTarget,
        (device_read_only, proof): (bool, Proof),
    ) -> RecoveryOutcome {
        // Nothing retained can be replayed after retention was abandoned.
        if target.lost || target.journal.lock().is_lost() {
            return RecoveryOutcome::Conflict("retention_lost");
        }
        // The retained LBAs live in the original extent's frame of
        // reference; a moved or resized extent can never accept them.
        if target.first_lba != first_lba || target.blocks != blocks {
            return RecoveryOutcome::Conflict("extent_changed");
        }
        // The retained writes cannot land on a now write-protected medium.
        if device_read_only {
            return RecoveryOutcome::Conflict("device_read_only");
        }
        let Some((evidence_lba, evidence_len)) = target.journal.lock().evidence_window() else {
            return RecoveryOutcome::Conflict("no_evidence");
        };
        let extent_end = first_lba.saturating_add(blocks);
        let evidence_end = u64::try_from(evidence_len)
            .ok()
            .map(|len| len.div_ceil(u64::from(block_size.max(1))))
            .and_then(|span| evidence_lba.checked_add(span));
        if evidence_lba < first_lba || evidence_end.is_none_or(|end| end > extent_end) {
            return RecoveryOutcome::Conflict("no_evidence");
        }
        let Some(current) = read_blocks_at(client, evidence_lba, evidence_len) else {
            return RecoveryOutcome::Conflict("evidence_unreadable");
        };
        if !target.journal.lock().verify_evidence(&current) {
            return RecoveryOutcome::Conflict("evidence_mismatch");
        }
        // Unmutated, but only its device or an answer makes the medium the one
        // the writes were made on.
        if proof == Proof::Unproven {
            return RecoveryOutcome::Unconfirmed;
        }
        // Proven unmutated: replay the retained set, commit it to the
        // medium, and empty the journal. A failure mid-replay falls back
        // to the conflict path with the set still held (the journal is
        // only committed after the device confirms the flush).
        let Some(snapshot) = target.journal.lock().retained_snapshot() else {
            return RecoveryOutcome::Conflict("replay_failed");
        };
        let mut replayed = 0u64;
        for (lba, data) in snapshot.blocks() {
            if client.write_blocks(*lba, data).is_err() {
                return RecoveryOutcome::Conflict("replay_failed");
            }
            replayed += data.len() as u64;
        }
        match client.flush() {
            Ok(()) | Err(DriverError::Unsupported) => {}
            Err(_) => return RecoveryOutcome::Conflict("replay_failed"),
        }
        target.journal.lock().commit();
        RecoveryOutcome::Replayed(replayed)
    }

    /// Recover the unavailable volume `target` over the re-inserted device:
    /// verify and, where `proof` allows, replay ([`Self::attempt_replay`]),
    /// then serve it again in place ([`Self::serve_afresh`]). The caller
    /// holds the re-inserted device's operation lock and the claim on
    /// `target`, whose release applies a surprise removal that landed while
    /// the volume was rebuilt.
    fn recover(
        &self,
        request: &VolumeAttachRequest<'_>,
        publisher: Option<u32>,
        wiring: &Wiring,
        device: &SharedDevice,
        (target, proof): (&RecoveryTarget, Proof),
    ) -> Result<(), Errno> {
        let audit = wiring.audit;
        let refused = |cause, errno| Self::refuse_attach(audit, &target.name, cause, errno);
        let publisher =
            publisher.ok_or_else(|| refused("no_publisher", Errno::PermissionDenied))?;
        let extent = (request.first_lba, request.blocks);
        let outcome = Self::attempt_replay(
            extent,
            &mut device.window(),
            device.block_size(),
            target,
            (device.read_only, proof),
        );
        audit_recovery_outcome(audit, &target.name, &outcome, &target.journal, proof);
        let place = Place {
            device,
            at: (request.endpoint, request.window),
            extent,
            publisher,
        };
        self.serve_afresh(wiring, &place, target, &outcome)
            .map_err(|(cause, errno)| refused(cause, errno))
    }

    /// Serve `target` again at `place` once `outcome` settled its writes, in
    /// place — same handle, mount path, catalog name and published root —
    /// over a fresh served volume and node: writable where the outcome holds
    /// nothing back and the device takes writes, read-only with the retained
    /// set kept where it holds some back, and of the class the port the
    /// device came back on gives it. The stand-in, listed so, answers the
    /// mount until the new driver serves it. The caller holds the device's
    /// operation lock and the claim on `target`.
    ///
    /// # Errors
    ///
    /// `(cause, errno)` pairs the caller audits.
    fn serve_afresh(
        &self,
        wiring: &Wiring,
        place: &Place<'_>,
        target: &RecoveryTarget,
        outcome: &RecoveryOutcome,
    ) -> Result<(), (&'static str, Errno)> {
        let vfs = LATE_FILESYSTEM
            .vfs()
            .map_err(|err| ("no_mount_table", err))?;
        let held = outcome.held();
        // Down to the blocks its driver may write.
        let read_only = place.device.read_only || held.is_some();
        let journaled = JournaledBlock::new(
            place.device.window(),
            Arc::clone(&target.journal),
            wiring.pressure,
        );
        let window = PartitionBlock::new(journaled, place.extent.0, place.extent.1)
            .map_err(|err| ("window_invalid", err.as_errno()))?;
        let path = held_path(&target.path)?;
        let served = self
            .new_served(window, read_only)
            .map_err(|err| ("served_volume_unbuilt", err))?;
        // Under the stand-in's lock, so an operation that takes it after the
        // move finds its projection gone. The stand-in answers under a fresh
        // registration: a descriptor held across the removal answers stale,
        // and holds up no detach.
        let standing = LATE_FILESYSTEM.driver(target.handle).ok();
        let lock = standing.as_deref().map(DriverLock::lock);
        let attachment =
            Attachment::new(target.handle, place.device.medium, mount_flags(read_only));
        reattach(vfs, attachment, path, mount_template(target.fstype))
            .inspect_err(|_| self.retire_served(Some(&served), None))?;
        let class = device_class(wiring.tree, place.publisher);
        let names = VolumeNames {
            source: &target.name,
            fstype: target.format.as_str(),
            volume_id: target.id,
            identity: target.identity,
        };
        let _ = LATE_FILESYSTEM.unregister(target.handle);
        let _ = LATE_FILESYSTEM.register_recovery_stand_in(
            target.handle,
            Box::new(UnavailableFs),
            names,
            class,
            held.unwrap_or(MountAvailability::Recovering),
        );
        drop(lock);
        let _ = LATE_FILESYSTEM.set_io_source(target.handle, place.device.health.clone());
        if let Some(entry) = self.state.lock().iter_mut().find(|v| v.id == target.id) {
            entry.class = class;
            (entry.endpoint, entry.window) = place.at;
            entry.device = place.device.identity;
            entry.publisher = place.publisher;
            entry.served_extent = place.extent;
            entry.served = Some(Arc::clone(&served));
            entry.availability = outcome.availability();
            // None of the writes reached the medium, which keeps its own title.
            if !matches!(outcome, RecoveryOutcome::Replayed(_)) {
                entry.title = target.title;
            }
        }
        let node = publish_volume_node(wiring.tree, place.publisher, target.fstype, served.id())
            .map_err(|err| ("volume_node_unpublished", err))?;
        self.set_node(&target.id, Some((place.publisher, node)));
        Ok(())
    }

    /// Decide and apply the state transition for a volume `removal` took
    /// from `endpoint`, under the registry guard: a clean volume leaves the
    /// registry, a dirty/lost one is marked unavailable. `None` when no
    /// available volume matches (idempotency). A claimed volume is left to
    /// the operation holding it, which applies the transition as it releases
    /// the claim.
    fn vanish_outcome(&self, endpoint: u64, removal: Removal) -> Option<VanishOutcome> {
        let mut state = self.state.lock();
        // A conflicted volume is served by a live driver too: when that
        // driver dies its cache-bearing stand-in must be replaced and the
        // (still-dirty) journal re-decides the unavailable state.
        let index = {
            let devices = self.devices.lock();
            state.iter().position(|v| {
                v.endpoint == endpoint
                    && v.availability.device_present()
                    && !v.claimed
                    && (removal == Removal::Endpoint
                        || slot_retracted(&devices, v.endpoint, v.window))
            })?
        };
        // A volume no driver ever served holds nothing a caller was told was
        // written.
        let Some(format) = state[index].mount.format() else {
            return Some(VanishOutcome::Clean(state.remove(index)));
        };
        // Writes the driver acknowledged but never gave the device are in no
        // journal, and go with the driver: a removal holding some is a loss.
        let unpublished = LATE_FILESYSTEM.holds_unpublished(state[index].handle);
        let pending = {
            let journal = state[index].journal.lock();
            if journal.is_lost() {
                Some(Pending::Lost("retention_abandoned"))
            } else if unpublished {
                Some(Pending::Lost("unpublished_writes"))
            } else {
                journal
                    .is_dirty()
                    .then(|| Pending::Retained(journal.retained_bytes()))
            }
        };
        let Some(pending) = pending else {
            return Some(VanishOutcome::Clean(state.remove(index)));
        };
        let entry = &mut state[index];
        entry.availability = match pending {
            Pending::Retained(_) => Availability::UnavailableDirty,
            Pending::Lost(_) => Availability::UnavailableLost,
        };
        entry.mount = Mount::Mounted {
            format,
            server: None,
        };
        Some(VanishOutcome::Unavailable {
            name: stated_name(&entry.name),
            handle: entry.handle,
            format,
            id: entry.id,
            pending,
            served: entry.served.take(),
            node: entry.node.take(),
        })
    }

    /// The surprise-removal transition for every volume `removal` took from
    /// the block-service endpoint `endpoint` (`plans/DEVICES.md` D4) — a
    /// partitioned stick carries several: clean volumes retract, dirty ones
    /// become unavailable with their retained set held, lost ones become
    /// unavailable with the loss on record. Idempotent — a volume already
    /// transitioned (or detached) is left alone. Takes no sleeping lock, so
    /// it is safe from the endpoint-teardown context.
    fn handle_vanished(&self, endpoint: u64, removal: Removal) {
        let Ok(wiring) = self.wiring() else {
            return;
        };
        while let Some(outcome) = self.vanish_outcome(endpoint, removal) {
            self.apply_vanish(outcome, wiring.audit);
        }
        self.release_vanished_cache(endpoint, removal);
    }

    /// Drop what the vanished devices' caches hold, so a removed medium's
    /// blocks do not outlive it in kernel memory. Only a cache nothing is
    /// using this instant can be reached without waiting; one that is goes
    /// with its device at the next attach or detach.
    fn release_vanished_cache(&self, endpoint: u64, removal: Removal) {
        // A device at a time, in window order, each reached once the guard is
        // let go: neither a list nor a cache's release runs under it.
        let mut past = None;
        loop {
            let next = self
                .devices
                .lock()
                .iter()
                .filter(|slot| {
                    slot.endpoint == endpoint
                        && (removal == Removal::Endpoint || slot.retracted)
                        && past.is_none_or(|past| slot.window > past)
                })
                .min_by_key(|slot| slot.window)
                .map(|slot| (slot.window, slot.connected.clone()));
            let Some((window, device)) = next else {
                return;
            };
            past = Some(window);
            if let Some(device) = device {
                device.device.try_with_device(BlockCache::drop_all);
            }
        }
    }

    /// Carry out one volume's surprise-removal `outcome`. It is recorded
    /// before the mount table moves, so a reader that finds the volume gone
    /// finds why too.
    fn apply_vanish(&self, outcome: VanishOutcome, audit: &'static (dyn Sink + Sync)) {
        let (id, writes) = match &outcome {
            VanishOutcome::Clean(entry) => (entry.id, RemovedWrites::None),
            VanishOutcome::Unavailable { id, pending, .. } => (
                *id,
                match pending {
                    Pending::Retained(_) => RemovedWrites::Held,
                    Pending::Lost(_) => RemovedWrites::Lost,
                },
            ),
        };
        self.removals.lock().record(id, writes);
        match outcome {
            VanishOutcome::Clean(entry) => {
                // No sleeping lock may be taken here, so the registration is
                // only retired: its pins go with the driver, and a deletion
                // they deferred is the format's own recovery's to finish.
                self.withdraw(&entry);
                RuntimeVolumeService::audit_event(
                    audit,
                    VOLUME_SURPRISE_REMOVED_CLEAN,
                    "volume-service: surprise removal with nothing uncommitted; volume retracted",
                    &entry.name,
                    None,
                );
            }
            VanishOutcome::Unavailable {
                name,
                handle,
                format,
                id,
                pending,
                served,
                node,
            } => {
                // Its driver goes with the device. The fail-closed stand-in
                // takes over the volume's registration in place: the proxy
                // (and its plaintext cache) drops, so nothing of the vanished
                // medium is ever served as live, and a descriptor held across
                // the removal answers the device fault; the mount and the
                // published root stay visible — and the registry entry is
                // marked unavailable, so the mount snapshot never shows the
                // vanished volume as healthy.
                self.retire_served(served.as_deref(), node);
                Self::stand_in(
                    handle,
                    (&name, format, id),
                    match pending {
                        Pending::Retained(_) => MountAvailability::UnavailableDirty,
                        Pending::Lost(_) => MountAvailability::UnavailableLost,
                    },
                );
                self.retire_images_on(handle);
                match pending {
                    Pending::Retained(retained) => {
                        log(
                            audit,
                            &Event {
                                level: Level::Warn,
                                id: VOLUME_SURPRISE_REMOVED_DIRTY,
                                message: "volume-service: surprise removal with uncommitted \
                                          writes retained; volume unavailable-dirty",
                                fields: &[
                                    Field {
                                        key: "volume",
                                        value: FieldValue::Str(&name),
                                    },
                                    Field {
                                        key: "retained_bytes",
                                        value: FieldValue::UnsignedInt(retained),
                                    },
                                ],
                            },
                        );
                    }
                    Pending::Lost(cause) => RuntimeVolumeService::audit_event(
                        audit,
                        VOLUME_SURPRISE_REMOVED_LOST,
                        "volume-service: surprise removal lost uncommitted data; volume \
                         unavailable-lost",
                        &name,
                        Some(cause),
                    ),
                }
            }
        }
    }
}

impl RuntimeVolumeService {
    /// Put the fail-closed stand-in in the place of the driver registered for
    /// `handle`, under its registration, listing the volume as `availability`
    /// from the same instant, so a descriptor opened through it answers the
    /// device fault rather than going stale, and no operation finds the
    /// handle unregistered in between. Parks on nothing.
    fn stand_in(
        handle: DriverHandle,
        (name, format, id): (&str, FormatName, [u8; 16]),
        availability: MountAvailability,
    ) {
        let stood = LATE_FILESYSTEM.nodes(handle).is_some_and(|nodes| {
            // In its registration's place, which keeps the identity the
            // volume's content carries.
            let names = VolumeNames {
                source: name,
                fstype: format.as_str(),
                volume_id: id,
                identity: id,
            };
            LATE_FILESYSTEM
                .register_stand_in(handle, Box::new(UnavailableFs), names, nodes, availability)
                .is_ok()
        });
        // Without its stand-in the volume is still listed for what it is.
        if !stood {
            let _ = LATE_FILESYSTEM.set_availability(handle, availability);
        }
    }

    /// The filesystem driver serving over `server` is gone: the fail-closed
    /// stand-in answers its volume, which reports itself recovering until the
    /// driver `devmgr` restarts serves it again. Takes no sleeping lock, like
    /// the surprise-removal path.
    fn server_lost(&self, server: u64) {
        let Ok(wiring) = self.wiring() else {
            return;
        };
        self.network
            .server_lost(server, wiring.audit, &|gone| self.retire_images_on(gone));
        if let Some(host) = self.image_server_lost(server, wiring.audit) {
            self.retire_images_on(host);
        }
        let lost = {
            let mut state = self.state.lock();
            state
                .iter_mut()
                .find(|v| v.mount.server() == Some(server) && !v.claimed)
                .and_then(|v| {
                    let format = v.mount.format()?;
                    v.mount = Mount::Mounted {
                        format,
                        server: None,
                    };
                    Some((
                        stated_name(&v.name),
                        v.handle,
                        format,
                        v.id,
                        v.availability.held(),
                        (v.endpoint, v.window),
                    ))
                })
        };
        let Some((name, handle, format, id, kept, (endpoint, window))) = lost else {
            return;
        };
        let unpublished = LATE_FILESYSTEM.holds_unpublished(handle);
        Self::stand_in(
            handle,
            (&name, format, id),
            kept.unwrap_or(MountAvailability::Recovering),
        );
        if let Some(device) = self.device_for(endpoint, window) {
            let _ = LATE_FILESYSTEM.set_io_source(handle, device.health);
        }
        self.retire_images_on(handle);
        Self::audit_event(
            wiring.audit,
            VOLUME_SERVER_LOST,
            "volume-service: the volume's filesystem driver is gone; awaiting its restart",
            &name,
            Some(if unpublished {
                "unpublished_writes_lost"
            } else {
                "nothing_unpublished"
            }),
        );
    }
}

impl EndpointVanishObserver for RuntimeVolumeService {
    fn endpoint_vanished(&self, id: EndpointId) {
        if is_served_endpoint(id.0) {
            self.server_lost(id.0);
        } else {
            self.handle_vanished(id.0, Removal::Endpoint);
        }
    }

    /// The medium left: the endpoint's device slots are marked retracted,
    /// so a volume an operation holds, or has yet to enter, is transitioned
    /// as that operation lets go, and the rest are transitioned now. The
    /// endpoint's current publication is the one retracting, so no slot of
    /// a later one exists yet.
    fn publication_retracted(&self, id: EndpointId) {
        for slot in self
            .devices
            .lock()
            .iter_mut()
            .filter(|slot| slot.endpoint == id.0)
        {
            slot.retracted = true;
        }
        self.handle_vanished(id.0, Removal::Publication);
    }
}

/// Whether the slot of `endpoint` and `window` among `devices` was retracted.
fn slot_retracted(devices: &[DeviceSlot], endpoint: u64, window: u64) -> bool {
    devices
        .iter()
        .any(|slot| slot.endpoint == endpoint && slot.window == window && slot.retracted)
}

#[cfg(test)]
#[path = "volume_service_tests.rs"]
mod tests;
