//! The read-only `/System` file service (Design D, D2b-1 —
//! `plans/PI.md`).
//!
//! Under Design D the one disk the bootstrap floor brought up is owned for
//! the life of the system by the never-returning driver-store kthread
//! (`crate::shared_block::DriverStoreService`, D2a-2), which keeps the
//! read-only signed-bundle `/System` volume mounted. Everything that reads that volume — the in-kernel driver
//! autoload today, and the user-space `devmgr` over an IPC endpoint in
//! D2b-2 — needs exactly two operations against it: **list** the
//! `/System/Drivers/` store and **read** a bundle's bytes.
//!
//! This module is the one object that offers both: [`SystemFileService`]
//! owns a window onto the mounted `/System` volume's filesystem driver and
//! exposes [`SystemFileService::walk_store`] (the store-directory walk) and
//! the [`ImageSource`] read the signed-load pipeline pulls each bundle's
//! bytes through. It consolidates the two helpers the boot path previously
//! wired ad hoc — [`tairix_kernel_core::StoreWalk`] for the
//! listing and the now-removed `VfsImageSource` for the reads — behind a
//! single seam, so D2b-2 wraps *this* service in the
//! `IPC_RECV` loop rather than re-deriving the read path.
//!
//! # Layering
//!
//! The read itself belongs in `kernel/core`, which owns the root-mount
//! builder and the-checked per-inode delegation
//! ([`tairix_kernel_core::DriverImageReader`]) — but the [`ImageSource`]
//! trait lives in `userland/system/drvhost`, and the charter forbids `kernel/core`
//! from depending on a userland crate. The bin crate is the one layer that
//! may name `drvhost`, so this service lives here and
//! simply *delegates* to the kernel-core reader and store walk, adding no
//! authority of its own. Every capability and check stays in
//! `kernel/core`, which fails closed.
//!
//! # Borrow model
//!
//! The volume's filesystem driver needs `&mut` access per operation, but
//! [`ImageSource::read`] takes `&self`, so the driver is held behind a
//! [`RefCell`]. The two operations are strictly sequential and
//! single-threaded — the autoload lists the store once, then reads one
//! bundle at a time — so the borrow never overlaps. The root-backed VFS the
//! reader uses is built once at [`SystemFileService::open`].

use core::cell::RefCell;

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::{FilesystemRead, FilesystemSecurity};
use tairix_abi::driver::firmware::{FIRMWARE_DIR, FIRMWARE_FILE_MAX};
use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::Errno;
use tairix_drvhost::ImageSource;
use tairix_kernel_core::{
    DriverImageError, DriverImageReader, StoreWalk, VfsError, SYSTEM_VOLUME_DEFAULTS_PATH,
};

/// A read-only file service over the mounted `/System` volume: it lists the
/// signed `/System/Drivers/` store and reads a bundle's bytes through the
/// kernel's root-backed VFS.
///
/// Construct one with [`SystemFileService::open`], then [`walk_store`] the
/// store paths and hand `&service` (an [`ImageSource`]) to
/// `tairix_drvhost::store::DriverStore::scan` and the signed-load pipeline.
///
/// [`walk_store`]: SystemFileService::walk_store
pub struct SystemFileService<'a, F: ?Sized> {
    /// The root-backed VFS reader, its private root mount built once. Every read goes through its-checked,
    /// fail-closed delegation.
    reader: DriverImageReader,
    /// The store root the listing and the reads are rooted at, relative to
    /// the mounted volume's own root (the one definition
    /// the walk and the reader agree on). [`DriverImageReader::read_image`]
    /// validates every requested path lies strictly below it.
    store_root: &'a str,
    /// The mounted volume's filesystem driver, behind a [`RefCell`] because
    /// [`ImageSource::read`] is `&self` while the driver needs `&mut`; the
    /// list-then-read sequence never overlaps the borrow.
    fs: RefCell<&'a mut F>,
}

