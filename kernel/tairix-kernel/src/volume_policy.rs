//! How a volume whose format stores no owner model is presented: the
//! removable-volume storage-group map (`plans/DEVICES.md` D3d), and the
//! private, shared and explicit presentations of a volume attached for one
//! principal, a network share's or a disk image's (`plans/FSSERVE.md` §6,
//! `plans/DISK-IMAGES.md`).
//!
//! A foreign filesystem such as FAT32 stores no per-file owner, mode,
//! ACL, or capability gate, so its driver honestly reports one uniform,
//! restrictive record and delegates user access to mount policy. This
//! module is that policy's mechanism:
//!
//! * [`LateStorageGid`] / [`LATE_STORAGE_GID`] — the set-once cell the
//!   trusted root-unlock step publishes the well-known
//!   [`tairix_users::STORAGE_GROUP`] group's gid into, resolved **by
//!   name** from the loaded `/System/Security/Groups` registry. Until it
//!   is installed (or when the registry has no such group) a removable
//!   foreign volume is presented system-owned — fail closed, never an
//!   invented gid — and once it is, every such volume is presented under
//!   it, those attached before the unlock included.
//! * [`PresentedFs`] — the adapter an attach wraps such a driver in, over a
//!   [`Presented`] template. A node whose ownership the format does not
//!   record ([`FilesystemSecurity::records_ownership`]) appears with the
//!   template's owner, group and mode — a removable volume's the system user
//!   and the storage group, directories `rwxrwxr-x` and files `rw-rw-r--`, so
//!   any logged-in member of the group reads and writes it while non-members
//!   read only — and without write bits where the format's own stand-in marks
//!   the node read-only. Storing a record for it stays refused (the format
//!   cannot hold one, and a silently lossy store is forbidden). A node whose
//!   ownership *is* recorded — a Rock Ridge entry, a UDF file entry with a
//!   real owner — keeps its own rules, and every structural surface passes
//!   through untouched.
//!
//! Volumes whose format records ownership for every node (`ARXFS`, ext4)
//! are never wrapped: their on-disk owners, modes, and ACLs keep governing
//! access.

use tairix_abi::driver::filesystem::{
    AllocationClass, DirEntry, DirVisit, FilesystemAttrs, FilesystemAttrsFs,
    FilesystemAttrsProvider, FilesystemLabel, FilesystemRead, FilesystemSecurity, FilesystemStats,
    FilesystemWrite, NameMatching, NodeId, NodeIdentity, NodeInfo, NodeKind, NodeSecurity,
    Unpinned, VolumeHost, VolumeStats, VolumeTitle,
};
use tairix_abi::driver::DriverHandle;
use tairix_abi::netattach::{
    Presentation, PRIVATE_DIR_MODE, PRIVATE_FILE_MODE, SHARED_DIR_MODE, SHARED_FILE_MODE,
};
use tairix_abi::sysinfo::MountOwner;
use tairix_abi::SeekRegion;
use tairix_abi::{DriverError, Errno};
use tairix_kernel_core::fs::Principal;
use tairix_kernel_core::{Metadata, Mode};
use tairix_kernel_sec::{GroupId, UserId};
use tairix_sync::OnceCell;

/// Who owns a node its format records no ownership for, and with what mode,
/// as a mount presents it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Presented {
    uid: u32,
    gid: GroupId,
    dir_mode: u16,
    file_mode: u16,
}

impl Presented {
    /// A removable volume: the system user and the storage group `gid`,
    /// directories `rwxrwxr-x`, files `rw-rw-r--`.
    #[must_use]
    pub const fn removable(gid: GroupId) -> Self {
        Self::explicit(0, gid, 0o775, 0o664)
    }

    /// A removable volume as it stands: under the storage group `group`
    /// holds once the unlock publishes it, and restrictively the system's
    /// until then, or on a system whose registry has no such group.
    #[must_use]
    pub fn removable_now(group: &LateStorageGid) -> Self {
        group
            .get()
            .map_or(Self::explicit(0, GroupId(0), 0o755, 0o644), Self::removable)
    }

    /// A volume private to `uid` and its primary group `gid`: directories
    /// `rwx------`, files `rw-------`.
    #[must_use]
    pub const fn private(uid: u32, gid: GroupId) -> Self {
        Self::explicit(uid, gid, PRIVATE_DIR_MODE, PRIVATE_FILE_MODE)
    }

    /// A volume shared with the storage group `gid`: directories
    /// `rwxrwx---`, files `rw-rw----`.
    #[must_use]
    pub const fn shared(gid: GroupId) -> Self {
        Self::explicit(
            tairix_abi::system_account::SYSTEM_UID,
            gid,
            SHARED_DIR_MODE,
            SHARED_FILE_MODE,
        )
    }

