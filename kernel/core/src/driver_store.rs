//! Boot-time enumeration of the `/System/Drivers/` signed-driver store off
//! the mounted root volume (`plans/PI.md` P10
//! Stage 4.HW item 5).
//!
//! TAIRiX does not ship a compiled-in list of *which* drivers exist: the discovered driver set is found at runtime by
//! scanning the installed signed bundles under `/System/Drivers/` and
//! reading each bundle's manifest bind table. [`StoreWalk`]
//! is the kernel's half of that scan — the *path enumeration* that turns
//! the on-disk store tree, a folder at a time, into the bundle image paths the
//! driver-store scan (`tairix_drvhost::store`)
//! reads, bind-decodes, and hands to the `devmgr` autoloader.
//!
//! It mirrors [`crate::users::load_users_db`]: given the live
//! [`FilesystemRead`] + [`FilesystemSecurity`] driver of the mounted root
//! volume (arxfs on a real installation), it builds a minimal root-backed
//! VFS (`crate::fs::root_backed_vfs`) and walks [`DRIVER_STORE_PATH`]
//! through the VFS's-checked per-inode delegation, collecting the
//! path of every bundle's `Run`.
//!
//! # What the walk does — and what it deliberately does not
//!
//! The walk is *structural path discovery only*. It yields the image path
//! of each bundle under `/System/Drivers/` (the store tree is organised
//! `<class>[/<vendor>]/<driver>/Run`, a bundle's firmware in a `Firmware/`
//! directory beside its `Run`, which is no image); it does **not**
//! read, parse, signature-verify, or otherwise trust a bundle. That is the
//! load gate's job (`tairix_drvhost::Host::load`), run only when — and
//! only when — a candidate wins a hardware-tree node.
//!
//! # Fail closed, never fatal
//!
//! Every refusal is contained to the offending entry: a sub-directory that
//! cannot be listed, an entry that cannot be `stat`-ed, a name that is not
//! a single well-formed path component, or anything past the bounds below
//! is **skipped** (counted, not collected) and the walk continues. A
//! `/System/Drivers/` that does not exist is not an error — a headless or
//! driverless install simply enumerates nothing and autoloads nothing. The scan yields whatever well-formed paths it
//! found; it never panics and never aborts the boot.
//!
//! # Credentials of the boot read
//!
//! Like the users-database read, the walk runs under the kernel's
//! bootstrap identity — `uid 0`, `gid 0`, **no** capabilities — which
//! carries no ambient power. The store directories are
//! reachable because their stored records make them searchable to
//! that identity, not because the kernel bypasses the check.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::appinfo::BundleEntry;
use tairix_abi::driver::filesystem::{DirVisit, FilesystemRead, FilesystemSecurity, NodeKind};
use tairix_abi::driver::firmware::FIRMWARE_DIR;
use tairix_abi::driver_store::is_first_folder;
use tairix_abi::Errno;
use tairix_caps::CapabilitySet;
use tairix_kernel_sec::{GroupId, UserId};
use tairix_log::{Field, Level, Sink};
use tairix_util::fmt::format_usize;

use crate::audit::{emit, AuditEvent};
use crate::fs::{BoundedReadError, Credentials, DirPosition, FinalLink, Path, Vfs, VfsError};

/// The store's address in the *whole* namespace, a volume whose own root is
/// `/` (the whole-root model the host tests model). A scan walks the store
/// relative to the root of the volume scanned, so a dedicated `/System`
/// volume carries it at [`SYSTEM_VOLUME_STORE_PATH`] instead.
pub use tairix_abi::driver_store::DRIVER_STORE_PATH;

/// Path of the signed-driver store **relative to the root of a dedicated
/// read-only `/System` volume** (design B, `plans/PI.md`): the store
/// [`DRIVER_STORE_PATH`] names, addressed on that volume. The kernel boot
/// path passes this when it scans the pre-unlock `/System` volume.
pub use tairix_abi::driver_store::SYSTEM_VOLUME_STORE_PATH;

/// Path of the image's settings defaults **relative to the root of the
/// read-only `/System` volume**: `/System/Defaults` as the volume sees it.
///
/// The store service confines the device manager's pre-unlock reads of
/// `network.conf` and `system.conf` strictly below this root — the defaults'
/// analogue of [`SYSTEM_VOLUME_STORE_PATH`].
pub const SYSTEM_VOLUME_DEFAULTS_PATH: &str = "/Defaults";