impl<'a, F> SystemFileService<'a, F>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    /// Open a service over the mounted volume's filesystem driver `fs`,
    /// constructing the root-backed VFS once. `store_root` is the store's
    /// path relative to the volume's root
    /// ([`tairix_kernel_core::SYSTEM_VOLUME_STORE_PATH`] on a `/System`
    /// volume, [`tairix_kernel_core::DRIVER_STORE_PATH`] on a whole-root
    /// volume).
    ///
    /// # Errors
    ///
    /// The [`VfsError`] from [`DriverImageReader::open`] if the private root
    /// mount cannot be built — the sole fail-closed refusal that prevents
    /// any read.
    pub fn open(fs: &'a mut F, store_root: &'a str) -> Result<Self, VfsError> {
        Ok(Self {
            reader: DriverImageReader::open()?,
            store_root,
            fs: RefCell::new(fs),
        })
    }

    /// Begin a walk of the installed driver store.
    ///
    /// This is a structural walk only: it grants no authority and verifies
    /// no signature, and is fail-closed — a missing, unreadable, or empty
    /// store yields fewer (or zero) paths, never an error.
    #[must_use]
    pub fn walk_store(&self) -> StoreWalk {
        StoreWalk::begin(&mut **self.fs.borrow_mut(), self.store_root)
    }

    /// The bundle paths in the next folder of `walk`; `None`, once there is no other.
    pub fn next_folder(&self, walk: &mut StoreWalk) -> Option<Vec<String>> {
        walk.next_folder(&mut **self.fs.borrow_mut())
    }

    /// The store's folder the bundle at `path` lies in, or `None` for a path outside
    /// the store.
    #[must_use]
    pub fn folder_of<'p>(&self, path: &'p str) -> Option<&'p str> {
        let below = path.strip_prefix(self.store_root)?.strip_prefix('/')?;
        below.split('/').next()
    }

    /// Read the image's default of one settings document off the mounted
    /// volume, **appending** its bytes to `buf`.
    ///
    /// The device manager needs `network.conf` / `system.conf` before the
    /// root is mounted — while the general VFS is not yet mounted — but this
    /// always-mounted read-only `/System` service can reach the defaults. The
    /// read is confined strictly below [`SYSTEM_VOLUME_DEFAULTS_PATH`] and
    /// runs under the same bootstrap identity and fail-closed
    /// [`DriverImageReader`] delegation as a bundle read — no new authority.
    ///
    /// The file set is closed ([`SystemConfigFile`]) and each member names
    /// its own path on the volume ([`SystemConfigFile::on_volume_path`]) —
    /// the place an image builder plants it — so only those files are ever
    /// reachable and never an arbitrary caller-named path.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when the file is absent (the benign "no
    /// configuration" case); otherwise the [`Errno`] the fail-closed read
    /// refused with.
    pub fn read_system_config(
        &self,
        which: SystemConfigFile,
        buf: &mut Vec<u8>,
    ) -> Result<(), Errno> {
        let mut fs = self.fs.borrow_mut();
        self.reader
            .read_image(
                &mut **fs,
                SYSTEM_VOLUME_DEFAULTS_PATH,
                which.on_volume_path(),
                buf,
            )
            .map_err(DriverImageError::to_errno)
    }
}

impl<F> SystemFileService<'_, F>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    /// Whether the bundle whose image is at `run` carries firmware: a
    /// [`FIRMWARE_DIR`] directory beside it.
    #[must_use]
    pub fn has_firmware(&self, run: &str) -> bool {
        let Some(dir) = firmware_dir(run) else {
            return false;
        };
        let mut fs = self.fs.borrow_mut();
        self.reader.is_directory(&mut **fs, self.store_root, &dir)
    }

    /// Append up to `len` bytes from `offset` of the firmware file `name` of
    /// the bundle whose image is at `run`, answering the file's whole size.
    /// `name` is one component the firmware protocol has already checked, so
    /// the read stays inside that bundle's [`FIRMWARE_DIR`].
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a bundle path with no directory, or the
    /// [`Errno`] the fail-closed read refused with.
    pub fn read_firmware(
        &self,
        run: &str,
        name: &str,
        offset: u32,
        len: u32,
        buf: &mut Vec<u8>,
    ) -> Result<u32, Errno> {
        let mut path = firmware_dir(run).ok_or(Errno::NotFound)?;
        path.push('/');
        path.push_str(name);
        let mut fs = self.fs.borrow_mut();
        let size = self
            .reader
            .read_range(
                &mut **fs,
                self.store_root,
                &path,
                u64::from(FIRMWARE_FILE_MAX),
                u64::from(offset),
                len as usize,
                buf,
            )
            .map_err(DriverImageError::to_errno)?;
        u32::try_from(size).map_err(|_| Errno::LengthOutOfRange)
    }
}

