//! The root-volume storage the `CAP_USER_ADMIN` account-administration
//! engine commits through (`plans/CAPABILITY_USE.md` CU4).
//!
//! `/System/Security` lives on the **writable root volume**,
//! which the VFS mount layout deliberately shadows with the read-only
//! `/System` volume — the account databases are reachable only through the
//! driver backing the root volume, exactly like the boot-time load.
//! The engine therefore shares the **one** registered root-volume driver
//! (the same `DriverLock`-serialised instance the `fs_*` syscalls run
//! against): the volume has a single writer, so its copy-on-write
//! allocation state can never diverge between two independent windows, and
//! every mutation is visible to the filesystem cache wrapped around that
//! driver.
//!
//! Persistence is crash-safe: each file is written whole to a sibling
//! temporary node carrying the record the file is defined to have, then
//! renamed over the original, so a power cut mid-write leaves either the
//! old or the new file — never a torn one. Home provisioning walks
//! and creates the directory path, the leaf born owner-only for the new
//! account, and gives it the fixed home shape through the one shared walk
//! ([`tairix_users::provision_home_shape`]).

use alloc::sync::Arc;

use tairix_abi::driver::filesystem::{
    AllocationClass, FilesystemRead, FilesystemSecurity, FilesystemWrite, NodeId, NodeKind,
    NodeSecurity,
};
use tairix_abi::{DriverError, Errno};
use tairix_kernel_core::{DriverLock, UserAdminBacking};
use tairix_users::{provision_home_shape, SecurityFile, ShapeError, HOME_MODE};

/// The production [`UserAdminBacking`]: commits the engine's edits to the
/// mounted root volume.
pub struct RootAdminBacking<F: 'static> {
    /// The root volume's single registered driver, shared with the `fs_*`
    /// path (`LateFilesystem::register` returns this lock). A sleep lock,
    /// because a commit parks on device completion; holding it serialises
    /// an admin commit against every concurrent `fs_*` operation on the
    /// same volume.
    fs: Arc<DriverLock<F>>,
}

impl<F> RootAdminBacking<F> {
    /// Share the registered root-volume driver.
    #[must_use]
    pub const fn new(fs: Arc<DriverLock<F>>) -> Self {
        Self { fs }
    }
}

impl<F> UserAdminBacking for RootAdminBacking<F>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity + Send + 'static,
{
    /// The account files are the system's own write set, so their rewrite
    /// may draw on the volume's reserve once users have filled it.
    fn persist(&self, files: &[(SecurityFile, &[u8])]) -> Result<(), Errno> {
        let mut fs = self.fs.lock();
        let fs = &mut *fs;
        fs.set_allocation_class(AllocationClass::System);
        let persisted = persist_files(fs, files);
        fs.set_allocation_class(AllocationClass::Ordinary);
        persisted
    }