/// Maximum directory depth the walk descends *below* [`DRIVER_STORE_PATH`].
///
/// The store tree is `<class>[/<vendor>]/<driver>`, at most a
/// few levels deep; this is a fail-closed validation bound (a defence against a malformed or hostile on-disk tree, not a
/// scalable capacity), not a limit a legitimate store ever reaches. A
/// node deeper than this is skipped.
pub const MAX_STORE_DEPTH: usize = 8;

/// Maximum number of driver bundle image paths the walk collects.
///
/// A fail-closed validation bound: a store presenting
/// more entries than this is malformed, and the surplus is skipped rather
/// than allowed to grow the scan without limit.
pub const MAX_STORE_DRIVERS: usize = 256;

/// A walk of the signed-driver store a folder at a time, those the boot goes on
/// from [first](is_first_folder), so that what they hold is known before the whole
/// store has been read.
///
/// It finds the image path of every driver bundle and does nothing else with one.
/// Each path is understood verbatim by the scan (`tairix_drvhost::store`), which
/// reads and bind-decodes the bundle, and by the load gate
/// (`tairix_drvhost::Host::load`), which verifies it. The walk never errors: a
/// missing store, an unreadable directory, or a malformed entry all simply
/// contribute fewer paths.
pub struct StoreWalk {
    store_root: String,
    /// The volume's private view; nothing where it could not be had, and then no
    /// folder is.
    vfs: Option<Vfs>,
    /// The folders still to walk, the next one last.
    folders: Vec<String>,
    /// How many of those are read first.
    first: usize,
    drivers: usize,
    skipped: usize,
}

impl StoreWalk {
    /// The walk of the store at `store_root` on the mounted volume `fs`, its
    /// folders found.
    ///
    /// `store_root` is the store's path **relative to the root of `fs`** — the
    /// global [`DRIVER_STORE_PATH`] on a whole-root volume, or
    /// [`SYSTEM_VOLUME_STORE_PATH`] on a dedicated `/System` volume (design B).
    #[must_use]
    pub fn begin<F>(fs: &mut F, store_root: &str) -> Self
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        let mut walk = Self {
            store_root: String::from(store_root),
            vfs: crate::fs::root_backed_vfs().ok(),
            folders: Vec::new(),
            first: 0,
            drivers: 0,
            skipped: 0,
        };
        let Some(vfs) = &walk.vfs else {
            walk.skipped = 1;
            return walk;
        };
        let caps = CapabilitySet::empty();
        let cred = bootstrap_credentials(&caps);
        let entries = match list_dir(vfs, &cred, fs, store_root, &mut walk.skipped) {
            Ok(entries) => entries,
            // A store that is not there is one with no drivers, not a refusal.
            Err(Unlisted::Refused) => return walk,
            Err(Unlisted::NoMemory) => {
                walk.skipped += 1;
                return walk;
            }
        };
        let mut folders: Vec<(bool, String)> = Vec::new();
        for entry in entries {
            match entry.kind {
                NodeKind::Directory => folders.push((is_first_folder(&entry.name), entry.path)),
                NodeKind::Symlink => walk.skipped += 1,
                NodeKind::RegularFile => {}
            }
        }
        walk.first = folders.iter().filter(|(first, _)| *first).count();
        // Taken from the end: those read first last, each kind in the volume's order.
        folders.reverse();
        folders.sort_by_key(|(first, _)| *first);
        walk.folders = folders.into_iter().map(|(_, path)| path).collect();
        walk
    }

    /// Whether a folder read first is still to be walked.
    #[must_use]
    pub const fn first_left(&self) -> bool {
        self.first > 0
    }

    /// Walk the next folder, answering the image path of every driver bundle in it:
    /// `None`, once there is no other.
    pub fn next_folder<F>(&mut self, fs: &mut F) -> Option<Vec<String>>
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        let vfs = self.vfs.as_ref()?;
        let folder = self.folders.pop()?;
        self.first = self.first.saturating_sub(1);
        let caps = CapabilitySet::empty();
        let cred = bootstrap_credentials(&caps);
        let mut found = FoundDrivers {
            paths: Vec::new(),
            room: MAX_STORE_DRIVERS.saturating_sub(self.drivers),
            skipped: 0,
        };
        walk_dir(vfs, &cred, fs, &folder, 1, &mut found);
        self.drivers += found.paths.len();
        self.skipped += found.skipped;
        Some(found.paths)
    }

    /// Emit the walk's one [`AuditEvent::DriverStoreScanned`] record: how many
    /// bundles it found, and how many entries it skipped fail-closed.
    pub fn audit(&self, audit: &dyn Sink) {
        audit_scan(audit, &self.store_root, self.drivers, self.skipped);
    }
}

/// One entry of a store directory.
struct StoreEntry {
    name: String,
    path: String,
    kind: NodeKind,
}