    /// `uid` and `gid`, with `dir_mode` and `file_mode`, which a caller holds
    /// to the permission bits.
    #[must_use]
    pub const fn explicit(uid: u32, gid: GroupId, dir_mode: u16, file_mode: u16) -> Self {
        Self {
            uid,
            gid,
            dir_mode,
            file_mode,
        }
    }

    /// The record the volume's mount point is shown with: its directories'.
    #[must_use]
    pub fn template(&self) -> Metadata {
        Metadata::new(UserId(self.uid), self.gid, Mode::from_bits(self.dir_mode))
    }

    /// The owner a volume `attacher` attached, presented so, is listed with:
    /// private when it is presented to `attacher` and no one else, so another
    /// principal is shown it withheld.
    #[must_use]
    pub const fn owner(&self, attacher: u32) -> MountOwner {
        let others = 0o077;
        MountOwner {
            uid: attacher,
            private: self.uid == attacher
                && self.dir_mode & others == 0
                && self.file_mode & others == 0,
        }
    }

    /// How `caller` may be shown a volume attached for it, as it `asked`.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for a shared or explicit presentation
    /// without the mount authority, and [`Errno::NotFound`] for a shared one
    /// on a system with no storage group to share it with.
    pub fn asked_by(caller: &Principal<'_>, asked: Presentation) -> Result<Self, Errno> {
        if asked.needs_mount_authority() && !caller.may_mount() {
            return Err(Errno::PermissionDenied);
        }
        match asked {
            Presentation::Private => Ok(Self::private(caller.uid, GroupId(caller.gid))),
            Presentation::Shared => LATE_STORAGE_GID
                .get()
                .map(Self::shared)
                .ok_or(Errno::NotFound),
            Presentation::Explicit {
                uid,
                gid,
                dir_mode,
                file_mode,
            } => Ok(Self::explicit(uid, GroupId(gid), dir_mode, file_mode)),
        }
    }
}

/// The word an audit record names a presentation by.
#[must_use]
pub const fn presentation_word(presentation: Presentation) -> &'static str {
    match presentation {
        Presentation::Private => "private",
        Presentation::Shared => "shared",
        Presentation::Explicit { .. } => "explicit",
    }
}

/// The set-once storage-group gid cell.
///
/// Installed exactly once by the trusted unlock step that loads the group
/// registry; read each time a removable ownerless volume presents a node.
/// Before the install — or on a system whose registry defines no storage
/// group — [`get`](Self::get) is `None` and such a volume is presented
/// system-owned.
pub struct LateStorageGid {
    cell: OnceCell<GroupId>,
}

impl LateStorageGid {
    /// An empty cell; [`get`](Self::get) is `None` until an install.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cell: OnceCell::new(),
        }
    }

    /// Publish the resolved storage-group gid. First-wins and idempotent,
    /// like the other late-installed seams: the unlock runs once, so a
    /// second install is a logic error and is ignored rather than
    /// replacing live policy.
    pub fn install(&self, gid: GroupId) {
        let _ = self.cell.set(gid);
    }

    /// The installed gid, or `None` before the unlock publishes it (or
    /// when the registry defines no storage group).
    #[must_use]
    pub fn get(&self) -> Option<GroupId> {
        match self.cell.get() {
            Ok(Some(gid)) => Some(*gid),
            _ => None,
        }
    }
}

impl Default for LateStorageGid {
    fn default() -> Self {
        Self::new()
    }
}

/// The one production cell: the root unlock installs into it and removable
/// volumes are presented through it.
pub static LATE_STORAGE_GID: LateStorageGid = LateStorageGid::new();

/// A filesystem driver whose ownerless nodes are presented as a template
/// says.
///
/// See the module docs. Structural I/O and space accounting pass through
/// to the wrapped driver; only the security of nodes the format records no
/// ownership for is replaced — or of every node, for a volume whose
/// ownership is its server's to claim.
pub struct PresentedFs<F> {
    inner: F,
    presented: PresentedAs,
    /// Whether a node the format records an owner for keeps it.
    keeps_recorded: bool,
}

/// What a [`PresentedFs`] presents its ownerless nodes as.
#[derive(Copy, Clone)]
enum PresentedAs {
    /// The template its attach chose.
    Fixed(Presented),
    /// A removable volume's as it stands at each query
    /// ([`Presented::removable_now`]), so one attached before the unlock is
    /// open to the storage group once the unlock publishes it.
    Removable(&'static LateStorageGid),
}

impl<F> PresentedFs<F> {
    /// Wrap `inner` so every node whose ownership it does not record is
    /// presented as `presented` says.
    #[must_use]
    pub fn new(inner: F, presented: Presented) -> Self {
        Self {
            inner,
            presented: PresentedAs::Fixed(presented),
            keeps_recorded: true,
        }
    }