    fn provision_home(&self, home: &str, uid: u32, gid: u32) -> Result<(), Errno> {
        // The engine validated `home` as a bounded absolute path; re-check
        // the shape here so this window can never be driven relative
        // (fail closed).
        let mut components = home.split('/');
        if components.next() != Some("") {
            return Err(Errno::OutOfRange);
        }
        let mut fs = self.fs.lock();
        let fs = &mut *fs;
        let mut dir = fs.root();
        let mut leaf = None;
        let mut remaining = components.peekable();
        while let Some(component) = remaining.next() {
            if component.is_empty() {
                return Err(Errno::OutOfRange);
            }
            let is_leaf = remaining.peek().is_none();
            match fs.lookup(dir, component.as_bytes()) {
                Ok(node) => {
                    // An already-present directory keeps its ownership:
                    // provisioning is idempotent and never rewrites
                    // existing data. A non-directory in the path is not a
                    // home and is refused rather than replaced.
                    let info = fs.node_info(node).map_err(DriverError::as_errno)?;
                    if info.kind != NodeKind::Directory {
                        return Err(Errno::AlreadyExists);
                    }
                    dir = node;
                }
                Err(DriverError::NotFound) => {
                    let record = if is_leaf {
                        NodeSecurity::new(HOME_MODE, uid, gid)
                    } else {
                        NodeSecurity::created(NodeKind::Directory, 0, 0)
                    };
                    dir = fs
                        .create(dir, component.as_bytes(), NodeKind::Directory, &record)
                        .map_err(DriverError::as_errno)?;
                }
                Err(err) => return Err(err.as_errno()),
            }
            if is_leaf {
                leaf = Some(dir);
            }
        }
        // A path with no components ("/") provisions nothing.
        let Some(home) = leaf else {
            return Err(Errno::OutOfRange);
        };
        // Fill in the shape only inside a home this account owns. An
        // administrator may point a new account at a directory that
        // already exists; creating directories for the new account inside
        // somebody else's home would be provisioning one principal's
        // storage into another's.
        if fs.security(home).map_err(DriverError::as_errno)?.uid == uid {
            provision_home_shape(fs, home, uid, gid).map_err(|err| match err {
                ShapeError::Driver(err) => err.as_errno(),
                ShapeError::Occupied => Errno::AlreadyExists,
            })?;
        }
        fs.flush().map_err(DriverError::as_errno)
    }
}

/// Replace each of `files`, in order, and make the replacements durable.
fn persist_files<F>(fs: &mut F, files: &[(SecurityFile, &[u8])]) -> Result<(), Errno>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity + ?Sized,
{
    let mut held: Option<(&str, NodeId)> = None;
    for (file, text) in files {
        let (parent, _) = file.path().rsplit_once('/').ok_or(Errno::OutOfRange)?;
        let dir = match held {
            Some((path, dir)) if path == parent => dir,
            _ => {
                let dir = resolve_dir(fs, parent)?;
                held = Some((parent, dir));
                dir
            }
        };
        replace_file(fs, dir, *file, text)?;
    }
    fs.flush().map_err(DriverError::as_errno)
}

/// Resolve the absolute directory `path` on the root volume's own tree.
fn resolve_dir<F>(fs: &mut F, path: &str) -> Result<NodeId, Errno>
where
    F: FilesystemRead + ?Sized,
{
    let mut dir = fs.root();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        dir = fs
            .lookup(dir, component.as_bytes())
            .map_err(DriverError::as_errno)?;
    }
    Ok(dir)
}