/// The firmware directory of the bundle whose image is at `run`.
fn firmware_dir(run: &str) -> Option<String> {
    let (dir, _) = run.rsplit_once('/')?;
    let mut path = String::with_capacity(dir.len() + 1 + FIRMWARE_DIR.len());
    path.push_str(dir);
    path.push('/');
    path.push_str(FIRMWARE_DIR);
    Some(path)
}

impl<F> ImageSource for SystemFileService<'_, F>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    /// Read the bundle at `path`, appending its bytes to `buf`
    /// (the [`ImageSource`] contract). Delegates to
    /// [`DriverImageReader::read_image`]; the precise refusal (a path
    /// outside the store, a non-file, an over-large image, a short read) is
    /// mapped to the stable [`Errno`] the scan records as the bundle's skip
    /// reason.
    fn read(&self, path: &str, buf: &mut Vec<u8>) -> Result<(), Errno> {
        let mut fs = self.fs.borrow_mut();
        self.reader
            .read_image(&mut **fs, self.store_root, path, buf)
            .map_err(DriverImageError::to_errno)
    }

    fn read_prefix(&self, path: &str, len: usize, buf: &mut Vec<u8>) -> Result<(), Errno> {
        let mut fs = self.fs.borrow_mut();
        self.reader
            .read_image_prefix(&mut **fs, self.store_root, path, len, buf)
            .map_err(DriverImageError::to_errno)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::vec;
    use tairix_kernel_core::SYSTEM_VOLUME_STORE_PATH;

    use crate::test_support::MockRootFs;

    #[test]
    fn a_walk_finds_every_bundle_of_the_mounted_store_and_the_folder_of_each() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/input/kbd/Run", b"K");
        fs.add_file("/System/Drivers/storage/blk/Run", b"B");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        let mut walk = service.walk_store();
        let paths: Vec<String> = core::iter::from_fn(|| service.next_folder(&mut walk))
            .flatten()
            .collect();
        assert_eq!(service.folder_of(&paths[0]), Some("input"));
        assert_eq!(service.folder_of("/System/Settings/network.conf"), None);
        assert_eq!(
            paths,
            vec![
                String::from("/System/Drivers/input/kbd/Run"),
                String::from("/System/Drivers/storage/blk/Run"),
            ],
            "every installed bundle path is discovered"
        );
    }

    #[test]
    fn a_bundles_firmware_is_read_in_ranges_from_beside_its_run_alone() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/network/radio/Run", b"R");
        fs.add_file(
            "/System/Drivers/network/radio/Firmware/radio.bin",
            b"0123456789",
        );
        fs.add_file("/System/Drivers/input/kbd/Run", b"K");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");
        let radio = "/System/Drivers/network/radio/Run";
        assert!(service.has_firmware(radio));
        assert!(!service.has_firmware("/System/Drivers/input/kbd/Run"));

        let mut buf = Vec::new();
        assert_eq!(
            service.read_firmware(radio, "radio.bin", 4, 3, &mut buf),
            Ok(10)
        );
        assert_eq!(buf, b"456");
        buf.clear();
        assert_eq!(
            service.read_firmware(radio, "radio.bin", 8, 100, &mut buf),
            Ok(10)
        );
        assert_eq!(buf, b"89", "the end, not past it");
        buf.clear();
        assert_eq!(
            service.read_firmware(radio, "radio.bin", 10, 1, &mut buf),
            Ok(10)
        );
        assert!(buf.is_empty());
        assert_eq!(
            service.read_firmware(radio, "other.bin", 0, 1, &mut buf),
            Err(Errno::NotFound)
        );
        assert_eq!(
            service.read_firmware("/System/Drivers/input/kbd/Run", "radio.bin", 0, 1, &mut buf),
            Err(Errno::NotFound),
            "another bundle's firmware is not this one's"
        );
    }

    #[test]
    fn a_walk_of_an_empty_store_is_not_an_error() {
        // A volume with no store directory yields no paths and never errors — the same service still reads cleanly.
        let mut fs = MockRootFs::new();
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");
        assert_eq!(service.next_folder(&mut service.walk_store()), None);
    }

    #[test]
    fn read_delegates_to_the_reader_and_appends() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/usb_hid", b"BUNDLE");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        // The scan pre-clears and reuses one buffer across bundles; prove a
        // non-empty prefix is preserved (the append contract).
        let mut buf = vec![0x01u8];
        service
            .read("/System/Drivers/usb_hid", &mut buf)
            .expect("a readable in-store bundle");
        assert_eq!(buf, vec![0x01, b'B', b'U', b'N', b'D', b'L', b'E']);
    }

    #[test]
    fn read_serves_multiple_bundles_through_the_one_borrowed_driver() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/a", b"AAA");
        fs.add_file("/System/Drivers/b", b"BB");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        let mut buf = Vec::new();
        service.read("/System/Drivers/a", &mut buf).expect("a");
        assert_eq!(buf, b"AAA");
        buf.clear();
        service.read("/System/Drivers/b", &mut buf).expect("b");
        assert_eq!(buf, b"BB");
    }

    #[test]
    fn a_missing_bundle_maps_to_not_found() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/present", b"x");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        let mut buf = Vec::new();
        assert_eq!(
            service.read("/System/Drivers/absent", &mut buf),
            Err(Errno::NotFound)
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn a_path_outside_the_store_is_denied() {
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Security/Users", b"secret");
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        let mut buf = Vec::new();
        assert_eq!(
            service.read("/System/Security/Users", &mut buf),
            Err(Errno::PermissionDenied)
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn read_system_config_reads_a_whitelisted_settings_file() {
        // Planted at the volume-relative path the ABI names, which is where
        // an image builder writes it — the read and the plant agree by
        // construction, never by two copied spellings.
        let mut fs = MockRootFs::new();
        for (which, bytes) in [
            (SystemConfigFile::Network, &b"wan.kind ethernet\n"[..]),
            (SystemConfigFile::System, &b"os.loginType graphical\n"[..]),
        ] {
            fs.add_file(&alloc::format!("/{}", which.volume_path()), bytes);
        }
        let service =
            SystemFileService::open(&mut fs, SYSTEM_VOLUME_STORE_PATH).expect("root mount builds");

        for (which, expected) in [
            (SystemConfigFile::Network, &b"wan.kind ethernet\n"[..]),
            (SystemConfigFile::System, &b"os.loginType graphical\n"[..]),
        ] {
            let mut buf = Vec::new();
            service
                .read_system_config(which, &mut buf)
                .expect("the whitelisted config reads");
            assert_eq!(buf, expected, "{which:?}");
        }
    }

    #[test]
    fn every_whitelisted_config_lies_under_the_confinement_root() {
        // The read is confined below the defaults tree, so a file whose
        // volume path escaped it would be refused rather than read: the two
        // spellings must agree or the whole set becomes unreachable.
        let root = SYSTEM_VOLUME_DEFAULTS_PATH
            .strip_prefix('/')
            .expect("the confinement root is absolute");
        for which in [SystemConfigFile::System, SystemConfigFile::Network] {
            let rest = which
                .volume_path()
                .strip_prefix(root)
                .unwrap_or_else(|| panic!("{which:?} lies outside {SYSTEM_VOLUME_DEFAULTS_PATH}"));
            assert!(rest.starts_with('/'), "{which:?}");
        }
    }

    #[test]
    fn read_system_config_of_an_absent_file_is_not_found() {
        // An unprovisioned system simply has no config file: a benign
        // fail-closed `NotFound` the device manager reads as "no
        // configuration", never a fabricated default.
        let mut fs = MockRootFs::new();
        let service =
            SystemFileService::open(&mut fs, "/System/Drivers").expect("root mount builds");

        let mut buf = Vec::new();
        assert_eq!(
            service.read_system_config(SystemConfigFile::Network, &mut buf),
            Err(Errno::NotFound)
        );
        assert!(buf.is_empty());
    }
}