/// The driver images found beneath one folder.
struct FoundDrivers {
    paths: Vec<String>,
    /// How many more the store may hold.
    room: usize,
    skipped: usize,
}

/// Why a store directory was not listed.
enum Unlisted {
    /// It is not there, the boot identity may not list it, or the volume faulted.
    Refused,
    NoMemory,
}

/// The entries of the store directory at `dir`.
///
/// No directory holds more entries than the whole store may: the surplus is counted
/// into `skipped`, never held, and so is an entry whose name is not one path
/// component.
fn list_dir<F>(
    vfs: &Vfs,
    cred: &Credentials<'_>,
    fs: &mut F,
    dir: &str,
    skipped: &mut usize,
) -> Result<Vec<StoreEntry>, Unlisted>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let dir_path = Path::parse(dir).map_err(|_| Unlisted::Refused)?;
    let mut entries: Vec<StoreEntry> = Vec::new();
    let mut unheld = false;
    vfs.list_via_secured(
        cred,
        &dir_path,
        fs,
        FinalLink::Follow,
        &mut DirPosition::default(),
        &mut |entry| {
            if entries.len() >= MAX_STORE_DRIVERS {
                *skipped += 1;
                return DirVisit::Take;
            }
            let held = entries
                .try_reserve(1)
                .ok()
                .and_then(|()| entry.owned().ok());
            let Some(mut owned) = held else {
                unheld = true;
                return DirVisit::Stop;
            };
            let name = core::mem::take(&mut owned.name);
            let mut path = String::with_capacity(dir.len() + 1 + name.len());
            path.push_str(dir.trim_end_matches('/'));
            path.push('/');
            path.push_str(&name);
            // Defend against a driver returning a name that is not a single path
            // component (an embedded `/`, an empty or dotted token).
            if Path::parse(&path).is_ok_and(|child| child.depth() == dir_path.depth() + 1) {
                // The listing carries each entry's kind, so the walk never resolves
                // a child again by path.
                entries.push(StoreEntry {
                    name,
                    path,
                    kind: owned.info.kind,
                });
            } else {
                *skipped += 1;
            }
            DirVisit::Take
        },
    )
    .map_err(|_| Unlisted::Refused)?;
    if unheld {
        return Err(Unlisted::NoMemory);
    }
    Ok(entries)
}

/// Collect into `found` the driver images under the directory at `dir`, descending
/// into sub-directories up to [`MAX_STORE_DEPTH`].
///
/// `depth` counts levels below the store root. Every fail-closed refusal is counted
/// and the walk goes on; nothing here returns an error.
fn walk_dir<F>(
    vfs: &Vfs,
    cred: &Credentials<'_>,
    fs: &mut F,
    dir: &str,
    depth: usize,
    found: &mut FoundDrivers,
) where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let Ok(entries) = list_dir(vfs, cred, fs, dir, &mut found.skipped) else {
        found.skipped += 1;
        return;
    };
    for entry in entries {
        if found.paths.len() >= found.room {
            // More than the store's validation bound: the surplus is refused
            // rather than growing the walk without limit.
            found.skipped += 1;
            continue;
        }
        match entry.kind {
            NodeKind::RegularFile if entry.name == BundleEntry::Run.as_str() => {
                found.paths.push(entry.path);
            }
            // What a bundle carries beside its `Run` is no image to scan.
            NodeKind::RegularFile => {}
            NodeKind::Directory if entry.name == FIRMWARE_DIR => {}
            NodeKind::Directory if depth < MAX_STORE_DEPTH => {
                walk_dir(vfs, cred, fs, &entry.path, depth + 1, found);
            }
            // Deeper than a legitimate store goes; or a link, which is neither an
            // image nor a directory to descend, and following one would let a name
            // outside the signed store decide what gets loaded.
            NodeKind::Directory | NodeKind::Symlink => found.skipped += 1,
        }
    }
}

/// The kernel's bootstrap filesystem identity — `uid 0`, `gid 0`, **no**
/// capabilities.
///
/// Defined once so the store enumeration and the [`DriverImageReader`]
/// read share the exact same credential rather than each carrying its own
/// copy. The identity carries no ambient power: store
/// paths are reachable only because their stored records make them
/// searchable/readable to it, never because the kernel bypasses the check.
fn bootstrap_credentials(caps: &CapabilitySet) -> Credentials<'_> {
    Credentials {
        uid: UserId(0),
        gid: GroupId(0),
        supplementary_gids: &[],
        caps,
    }
}