/// Replace `file` in `dir` with `data`, crash-safely: the bytes are written
/// whole to a sibling temporary carrying the file's own record, then renamed
/// over the original. A missing original is created by the rename: the
/// record is the file's definition, never a guess.
fn replace_file<F>(fs: &mut F, dir: NodeId, file: SecurityFile, data: &[u8]) -> Result<(), Errno>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity + ?Sized,
{
    const TMP_SUFFIX: &[u8] = b".tmp";
    let name = file.name().as_bytes();
    let mut tmp_name = [0u8; 32];
    let tmp_name = tmp_name
        .get_mut(..name.len() + TMP_SUFFIX.len())
        .ok_or(Errno::LengthOutOfRange)?;
    let (stem, suffix) = tmp_name.split_at_mut(name.len());
    stem.copy_from_slice(name);
    suffix.copy_from_slice(TMP_SUFFIX);

    // Clear any stale temporary from an interrupted earlier commit.
    match fs.remove(dir, tmp_name) {
        Ok(()) | Err(DriverError::NotFound) => {}
        Err(err) => return Err(err.as_errno()),
    }

    let tmp = fs
        .create(dir, tmp_name, NodeKind::RegularFile, &file.record())
        .map_err(DriverError::as_errno)?;
    // The whole file or none of it: a driver may store less than it was
    // handed as back-pressure, so the write resumes rather than being read as
    // a failure — but a genuine refusal still drops the temp instead of
    // letting a truncated file be renamed over the live one.
    if let Err(err) = fs.write_all(tmp, 0, data) {
        let _ = fs.remove(dir, tmp_name);
        return Err(err.as_errno());
    }
    // Land the temp durably before it replaces the original, so the rename
    // can never expose a half-written file.
    fs.flush().map_err(DriverError::as_errno)?;
    fs.rename(dir, tmp_name, dir, name)
        .map_err(DriverError::as_errno)
}

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::vec::Vec;

    use tairix_abi::driver::block::Block;
    use tairix_abi::home::{HOME_FILES_DIR, HOME_FILES_SUBDIRS};
    use tairix_drv_fs_arxfs::{EntropySource, Keying, ARXFS};
    use tairix_users::{
        appdata_root_security, appdata_transit_security, APPDATA_ROOT, APPDATA_ROOT_PARENTS,
        HOME_SUBDIRS,
    };

    const SYSTEM_DIR: NodeSecurity = NodeSecurity::created(NodeKind::Directory, 0, 0);
    const SYSTEM_FILE: NodeSecurity = NodeSecurity::created(NodeKind::RegularFile, 0, 0);
    /// A record no security file is defined to have, so a replacement that
    /// kept the original's is caught.
    const STRAY: NodeSecurity = NodeSecurity::new(0o666, 7, 7);
    const SECTOR: usize = 512;
    const SECTOR_U32: u32 = 512;

    /// Deterministic test entropy; production uses the platform RNG.
    struct TestEntropy(u8);

    impl EntropySource for TestEntropy {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), DriverError> {
            for byte in out.iter_mut() {
                *byte = self.0;
                self.0 = self.0.wrapping_add(1);
            }
            Ok(())
        }
    }

    /// A minimal in-memory block device for formatting a test volume.
    struct VecBlock(Vec<u8>);

    impl Block for VecBlock {
        fn geometry(&self) -> Result<tairix_abi::driver::block::BlockGeometry, DriverError> {
            Ok(tairix_abi::driver::block::BlockGeometry {
                block_size: SECTOR_U32,
                block_count: (self.0.len() / SECTOR) as u64,
            })
        }

        fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
            let start = usize::try_from(lba).map_err(|_| DriverError::OutOfRange)? * SECTOR;
            let end = start + buf.len();
            if end > self.0.len() {
                return Err(DriverError::OutOfRange);
            }
            buf.copy_from_slice(&self.0[start..end]);
            Ok(())
        }

        fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
            let start = usize::try_from(lba).map_err(|_| DriverError::OutOfRange)? * SECTOR;
            let end = start + buf.len();
            if end > self.0.len() {
                return Err(DriverError::OutOfRange);
            }
            self.0[start..end].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    /// A small volume laid out like an image's default root, plaintext
    /// included: `/System/Security/{Ntlm,Users,Groups}` under a stray record,
    /// and an empty `/Users`.
    fn backing() -> RootAdminBacking<ARXFS<VecBlock>> {
        let block = VecBlock(alloc::vec![0u8; 4 * 1024 * 1024]);
        let mut fs = ARXFS::format(block, 64, Keying::Plaintext, &mut TestEntropy(3))
            .expect("test volume formats");
        let root = fs.root();
        let system = fs
            .create(root, b"System", NodeKind::Directory, &SYSTEM_DIR)
            .expect("mkdir System");
        let security = fs
            .create(system, b"Security", NodeKind::Directory, &SYSTEM_DIR)
            .expect("mkdir Security");
        for name in [&b"Ntlm"[..], &b"Users"[..], &b"Groups"[..]] {
            let file = fs
                .create(security, name, NodeKind::RegularFile, &STRAY)
                .expect("create db file");
            let written = fs.write_at(file, 0, b"seed").expect("seed db file");
            assert_eq!(written, 4);
        }
        fs.create(root, b"Users", NodeKind::Directory, &SYSTEM_DIR)
            .expect("mkdir Users");
        let nodes = Arc::new(tairix_kernel_core::fs::VolumeNodes::new(1));
        RootAdminBacking::new(Arc::new(DriverLock::new(fs, nodes)))
    }

    fn read_file(backing: &RootAdminBacking<ARXFS<VecBlock>>, name: &[u8]) -> Vec<u8> {
        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let security = resolve_dir(fs, "/System/Security").expect("Security resolves");
        let node = fs.lookup(security, name).expect("file exists");
        let info = fs.node_info(node).expect("info");
        let mut buf = alloc::vec![0u8; usize::try_from(info.size).expect("fits")];
        let read = fs.read_at(node, 0, &mut buf).expect("reads");
        assert_eq!(read, buf.len());
        buf
    }

    const WRITES: [(SecurityFile, &[u8]); 3] = [
        (SecurityFile::Ntlm, b"tairix-ntlm-v1\n"),
        (SecurityFile::Users, b"tairix-users-v1\n"),
        (SecurityFile::Groups, b"tairix-groups-v1\n"),
    ];

    #[test]
    fn persist_replaces_each_file_whole_under_its_own_record() {
        let backing = backing();
        backing.persist(&WRITES).expect("persists");
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let security_dir = resolve_dir(fs, "/System/Security").expect("resolves");
            for (file, _) in WRITES {
                let node = fs
                    .lookup(security_dir, file.name().as_bytes())
                    .expect("exists");
                assert_eq!(fs.security(node), Ok(file.record()), "{file:?}");
                let tmp = alloc::format!("{}.tmp", file.name());
                assert_eq!(
                    fs.lookup(security_dir, tmp.as_bytes()).unwrap_err(),
                    DriverError::NotFound,
                    "no temporary is left behind"
                );
            }
        }
        for (file, text) in WRITES {
            assert_eq!(read_file(&backing, file.name().as_bytes()), text);
        }
    }

    #[test]
    fn persist_writes_only_the_files_it_is_given() {
        let backing = backing();
        backing.persist(&WRITES[..1]).expect("persists");
        assert_eq!(read_file(&backing, b"Ntlm"), b"tairix-ntlm-v1\n");
        assert_eq!(read_file(&backing, b"Users"), b"seed");
    }

    /// Fill the volume with ordinary writes under `/Users` until it refuses.
    fn fill(backing: &RootAdminBacking<ARXFS<VecBlock>>) {
        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users");
        let body = alloc::vec![0x3Cu8; 4096];
        for file in 0..10_000 {
            let name = alloc::format!("fill{file}");
            let filled = fs
                .create(users, name.as_bytes(), NodeKind::RegularFile, &SYSTEM_FILE)
                .and_then(|made| fs.write_at(made, 0, &body));
            if filled.is_err() {
                fs.flush().expect("publish the fill");
                return;
            }
        }
        panic!("the volume never filled");
    }

    #[test]
    fn persist_rewrites_both_databases_on_a_volume_users_have_filled() {
        let backing = backing();
        fill(&backing);
        backing
            .persist(&WRITES)
            .expect("the system's own write draws on the reserve");
        assert_eq!(read_file(&backing, b"Users"), b"tairix-users-v1\n");
        assert_eq!(read_file(&backing, b"Groups"), b"tairix-groups-v1\n");
    }

    #[test]
    fn provisioning_a_home_on_a_full_volume_is_refused_like_any_user_write() {
        let backing = backing();
        fill(&backing);
        assert_eq!(
            backing.provision_home("/Users/late", 1001, 1001),
            Err(Errno::NoSpace),
            "a home holds user data, so its provisioning is ordinary"
        );
    }

    #[test]
    fn persist_recreates_a_missing_file_under_its_own_record() {
        let backing = backing();
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let security = resolve_dir(fs, "/System/Security").expect("resolves");
            fs.remove(security, b"Ntlm").expect("removes");
        }
        backing.persist(&WRITES[..1]).expect("persists");
        assert_eq!(read_file(&backing, b"Ntlm"), b"tairix-ntlm-v1\n");
        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let security = resolve_dir(fs, "/System/Security").expect("resolves");
        let node = fs.lookup(security, b"Ntlm").expect("recreated");
        assert_eq!(fs.security(node), Ok(SecurityFile::Ntlm.record()));
    }

    #[test]
    fn provision_home_creates_an_owner_only_directory_idempotently() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions");
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
            let home = fs.lookup(users, b"grace").expect("home exists");
            let info = fs.node_info(home).expect("info");
            assert_eq!(info.kind, NodeKind::Directory);
            let security = fs.security(home).expect("security");
            assert_eq!(security.mode, HOME_MODE);
            assert_eq!(security.uid, 1001);
            assert_eq!(security.gid, 100);
        }
        // A second provisioning of the same home is a no-op success.
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("idempotent");

        // A relative or empty path is refused fail-closed.
        assert_eq!(
            backing.provision_home("Users/grace", 1, 1),
            Err(Errno::OutOfRange)
        );
        assert_eq!(backing.provision_home("/", 1, 1), Err(Errno::OutOfRange));
    }

    /// A provisioned home carries the fixed shape, each directory owned by
    /// the account and owner-only. Without it the first per-user write —
    /// a settings store, an app cache — lands on a missing ancestor.
    #[test]
    fn provision_home_lays_down_the_fixed_home_shape() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions");

        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
        let home = fs.lookup(users, b"grace").expect("home exists");
        for name in HOME_SUBDIRS {
            let node = fs
                .lookup(home, name.as_bytes())
                .unwrap_or_else(|_| panic!("{name} exists in a fresh home"));
            assert_eq!(
                fs.node_info(node).expect("info").kind,
                NodeKind::Directory,
                "{name} is a directory"
            );
            let security = fs.security(node).expect("security");
            assert_eq!(security.mode, HOME_MODE, "{name} is owner-only");
            assert_eq!(security.uid, 1001, "{name} belongs to the account");
            assert_eq!(security.gid, 100, "{name} carries the primary group");
        }
        let files = fs
            .lookup(home, HOME_FILES_DIR.as_bytes())
            .expect("the home's Home folder exists");
        for name in HOME_FILES_SUBDIRS {
            let node = fs
                .lookup(files, name.as_bytes())
                .unwrap_or_else(|_| panic!("{name} exists in a fresh Home folder"));
            assert_eq!(fs.node_info(node).expect("info").kind, NodeKind::Directory);
            let security = fs.security(node).expect("security");
            assert_eq!(
                (security.mode, security.uid, security.gid),
                (HOME_MODE, 1001, 100),
                "{name} is the account's own, owner-only"
            );
        }
    }

    /// The gated per-app data roots are provisioned with the account, owned by
    /// the app-data service, and reachable by it through the search-only
    /// transit grant — and by nothing else.
    #[test]
    fn provision_home_lays_down_the_gated_per_app_data_roots() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions");

        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
        let home = fs.lookup(users, b"grace").expect("home exists");
        let transit = appdata_transit_security(1001, 100).expect("one entry fits");
        assert_eq!(fs.security(home).expect("security"), transit);
        for parent in APPDATA_ROOT_PARENTS {
            let node = fs
                .lookup(home, parent.as_bytes())
                .unwrap_or_else(|_| panic!("{parent} exists"));
            assert_eq!(fs.security(node).expect("security"), transit);
            let gated = fs
                .lookup(node, APPDATA_ROOT.as_bytes())
                .unwrap_or_else(|_| panic!("{parent}/{APPDATA_ROOT} exists"));
            assert_eq!(
                fs.security(gated).expect("security"),
                appdata_root_security()
            );
        }
    }

    /// A directory an application planted at the gated root's name is
    /// re-stamped with the service's own record rather than served out of:
    /// only the service could legitimately have created it, so a pre-existing
    /// one is never trusted.
    #[test]
    fn provision_home_reclaims_a_planted_app_data_root() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions");
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
            let home = fs.lookup(users, b"grace").expect("home exists");
            let settings = fs.lookup(home, b"Settings").expect("Settings exists");
            let gated = fs
                .lookup(settings, APPDATA_ROOT.as_bytes())
                .expect("gated root exists");
            // An account-owned, world-writable, ungated decoy.
            fs.set_security(gated, NodeSecurity::new(0o777, 1001, 100))
                .expect("the decoy is planted");
        }

        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("re-provisions");

        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
        let home = fs.lookup(users, b"grace").expect("home exists");
        let settings = fs.lookup(home, b"Settings").expect("Settings exists");
        let gated = fs
            .lookup(settings, APPDATA_ROOT.as_bytes())
            .expect("gated root exists");
        assert_eq!(
            fs.security(gated).expect("security"),
            appdata_root_security(),
            "the gate is re-asserted, not inherited"
        );
    }

    /// Re-provisioning fills in a missing directory and leaves an existing
    /// one exactly as it is, including one the account replaced with a file
    /// of its own: provisioning never rewrites a user's own data.
    #[test]
    fn provision_home_repairs_a_missing_shape_without_rewriting_what_is_there() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions");
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
            let home = fs.lookup(users, b"grace").expect("home exists");
            let settings = fs.lookup(home, b"Settings").expect("Settings exists");
            fs.remove(settings, APPDATA_ROOT.as_bytes())
                .expect("removes the gated root");
            fs.remove(home, b"Settings").expect("removes Settings");
            fs.remove(home, b"Desktop").expect("removes Desktop");
            fs.create(
                home,
                b"Desktop",
                NodeKind::RegularFile,
                &NodeSecurity::new(0o644, 1001, 100),
            )
            .expect("the account puts a file there instead");
        }

        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("idempotent");

        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
        let home = fs.lookup(users, b"grace").expect("home exists");
        let settings = fs.lookup(home, b"Settings").expect("Settings is restored");
        assert_eq!(
            fs.node_info(settings).expect("info").kind,
            NodeKind::Directory
        );
        let desktop = fs.lookup(home, b"Desktop").expect("Desktop is still there");
        assert_eq!(
            fs.node_info(desktop).expect("info").kind,
            NodeKind::RegularFile,
            "what the account put there is left alone"
        );
    }

    /// An administrator pointing a new account at a directory that already
    /// belongs to somebody else provisions nothing inside it: one
    /// principal's storage is never laid out in another's home.
    #[test]
    fn provision_home_never_lays_a_shape_inside_another_accounts_home() {
        let backing = backing();
        backing
            .provision_home("/Users/grace", 1001, 100)
            .expect("provisions grace");
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
            let home = fs.lookup(users, b"grace").expect("home exists");
            let settings = fs.lookup(home, b"Settings").expect("Settings exists");
            fs.remove(settings, APPDATA_ROOT.as_bytes())
                .expect("removes the gated root");
            fs.remove(home, b"Settings").expect("removes Settings");
        }

        backing
            .provision_home("/Users/grace", 2002, 200)
            .expect("succeeds without touching the home");

        let mut fs = backing.fs.lock();
        let fs = &mut *fs;
        let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
        let home = fs.lookup(users, b"grace").expect("home exists");
        assert_eq!(
            fs.lookup(home, b"Settings").unwrap_err(),
            DriverError::NotFound,
            "nothing was created for the other account"
        );
        assert_eq!(
            fs.security(home).expect("security").uid,
            1001,
            "and the owner is unchanged"
        );
    }

    #[test]
    fn provision_home_refuses_a_leaf_that_is_a_file() {
        let backing = backing();
        {
            let mut fs = backing.fs.lock();
            let fs = &mut *fs;
            let users = fs.lookup(fs.root(), b"Users").expect("Users exists");
            fs.create(users, b"grace", NodeKind::RegularFile, &SYSTEM_FILE)
                .expect("plant a file");
        }
        assert_eq!(
            backing.provision_home("/Users/grace", 1001, 100),
            Err(Errno::AlreadyExists)
        );
    }
}