    /// Wrap `inner`, a removable volume, so every node whose ownership it
    /// does not record is presented as the storage group `group` holds
    /// stands at the time it is asked about. Nothing above it may keep a
    /// presented record, or a volume attached before the unlock would stay
    /// closed to the group.
    #[must_use]
    pub fn removable(inner: F, group: &'static LateStorageGid) -> Self {
        Self {
            inner,
            presented: PresentedAs::Removable(group),
            keeps_recorded: true,
        }
    }

    /// Wrap `inner` so every node is presented as `presented` says, whatever
    /// it claims to record: a network server's owners are no principal of
    /// this machine, and no server may present a node to anyone else.
    #[must_use]
    pub fn whole(inner: F, presented: Presented) -> Self {
        Self {
            inner,
            presented: PresentedAs::Fixed(presented),
            keeps_recorded: false,
        }
    }

    /// The template its ownerless nodes are presented as now.
    fn presented(&self) -> Presented {
        match self.presented {
            PresentedAs::Fixed(presented) => presented,
            PresentedAs::Removable(group) => Presented::removable_now(group),
        }
    }

    /// Whether `node` keeps the record its format stores for it.
    fn keeps(&mut self, node: NodeId) -> Result<bool, DriverError>
    where
        F: FilesystemSecurity,
    {
        if self.keeps_recorded {
            self.inner.records_ownership(node)
        } else {
            Ok(false)
        }
    }
}

impl<F: FilesystemRead> FilesystemRead for PresentedFs<F> {
    fn read_link(&mut self, node: NodeId, out: &mut [u8]) -> Result<usize, DriverError> {
        self.inner.read_link(node, out)
    }

    fn seek_region(
        &mut self,
        file: NodeId,
        offset: u64,
        region: SeekRegion,
    ) -> Result<Option<u64>, DriverError> {
        self.inner.seek_region(file, offset, region)
    }

    fn root(&self) -> NodeId {
        self.inner.root()
    }

    fn name_matching(&self) -> NameMatching {
        self.inner.name_matching()
    }

    fn node_identity(&self) -> NodeIdentity {
        self.inner.node_identity()
    }

    fn node_info(&mut self, node: NodeId) -> Result<NodeInfo, DriverError> {
        self.inner.node_info(node)
    }

    fn lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        self.inner.lookup(dir, name)
    }

    fn parent(&mut self, dir: NodeId) -> Result<NodeId, DriverError> {
        self.inner.parent(dir)
    }

    fn read_at(&mut self, file: NodeId, offset: u64, buf: &mut [u8]) -> Result<usize, DriverError> {
        self.inner.read_at(file, offset, buf)
    }

    fn read_dir(
        &mut self,
        dir: NodeId,
        cursor: u64,
        after: &[u8],
        visit: &mut dyn FnMut(&DirEntry, &[u8]) -> DirVisit,
    ) -> Result<(), DriverError> {
        self.inner.read_dir(dir, cursor, after, visit)
    }

    fn pin(&mut self, node: NodeId) -> Result<NodeId, DriverError> {
        self.inner.pin(node)
    }

    fn unpin(&mut self, pinned: NodeId) -> Result<Unpinned, DriverError> {
        self.inner.unpin(pinned)
    }

    fn release_pins(&mut self) -> Result<(), DriverError> {
        self.inner.release_pins()
    }
}

impl<F: FilesystemRead + FilesystemWrite> FilesystemWrite for PresentedFs<F> {
    /// The record reaches the format, which keeps it where it records an
    /// owner; on a node it does not, the mapped record stands as for any
    /// other.
    fn create(
        &mut self,
        dir: NodeId,
        name: &[u8],
        kind: NodeKind,
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.inner.create(dir, name, kind, record)
    }

    fn create_link(
        &mut self,
        dir: NodeId,
        name: &[u8],
        target: &[u8],
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.inner.create_link(dir, name, target, record)
    }

    fn link(&mut self, dir: NodeId, name: &[u8], node: NodeId) -> Result<(), DriverError> {
        self.inner.link(dir, name, node)
    }

    fn write_at(&mut self, file: NodeId, offset: u64, data: &[u8]) -> Result<usize, DriverError> {
        self.inner.write_at(file, offset, data)
    }

    fn truncate(&mut self, file: NodeId, size: u64) -> Result<(), DriverError> {
        self.inner.truncate(file, size)
    }

    fn set_times(
        &mut self,
        node: NodeId,
        change: tairix_abi::TimesChange,
    ) -> Result<tairix_abi::TimesKept, DriverError> {
        self.inner.set_times(node, change)
    }