/// Maximum size, in bytes, of a single driver-bundle image the boot reader
/// will load into memory.
///
/// A fail-closed validation bound (a defence against a
/// malformed or hostile on-disk bundle, not a scalable capacity): a store
/// entry larger than this is refused rather than allowed to exhaust the
/// boot heap. A legitimate `.rxe` driver bundle (manifest + program) sits
/// far below this ceiling.
pub const MAX_DRIVER_IMAGE_LEN: usize = 16 * 1024 * 1024;

/// Why a [`DriverImageReader::read_image`] read refused.
///
/// Every variant is a fail-closed refusal. The
/// precise reason is retained for in-kernel logging; [`Self::to_errno`]
/// maps it to the stable [`Errno`] the user-space scan
/// (`tairix_drvhost::store`) records as the bundle's skip
/// reason.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DriverImageError {
    /// The path does not lie strictly within the store root the read was
    /// scoped to. The reader only ever reads driver bundles, never an
    /// arbitrary file (validate every input).
    OutsideStore,
    /// The path names a directory (or other non-file), not a regular file.
    NotAFile,
    /// The file is larger than [`MAX_DRIVER_IMAGE_LEN`].
    TooLarge,
    /// The driver read fewer bytes than the file's stated size (a short
    /// read); the partial bytes are discarded.
    ShortRead,
    /// The kernel heap could not hold the bytes asked for.
    OutOfMemory,
    /// The backing root-volume VFS refused the operation (not found,
    /// permission denied, driver I/O fault, …).
    Vfs(VfsError),
}

impl DriverImageError {
    /// Map to the stable user/kernel [`Errno`].
    #[must_use]
    pub const fn to_errno(self) -> Errno {
        match self {
            // A read aimed outside the sanctioned store is denied, not
            // merely "not found": treat it as a permission refusal.
            Self::OutsideStore => Errno::PermissionDenied,
            Self::NotAFile => Errno::OutOfRange,
            Self::TooLarge => Errno::LengthOutOfRange,
            // A short read is an I/O-shaped failure; `abi-v1` has no
            // dedicated `EIO`, so it collapses onto `NotImplemented` as
            // `VfsError::Io` does.
            Self::ShortRead => Errno::NotImplemented,
            Self::OutOfMemory => Errno::OutOfMemory,
            Self::Vfs(err) => err.to_errno(),
        }
    }
}

impl From<BoundedReadError> for DriverImageError {
    fn from(err: BoundedReadError) -> Self {
        match err {
            BoundedReadError::Vfs(err) => Self::Vfs(err),
            BoundedReadError::NotAFile => Self::NotAFile,
            BoundedReadError::TooLarge => Self::TooLarge,
            BoundedReadError::ShortRead => Self::ShortRead,
            BoundedReadError::OutOfMemory => Self::OutOfMemory,
        }
    }
}

impl From<VfsError> for DriverImageError {
    fn from(err: VfsError) -> Self {
        Self::Vfs(err)
    }
}

/// `true` iff `path` names a node strictly *below* `store_root` (the store
/// directory itself, or any path outside it, is rejected).
fn path_within_store(store_root: &str, path: &str) -> bool {
    match path.strip_prefix(store_root) {
        Some(rest) => rest.starts_with('/') && rest.len() > 1,
        None => false,
    }
}

/// Reads driver-bundle images off the mounted root volume's
/// `/System/Drivers/` store.
///
/// A [`StoreWalk`] finds *which* bundle paths exist; this reader
/// fetches the *bytes* of a chosen bundle, so the user-space scan
/// (`tairix_drvhost::store`) can parse and bind-decode it. The
/// reader is the byte-fetching half the scan's `ImageSource` seam needs;
/// the bin crate's `ImageSource` adapter (the one layer that may name
/// `drvhost`) delegates to it.
///
/// The root-backed VFS is built **once** at [`open`](Self::open) and reused
/// across every read (no per-read VFS construction),
/// as a [`StoreWalk`]'s is.
///
/// Like that walk and [`crate::users::load_users_db`], every read runs
/// under the kernel's bootstrap identity (`uid 0`, no capabilities): a bundle is reachable only because its stored
/// record makes it readable to that identity, never through an ambient
/// bypass.
pub struct DriverImageReader {
    vfs: Vfs,
}

impl DriverImageReader {
    /// Build a reader whose root mount is backed by the mounted root
    /// volume's driver, sharing the one root-backed-VFS builder.
    ///
    /// # Errors
    ///
    /// The [`VfsError`] from the shared root-mount builder if the private
    /// root mount cannot be constructed.
    pub fn open() -> Result<Self, VfsError> {
        Ok(Self {
            vfs: crate::fs::root_backed_vfs()?,
        })
    }

    /// Read the bundle image at `path` from the mounted volume,
    /// **appending** its bytes to `buf`.
    ///
    /// `path` must be an absolute path strictly below `store_root` (the
    /// store root the path was enumerated under, typically one
    /// a [`StoreWalk`] of the same `store_root` found). The
    /// read is bounded against [`MAX_DRIVER_IMAGE_LEN`] before a single
    /// byte is read and fails closed on any refusal,
    /// leaving `buf` unchanged from its entry length on error.
    ///
    /// Appending (rather than overwriting) matches the
    /// `tairix_drvhost::ImageSource` contract the bin-crate adapter
    /// fulfils.
    ///
    /// # Errors
    ///
    /// The [`DriverImageError`] naming the first check that refused.
    pub fn read_image<F>(
        &self,
        fs: &mut F,
        store_root: &str,
        path: &str,
        buf: &mut Vec<u8>,
    ) -> Result<(), DriverImageError>
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        self.read_image_prefix(fs, store_root, path, MAX_DRIVER_IMAGE_LEN, buf)
    }

    /// [`Self::read_image`], appending at most the first `len` bytes: a
    /// reader of the manifest at the head of an image reads no program.
    ///
    /// The whole image is still held to [`MAX_DRIVER_IMAGE_LEN`], so an
    /// image too large to load is refused here as there.
    ///
    /// # Errors
    ///
    /// As [`Self::read_image`].
    pub fn read_image_prefix<F>(
        &self,
        fs: &mut F,
        store_root: &str,
        path: &str,
        len: usize,
        buf: &mut Vec<u8>,
    ) -> Result<(), DriverImageError>
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        self.read_range(
            fs,
            store_root,
            path,
            MAX_DRIVER_IMAGE_LEN as u64,
            0,
            len,
            buf,
        )
        .map(drop)
    }

    /// Append up to `len` bytes from `offset` of the file at `path`, strictly
    /// below `store_root` and of at most `max` bytes, to `buf`, answering the
    /// file's whole size: the one read every store file goes through, a
    /// driver's firmware with its image.
    ///
    /// # Errors
    ///
    /// As [`Self::read_image`].
    #[allow(clippy::too_many_arguments)] // The one ranged store read: where, from what, how much, its bound.
    pub fn read_range<F>(
        &self,
        fs: &mut F,
        store_root: &str,
        path: &str,
        max: u64,
        offset: u64,
        len: usize,
        buf: &mut Vec<u8>,
    ) -> Result<u64, DriverImageError>
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        if !path_within_store(store_root, path) {
            return Err(DriverImageError::OutsideStore);
        }
        let caps = CapabilitySet::empty();
        let cred = bootstrap_credentials(&caps);
        let parsed = Path::parse(path)?;
        // Kept, as the store walk keeps it: a link planted in a bundle would
        // reach a file outside it.
        Ok(self.vfs.read_bounded_via_secured(
            &cred,
            &parsed,
            fs,
            tairix_abi::fs::FinalLink::Keep,
            max,
            offset,
            len,
            buf,
        )?)
    }

    /// Whether `path`, strictly below `store_root`, is a directory the boot
    /// identity may list: a bundle's firmware directory, for one.
    pub fn is_directory<F>(&self, fs: &mut F, store_root: &str, path: &str) -> bool
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        if !path_within_store(store_root, path) {
            return false;
        }
        let Ok(parsed) = Path::parse(path) else {
            return false;
        };
        let caps = CapabilitySet::empty();
        let cred = bootstrap_credentials(&caps);
        self.vfs
            .list_via_secured(
                &cred,
                &parsed,
                fs,
                FinalLink::Keep,
                &mut DirPosition::default(),
                &mut |_| DirVisit::Stop,
            )
            .is_ok()
    }
}

fn audit_scan(audit: &dyn Sink, store_root: &str, drivers: usize, skipped: usize) {
    let mut drivers_buf = [0u8; 12];
    let mut skipped_buf = [0u8; 12];
    emit(
        audit,
        Level::Info,
        AuditEvent::DriverStoreScanned,
        &[
            Field {
                key: "path",
                value: tairix_log::FieldValue::Str(store_root),
            },
            Field {
                key: "drivers",
                value: tairix_log::FieldValue::Str(format_usize(drivers, &mut drivers_buf)),
            },
            Field {
                key: "skipped",
                value: tairix_log::FieldValue::Str(format_usize(skipped, &mut skipped_buf)),
            },
        ],
    );
}

#[cfg(test)]
#[path = "driver_store_tests.rs"]
mod tests;