    fn punch(&mut self, file: NodeId, offset: u64, len: u64) -> Result<(), DriverError> {
        self.inner.punch(file, offset, len)
    }

    fn remove(&mut self, dir: NodeId, name: &[u8]) -> Result<(), DriverError> {
        self.inner.remove(dir, name)
    }

    fn rename(
        &mut self,
        src_dir: NodeId,
        src_name: &[u8],
        dst_dir: NodeId,
        dst_name: &[u8],
    ) -> Result<(), DriverError> {
        self.inner.rename(src_dir, src_name, dst_dir, dst_name)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        self.inner.flush()
    }

    fn set_volume_host(&mut self, volume: DriverHandle, host: &'static dyn VolumeHost) {
        self.inner.set_volume_host(volume, host);
    }

    fn set_allocation_class(&mut self, class: AllocationClass) {
        self.inner.set_allocation_class(class);
    }
}

impl<F: FilesystemRead + FilesystemSecurity> FilesystemSecurity for PresentedFs<F> {
    fn security(&mut self, node: NodeId) -> Result<NodeSecurity, DriverError> {
        if self.keeps(node)? {
            return self.inner.security(node);
        }
        // The presented record replaces the stand-in an ownerless node
        // reports; only its kind, and whether it may be written, are kept.
        let info = self.inner.node_info(node)?;
        let presented = self.presented();
        let mode = match info.kind {
            NodeKind::Directory => presented.dir_mode,
            // A link gets the file mode, never a wider one. Traversal
            // authority is decided by the directories the resolution walks
            // and by the target it lands on, so a permissive mode on the
            // link itself would grant nothing useful and would be the only
            // fail-open value available here.
            NodeKind::RegularFile | NodeKind::Symlink => presented.file_mode,
        };
        let writable = self.inner.security(node)?.mode & 0o200 != 0;
        let mode = if writable { mode } else { mode & !0o222 };
        Ok(NodeSecurity::new(
            u32::from(mode),
            presented.uid,
            presented.gid.0,
        ))
    }

    fn set_security(&mut self, node: NodeId, security: NodeSecurity) -> Result<(), DriverError> {
        if self.keeps(node)? {
            return self.inner.set_security(node, security);
        }
        // The mapped ownership is mount policy, not stored state, and the
        // format cannot hold a record for this node; storing a silently
        // lossy one is forbidden, so the write is refused whole.
        Err(DriverError::Unsupported)
    }

    fn records_ownership(&mut self, node: NodeId) -> Result<bool, DriverError> {
        if self.keeps_recorded {
            return self.inner.records_ownership(node);
        }
        self.inner.node_info(node).map(|_| false)
    }
}

impl<F: FilesystemStats> FilesystemStats for PresentedFs<F> {
    fn stats(&mut self) -> Result<VolumeStats, DriverError> {
        self.inner.stats()
    }
}

impl<F: FilesystemLabel> FilesystemLabel for PresentedFs<F> {
    fn label(&mut self) -> Result<VolumeTitle, DriverError> {
        self.inner.label()
    }

    fn set_label(&mut self, title: &VolumeTitle) -> Result<(), DriverError> {
        self.inner.set_label(title)
    }
}

/// Attribute calls pass through to the wrapped driver's store, but the
/// facet hands out the *mapped* view (this wrapper), never the inner
/// driver: the secured VFS resolves and authorises attribute paths
/// against the mapped ownership, exactly as it does every other
/// delegated operation on the volume.
impl<F: FilesystemRead + FilesystemAttrsProvider> FilesystemAttrs for PresentedFs<F> {
    fn get_attr(
        &mut self,
        node: NodeId,
        key: &[u8],
        value_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        // Reachable only through `attrs_fs`, which answers `None` when the
        // wrapped driver stores no attributes; the guard keeps a facet-
        // ignoring caller failing closed.
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.get_attr(node, key, value_out)
    }

    fn set_attr(&mut self, node: NodeId, key: &[u8], value: &[u8]) -> Result<(), DriverError> {
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.set_attr(node, key, value)
    }

    fn list_attr(
        &mut self,
        node: NodeId,
        index: u64,
        key_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.list_attr(node, index, key_out)
    }

    fn remove_attr(&mut self, node: NodeId, key: &[u8]) -> Result<(), DriverError> {
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.remove_attr(node, key)
    }
}

impl<F> FilesystemAttrsProvider for PresentedFs<F>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity + FilesystemAttrsProvider,
{
    fn attrs_fs(&mut self) -> Option<&mut dyn FilesystemAttrsFs> {
        // Support is the wrapped driver's fact; the returned view is the
        // mapped wrapper so authorisation sees the mapped ownership.
        if self.inner.attrs_fs().is_some() {
            Some(self)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "volume_policy_tests.rs"]
mod tests;
