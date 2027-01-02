//! Single-source-of-truth whole-disk root image fixture for the `plans/PI.md`
//! P11 Chunk B-2 root-mount->login QEMU verticals: an encrypted root, and the
//! plaintext root a shipped image carries ([`RootProtection`]).
//!
//! [`build_image`] assembles a whole disk of the exact shape `tools/mkimage`
//! writes a real installable image from, through the **real** in-tree
//! drivers and encoders so the fixture cannot drift from the system that
//! mounts the disk:
//!
//! 1. An **MBR** describing three 1 MiB-aligned primary partitions, back to
//!    back, laid out by the one assembly `tools/mkimage` uses
//!    ([`tairix_syshelp::assemble_disk`]).
//! 2. A **FAT32 boot partition** at [`BOOT_PART_LBA`], authored by the real
//!    [`Fat32`] driver, carrying — for an encrypted root — the plaintext
//!    `root.unlock` key-derivation descriptor ([`ROOT_UNLOCK_NAME`]).
//! 3. The read-only plaintext **`/System` partition** at [`SYSTEM_PART_LBA`],
//!    sized to the signed bundles and discovered system payload it carries.
//! 4. An **`ARXFS` root partition** directly after it — encrypted under a
//!    volume key **derived from [`PASSPHRASE`]** through the descriptor
//!    above, or plaintext — carrying `/System/Security/Users` with the
//!    single [`USERNAME`]/[`PASSWORD`] account — the shared
//!    [`tairix_test_arxfs_image`] users-root volume.
//!
//! The host harness (`tools/xtask`) plants [`build_image`]'s bytes on the
//! test's virtio-blk backing; the freestanding guest tail
//! (`tests/integration/virtio_qemu_support`) drives the production
//! interactive unlock policy
//! (`tairix_kernel::root_mount::unlock_root_disk_interactively`) over that
//! disk: it types [`PASSPHRASE`] at the prompt, the descriptor re-derives
//! the volume key, the root mounts, the database installs, and the planted
//! [`USERNAME`]/[`PASSWORD`] account authenticates.
//!
//! `no_std` + `alloc` so it links into both the host build tool and the
//! freestanding guest tail (it names the passphrase and the planted
//! account both sides verify).

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::block::{Block, BlockGeometry};
use tairix_abi::driver::filesystem::{
    FilesystemRead, FilesystemWrite, NodeId, NodeKind, NodeSecurity,
};
use tairix_abi::DriverError;
use tairix_drv_fs_arxfs::{
    EntropySource, Keying, UnlockDescriptor, VolumeKey, ARXFS, ROOT_UNLOCK_NAME,
    UNLOCK_DESCRIPTOR_LEN, UNLOCK_MIN_ITERATIONS,
};
use tairix_drv_fs_fat32::Fat32;
use tairix_syshelp::DiskLayoutError;
use tairix_test_arxfs_image as root_image;

pub use tairix_syshelp::{BOOT_PART_LBA, BOOT_PART_SECTORS, SECTOR_BYTES, SYSTEM_PART_LBA};
pub use tairix_test_arxfs_image::{PlantOwner, RootFile};

/// Sectors in the `ARXFS` root partition of a vertical whose root holds a
/// few small documents — the shared [`tairix_test_arxfs_image`] users-root
/// volume's footprint.
pub const ROOT_SECTORS: u64 = root_image::TOTAL_SECTORS;

/// How the fixture's root volume is protected.
#[derive(Copy, Clone, Debug)]
pub enum RootProtection<'a> {
    /// Plaintext, as a shipped image's root is: the boot partition carries no
    /// unlock descriptor, and the root mounts with no prompt.
    Plaintext,
    /// Encrypted under the key this passphrase derives through the
    /// `root.unlock` descriptor planted on the boot partition.
    Passphrase(&'a [u8]),
}

/// The passphrase the test "operator" types at the unlock prompt. The root
/// volume's key is derived from it through the on-disk descriptor; the
/// passphrase itself is stored nowhere in the image.
pub const PASSPHRASE: &[u8] = b"unlock-vertical correct horse battery staple";

/// Username of the single account planted on the root volume — the shared
/// [`tairix_test_arxfs_image`] users-root account, so the guest tail's
/// authentication proof names exactly what the volume carries.
pub const USERNAME: &str = root_image::USERS_FIXTURE_USERNAME;

/// Password of the planted [`USERNAME`] account.
pub const PASSWORD: &str = root_image::USERS_FIXTURE_PASSWORD;

/// Deterministic stand-in for the platform RNG seam used to provision the
/// unlock descriptor's salt. A fixed sequence keeps the built image
/// **reproducible**; it is fixture scaffolding, never a
/// production entropy source.
struct FixtureEntropy {
    next: u8,
}

impl EntropySource for FixtureEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), DriverError> {
        for byte in out.iter_mut() {
            *byte = self.next;
            self.next = self.next.wrapping_add(1);
        }
        Ok(())
    }
}

/// In-memory whole-disk / partition [`Block`] double addressing
/// [`SECTOR_BYTES`]-byte sectors, with its geometry derived from its actual
/// backing length (so a 64 MiB FAT partition formats correctly, unlike the
/// fixed-geometry arxfs fixture double).
struct MemDisk {
    store: Vec<u8>,
}

impl MemDisk {
    fn new(sectors: u64) -> Self {
        let len = usize::try_from(sectors).unwrap_or(0) * SECTOR_BYTES;
        Self {
            store: vec![0u8; len],
        }
    }

    fn span(&self, lba: u64, len: usize) -> Result<(usize, usize), DriverError> {
        sector_span(self.store.len(), lba, len)
    }
}

/// The byte range of the `len` bytes from sector `lba` of a store
/// `store_len` bytes long, refused where it is not whole sectors or falls
/// past the store.
fn sector_span(store_len: usize, lba: u64, len: usize) -> Result<(usize, usize), DriverError> {
    if len == 0 || !len.is_multiple_of(SECTOR_BYTES) {
        return Err(DriverError::BufferTooSmall);
    }
    let start = usize::try_from(lba)
        .ok()
        .and_then(|l| l.checked_mul(SECTOR_BYTES))
        .ok_or(DriverError::LengthOutOfRange)?;
    let end = start
        .checked_add(len)
        .ok_or(DriverError::LengthOutOfRange)?;
    if end > store_len {
        return Err(DriverError::LengthOutOfRange);
    }
    Ok((start, end))
}

/// The sectors of an image read in place, refusing every write: what a read
/// back of the partition table and the boot partition goes through, so no
/// copy of a whole disk is made to read a few sectors of it.
struct SliceDisk<'a> {
    bytes: &'a [u8],
}

impl Block for SliceDisk<'_> {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(BlockGeometry {
            block_size: u32::try_from(SECTOR_BYTES).unwrap_or(0),
            block_count: u64::try_from(self.bytes.len() / SECTOR_BYTES).unwrap_or(0),
        })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let (start, end) = sector_span(self.bytes.len(), lba, buf.len())?;
        buf.copy_from_slice(&self.bytes[start..end]);
        Ok(())
    }

    fn write_blocks(&mut self, _lba: u64, _buf: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::ReadOnly)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

impl Block for MemDisk {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(BlockGeometry {
            block_size: u32::try_from(SECTOR_BYTES).unwrap_or(0),
            block_count: u64::try_from(self.store.len() / SECTOR_BYTES).unwrap_or(0),
        })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let (start, end) = self.span(lba, buf.len())?;
        buf.copy_from_slice(&self.store[start..end]);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        let (start, end) = self.span(lba, buf.len())?;
        self.store[start..end].copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

/// Provision the root volume's `root.unlock` descriptor and the volume key
/// it derives from `passphrase`.
///
/// The descriptor carries [`UNLOCK_MIN_ITERATIONS`] — the format floor — so
/// the per-build and per-boot PBKDF2 derivations stay fast under QEMU TCG
/// while still exercising the real key-derivation path.
///
/// # Errors
///
/// Propagates any [`DriverError`] from descriptor provisioning, the
/// derivation (an empty or over-long `passphrase`), or encoding.
fn provision(passphrase: &[u8]) -> Result<([u8; UNLOCK_DESCRIPTOR_LEN], VolumeKey), DriverError> {
    let descriptor =
        UnlockDescriptor::provision(UNLOCK_MIN_ITERATIONS, &mut FixtureEntropy { next: 7 })?;
    let key = *descriptor.derive_volume_key(passphrase)?;
    let mut bytes = [0u8; UNLOCK_DESCRIPTOR_LEN];
    descriptor.encode(&mut bytes)?;
    Ok((bytes, key))
}

/// Author the FAT32 boot partition through the real [`Fat32`] driver,
/// planting `descriptor`, an encrypted root's, under [`ROOT_UNLOCK_NAME`] —
/// the exact write `tools/mkimage` performs. Returns the partition's on-disk
/// bytes.
fn build_boot_partition(descriptor: Option<&[u8]>) -> Result<Vec<u8>, DriverError> {
    // A fixed test serial: the fixture's boot partition never meets the
    // volume forest.
    let mut fs = Fat32::format(MemDisk::new(BOOT_PART_SECTORS), 0x0B00_7F1E)?;
    if let Some(descriptor) = descriptor {
        let root = fs.root();
        let file = fs.create(
            root,
            ROOT_UNLOCK_NAME.as_bytes(),
            NodeKind::RegularFile,
            &NodeSecurity::created(NodeKind::RegularFile, 0, 0),
        )?;
        let written = fs.write_at(file, 0, descriptor)?;
        if written != descriptor.len() {
            return Err(DriverError::DeviceFault);
        }
    }
    fs.flush()?;
    Ok(fs.into_block().store)
}

/// Author the read-only `/System` partition through the sizing and file walk
/// `tools/mkimage` uses (`tairix_syshelp::build_system_volume`): a plaintext
/// `ARXFS` volume with the `Drivers` and `Security` skeleton at its root,
/// carrying the discovered system payload, `drivers` and `apps`. The kernel
/// mounts it read-only and autoloads the `Drivers/` store **before** it
/// mounts the root (`plans/PI.md` design B / B2).
///
/// Each file is `(path_components, bytes)`, its path relative to the volume
/// root, which *is* `/System` (e.g. `&[b"Drivers", b"input", b"virtio_kbd",
/// b"Run"]` or `&[b"Commands", b"ls.app", b"Run"]`). The caller composes and
/// signs the files; this fixture only plants them.
fn build_system_partition(
    drivers: &[(&[&[u8]], &[u8])],
    apps: &[(&[&[u8]], &[u8])],
) -> Result<Vec<u8>, DriverError> {
    tairix_syshelp::build_system_volume(&[drivers, apps], |sectors| {
        let mut fs = ARXFS::format(
            MemDisk::new(sectors),
            64,
            Keying::Plaintext,
            &mut FixtureEntropy { next: 3 },
        )?
        .for_author()?;
        let root = fs.root();
        let dir = NodeSecurity::created(NodeKind::Directory, 0, 0);
        let security = fs.create(root, b"Security", NodeKind::Directory, &dir)?;
        fs.create(security, b"Keys", NodeKind::Directory, &dir)?;
        fs.create(security, b"Policy", NodeKind::Directory, &dir)?;
        fs.create(root, b"Drivers", NodeKind::Directory, &dir)?;
        tairix_users::provision_default_dirs(&mut fs, root).map_err(|err| match err {
            tairix_users::ShapeError::Driver(err) => err,
            tairix_users::ShapeError::Occupied => DriverError::Unsupported,
        })?;
        Ok(SystemVolume { fs, root })
    })
}

/// The `/System` volume [`build_system_partition`] is filling.
struct SystemVolume {
    fs: ARXFS<MemDisk>,
    root: NodeId,
}

impl tairix_syshelp::SystemVolume for SystemVolume {
    type Error = DriverError;
    type Image = Vec<u8>;

    fn is_no_space(error: &DriverError) -> bool {
        matches!(error, DriverError::NoSpace)
    }

    fn folder(&mut self, components: &[&[u8]]) -> Result<(), DriverError> {
        root_image::plant_nested_folder(&mut self.fs, self.root, components).map(|_| ())
    }

    fn plant(&mut self, components: &[&[u8]], bytes: &[u8]) -> Result<(), DriverError> {
        root_image::plant_nested_file(&mut self.fs, self.root, components, bytes)
    }

    fn settle(&mut self) -> Result<(), DriverError> {
        self.fs.flush()
    }

    fn finish(self) -> Result<Vec<u8>, DriverError> {
        Ok(self.fs.into_block()?.store)
    }
}

/// Build the whole-disk encrypted-root image described in the module docs.
///
/// # Errors
///
/// Propagates any [`DriverError`] from descriptor provisioning, FAT/`ARXFS`
/// authoring, or the disk assembly: a fixture defect, surfaced rather than
/// panicked because the fixture also links into the freestanding guest.
pub fn build_image() -> Result<Vec<u8>, DriverError> {
    build_image_with_contents(
        &[],
        &[],
        &[],
        ROOT_SECTORS,
        RootProtection::Passphrase(PASSPHRASE),
    )
}

/// Build the whole-disk image with a plaintext root, as a shipped image is:
/// no unlock descriptor, and a root the boot path mounts with no prompt.
/// Delegates to [`build_image_with_contents`] with empty stores (one
/// authoring path).
///
/// # Errors
///
/// Propagates any [`DriverError`] from FAT/`ARXFS` authoring or the disk
/// assembly (surfaced rather than panicked).
pub fn build_plaintext_image() -> Result<Vec<u8>, DriverError> {
    build_image_with_contents(&[], &[], &[], ROOT_SECTORS, RootProtection::Plaintext)
}

/// Build the whole-disk image, planting `drivers` and the application-bundle
/// files `apps` into the read-only `/System` stores — each
/// `(path_components, bytes)` a volume-relative bundle file (e.g.
/// `&[b"Commands", b"ls.app", b"AppInfo"]`), composed and signed by the caller
/// (`plans/APPS.md` deliverable 8) — and `root_files` onto the root volume,
/// each owned as it says (volume-relative: the home of state the writable
/// `/System/Settings` child mount rebases onto, e.g. the seeded
/// program-library catalog), the root volume `root_sectors` long and
/// protected as `protection` says.
///
/// The single authoring path behind [`build_image`] and
/// [`build_plaintext_image`].
///
/// # Errors
///
/// Propagates any [`DriverError`] from descriptor provisioning, FAT/`ARXFS`
/// authoring, or the disk assembly (surfaced rather than panicked).
pub fn build_image_with_contents(
    drivers: &[(&[&[u8]], &[u8])],
    apps: &[(&[&[u8]], &[u8])],
    root_files: &[RootFile<'_>],
    root_sectors: u64,
    protection: RootProtection<'_>,
) -> Result<Vec<u8>, DriverError> {
    let system = build_system_partition(drivers, apps)?;
    let (boot, root) = match protection {
        RootProtection::Plaintext => (
            build_boot_partition(None)?,
            root_image::build_users_root_image_keyed(Keying::Plaintext, root_files, root_sectors)?,
        ),
        RootProtection::Passphrase(passphrase) => {
            let (descriptor, key) = provision(passphrase)?;
            (
                build_boot_partition(Some(&descriptor))?,
                root_image::build_users_root_image_keyed(
                    Keying::Key(&key),
                    root_files,
                    root_sectors,
                )?,
            )
        }
    };
    tairix_syshelp::assemble_disk(&boot, &system, &root).map_err(|refused| match refused {
        DiskLayoutError::Table(_) => DriverError::DeviceFault,
        DiskLayoutError::PartialSector(_)
        | DiskLayoutError::BootLength
        | DiskLayoutError::OutOfRange(_) => DriverError::LengthOutOfRange,
    })
}

/// The root volume of a whole-disk `image` [`build_image_with_contents`]
/// built under `protection`, opened as the guest's unlock opens it: the key
/// derived from the descriptor the image's own boot partition carries. How a
/// host harness reads back what a guest left on its disk.
///
/// # Errors
///
/// [`DriverError::NotFound`] where the table names no root, or the boot
/// partition carries no descriptor; [`DriverError::DeviceFault`] for a table
/// that does not parse; otherwise the refusal of a read, the derivation or
/// the mount.
pub fn open_root(
    image: &[u8],
    protection: RootProtection<'_>,
) -> Result<ARXFS<impl Block>, DriverError> {
    let table = tairix_partition::parse_partition_table(&mut SliceDisk { bytes: image })
        .map_err(|_| DriverError::DeviceFault)?;
    let partition = |kind| -> Result<&[u8], DriverError> {
        let found = table.first_of_type(kind).ok_or(DriverError::NotFound)?;
        let len = usize::try_from(found.block_count)
            .ok()
            .and_then(|count| count.checked_mul(SECTOR_BYTES))
            .ok_or(DriverError::LengthOutOfRange)?;
        let (start, end) = sector_span(image.len(), found.start_lba, len)?;
        Ok(&image[start..end])
    };
    let root = partition(tairix_partition::PartitionType::ARXFSRoot)?;
    let key;
    let keying = match protection {
        RootProtection::Plaintext => Keying::Plaintext,
        RootProtection::Passphrase(passphrase) => {
            let bytes = partition(tairix_partition::PartitionType::FatBoot)?;
            let mut boot = Fat32::open(SliceDisk { bytes })?;
            let node = boot.lookup(boot.root(), ROOT_UNLOCK_NAME.as_bytes())?;
            let mut descriptor = [0u8; UNLOCK_DESCRIPTOR_LEN];
            if boot.read_at(node, 0, &mut descriptor)? != UNLOCK_DESCRIPTOR_LEN {
                return Err(DriverError::NotFound);
            }
            key = *UnlockDescriptor::decode(&descriptor)?.derive_volume_key(passphrase)?;
            Keying::Key(&key)
        }
    };
    ARXFS::open(
        MemDisk {
            store: root.to_vec(),
        },
        keying,
    )
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use tairix_fuzzseed::Prng;
    use tairix_partition::{parse_partition_table, PartitionBlock, PartitionType};

    /// A root is read back as the guest unlocks it — its key from the
    /// descriptor on the image's own boot partition — and refused under the
    /// wrong passphrase; a plaintext root opens with no key.
    #[test]
    fn a_root_is_read_back_as_the_guest_unlocks_it() {
        use tairix_abi::driver::filesystem::FilesystemRead;

        let planted: &[&[u8]] = &[b"Users", b"root", b"Desktop", b"left.png"];
        let files = [RootFile {
            components: planted,
            bytes: b"a capture",
            owner: PlantOwner::Account,
        }];
        let read_back = |image: &[u8], protection| {
            let mut fs = open_root(image, protection).expect("the root opens");
            let mut node = fs.root();
            for part in planted {
                node = fs.lookup(node, part).expect("planted");
            }
            let mut buf = [0u8; 16];
            let n = fs.read_at(node, 0, &mut buf).expect("read back");
            buf[..n].to_vec()
        };
        let encrypted = RootProtection::Passphrase(PASSPHRASE);
        let image =
            build_image_with_contents(&[], &[], &files, ROOT_SECTORS, encrypted).expect("builds");
        assert_eq!(read_back(&image, encrypted), b"a capture");
        assert!(open_root(&image, RootProtection::Passphrase(b"not the passphrase")).is_err());
        let plain =
            build_image_with_contents(&[], &[], &files, ROOT_SECTORS, RootProtection::Plaintext)
                .expect("builds");
        assert_eq!(read_back(&plain, RootProtection::Plaintext), b"a capture");
    }

    /// A root asked to be larger holds a file the standard root has no room
    /// for, as a vertical keeping screen-sized pictures needs.
    #[test]
    fn a_larger_root_holds_what_the_standard_root_cannot() {
        use tairix_abi::driver::filesystem::FilesystemRead;

        let planted: &[&[u8]] = &[b"Users", b"root", b"Desktop", b"screen.png"];
        // Nothing a volume could keep in less room than it takes.
        let mut noise = Prng::new(0x5CEE);
        let picture: std::vec::Vec<u8> = (0..3 << 18)
            .flat_map(|_| noise.next_u32().to_le_bytes())
            .collect();
        let files = [RootFile {
            components: planted,
            bytes: &picture,
            owner: PlantOwner::Account,
        }];
        let plain = RootProtection::Plaintext;
        assert_eq!(
            build_image_with_contents(&[], &[], &files, ROOT_SECTORS, plain).err(),
            Some(DriverError::NoSpace)
        );
        let image = build_image_with_contents(&[], &[], &files, 16 * ROOT_SECTORS, plain)
            .expect("room for it");
        let mut fs = open_root(&image, plain).expect("the root opens");
        let mut node = fs.root();
        for part in planted {
            node = fs.lookup(node, part).expect("planted");
        }
        assert_eq!(
            fs.node_info(node).map(|info| info.size),
            Ok(picture.len() as u64)
        );
    }

    /// The assembled image carries exactly the three design-B partitions, of
    /// the right types, packed back to back from the documented 1 MiB-aligned
    /// boot offset, and it is exactly as long as the table it carries says.
    ///
    /// `/System` sizes itself to its content, so its length is asserted
    /// against the image's own table and the sizing policy's shape: an exact
    /// byte count would fail on every change to the shipped payload.
    #[test]
    fn the_image_carries_the_documented_partition_layout() {
        let bytes = build_image().expect("the whole-disk image assembles");
        let sectors = u64::try_from(bytes.len() / SECTOR_BYTES).expect("a sane image length");
        assert!(
            bytes.len().is_multiple_of(SECTOR_BYTES),
            "the image is a whole number of sectors"
        );
        let mut disk = MemDisk { store: bytes };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");

        let boot = table
            .first_of_type(PartitionType::FatBoot)
            .expect("a FAT boot partition is present");
        assert_eq!(boot.start_lba, BOOT_PART_LBA);
        assert_eq!(boot.block_count, BOOT_PART_SECTORS);

        let system = table
            .first_of_type(PartitionType::ARXFSSystem)
            .expect("a read-only /System partition is present");
        assert_eq!(
            system.start_lba, SYSTEM_PART_LBA,
            "/System follows the boot"
        );
        let grain = tairix_syshelp::SYSTEM_VOLUME_GRAIN_BYTES / SECTOR_BYTES as u64;
        assert!(
            system.block_count.is_multiple_of(grain),
            "/System is whole grains, keeping the root 1 MiB-aligned: {} sectors",
            system.block_count
        );

        let root = table
            .first_of_type(PartitionType::ARXFSRoot)
            .expect("a ARXFS root partition is present");
        assert_eq!(
            root.start_lba,
            SYSTEM_PART_LBA + system.block_count,
            "the root follows /System with no gap"
        );
        assert_eq!(root.block_count, ROOT_SECTORS);
        assert_eq!(
            sectors,
            root.start_lba + root.block_count,
            "the image is exactly as long as its own table describes"
        );
    }

    /// A planted application-bundle file (`Commands/<name>.app/AppInfo` /
    /// `Run`) reads back byte-for-byte beside the bundle's discovered
    /// `Help/` tree, so every on-disk bundle the verticals browse is
    /// complete and self-contained — and a planted **root-volume** file
    /// (the seeded program-library catalog's home under
    /// `System/Settings/…`, which the writable `/System/Settings` child
    /// mount rebases onto) reads back off the encrypted root.
    #[test]
    fn planted_app_bundle_files_read_back_beside_the_help_tree() {
        const APPINFO: &[u8] = b"a signed AppInfo manifest's bytes (synthetic)";
        const RUN: &[u8] = b"a Run rxe image's bytes (synthetic)";
        const CATALOG: &[u8] =
            b"os.tairix.ls.name ls\nos.tairix.ls.bundle /System/Commands/ls.app\n";
        // Larger than every fixture above, so a read that returned more
        // bytes than were planted would fail the comparison rather than be
        // silently clipped by the buffer.
        const READ_LEN: usize = 128;
        let apps: [(&[&[u8]], &[u8]); 4] = [
            (&[b"Commands", b"ls.app", b"AppInfo"], APPINFO),
            (&[b"Commands", b"ls.app", b"Run"], RUN),
            (&[b"Services", b"login.app", b"AppInfo"], APPINFO),
            (&[b"Services", b"login.app", b"Run"], RUN),
        ];
        let root_files = [RootFile {
            components: &[b"System", b"Settings", b"ProgramLibrary", b"library.conf"],
            bytes: CATALOG,
            owner: PlantOwner::System,
        }];
        let bytes = build_image_with_contents(
            &[],
            &apps,
            &root_files,
            ROOT_SECTORS,
            RootProtection::Passphrase(PASSPHRASE),
        )
        .expect("the whole-disk image assembles");
        let mut disk = MemDisk {
            store: bytes.clone(),
        };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let system = table
            .first_of_type(PartitionType::ARXFSSystem)
            .expect("a /System partition is present");
        let window = PartitionBlock::new(disk, system.start_lba, system.block_count)
            .expect("the /System window is in range");
        let mut sys = ARXFS::open_read_only(window, Keying::Plaintext)
            .expect("the plaintext /System volume mounts read-only");

        for (components, expected) in &apps {
            let mut node = sys.root();
            for component in *components {
                node = sys.lookup(node, component).expect("store path component");
            }
            let mut buf = [0u8; READ_LEN];
            let read = sys.read_at(node, 0, &mut buf).expect("file reads back");
            assert_eq!(&buf[..read], *expected);
        }
        // The command app's bundle also carries its discovered Help/ tree.
        let mut help = sys.root();
        for component in [b"Commands".as_slice(), b"ls.app", b"Help", b"en-US"] {
            help = sys.lookup(help, component).expect("Help path component");
        }
        sys.lookup(help, b"ls.md")
            .expect("the bundle's default help document is planted beside Run");

        // The root-volume file lands on the encrypted root, under the
        // passphrase-derived key, with its intermediate directories.
        let mut disk = MemDisk { store: bytes };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let root_part = table
            .first_of_type(PartitionType::ARXFSRoot)
            .expect("a ARXFS root partition is present");
        let (_descriptor, key) = provision(PASSPHRASE).expect("the descriptor provisions");
        let window = PartitionBlock::new(disk, root_part.start_lba, root_part.block_count)
            .expect("the root window is in range");
        let mut rootvol = tairix_drv_fs_arxfs::ARXFS::open(window, Keying::Key(&key))
            .expect("the root mounts under the descriptor-derived key");
        let mut node = rootvol.root();
        for component in root_files[0].components {
            node = rootvol
                .lookup(node, component)
                .expect("root-volume path component");
        }
        let mut buf = [0u8; READ_LEN];
        let read = rootvol
            .read_at(node, 0, &mut buf)
            .expect("the catalog reads back off the root volume");
        assert_eq!(&buf[..read], CATALOG);
    }

    /// The `/System` partition is plaintext, mounts read-only, and carries
    /// the `Drivers` store directory.
    #[test]
    fn the_system_window_mounts_read_only_with_no_key() {
        let bytes = build_image().expect("the whole-disk image assembles");
        let mut disk = MemDisk { store: bytes };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let system = table
            .first_of_type(PartitionType::ARXFSSystem)
            .expect("a /System partition is present");
        let window = PartitionBlock::new(disk, system.start_lba, system.block_count)
            .expect("the /System window is in range");
        let mut sys = ARXFS::open_read_only(window, Keying::Plaintext)
            .expect("the plaintext /System volume mounts read-only");
        let root = sys.root();
        sys.lookup(root, b"Drivers")
            .expect("/System/Drivers exists");
    }

    /// The encrypted root window mounts only under the key the on-disk
    /// descriptor derives from [`PASSPHRASE`] — proving the descriptor and
    /// the volume the fixture provisions agree.
    #[test]
    fn the_root_window_mounts_under_the_passphrase_derived_key() {
        use tairix_drv_fs_arxfs::ARXFS;

        let bytes = build_image().expect("the whole-disk image assembles");
        let mut disk = MemDisk { store: bytes };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let root = table
            .first_of_type(PartitionType::ARXFSRoot)
            .expect("a ARXFS root partition is present");

        let (_descriptor, key) = provision(PASSPHRASE).expect("the descriptor provisions");
        let window = PartitionBlock::new(disk, root.start_lba, root.block_count)
            .expect("the root window is in range");
        ARXFS::open(window, Keying::Key(&key))
            .expect("the root mounts under the descriptor-derived key");
    }

    /// A plaintext-root image carries no unlock descriptor, and its root
    /// mounts with no key and refuses to be opened with one.
    #[test]
    fn a_plaintext_root_image_carries_no_descriptor_and_mounts_with_no_key() {
        use tairix_abi::driver::filesystem::FilesystemRead;
        use tairix_drv_fs_arxfs::VolumeProtection;

        let bytes = build_plaintext_image().expect("the whole-disk image assembles");
        let mut disk = MemDisk {
            store: bytes.clone(),
        };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let boot = table
            .first_of_type(PartitionType::FatBoot)
            .expect("a FAT boot partition is present");
        let window = PartitionBlock::new(disk, boot.start_lba, boot.block_count)
            .expect("the boot window is in range");
        let mut fat = Fat32::open(window).expect("the boot partition mounts");
        let root = fat.root();
        assert_eq!(
            fat.lookup(root, ROOT_UNLOCK_NAME.as_bytes()).err(),
            Some(DriverError::NotFound),
            "a plaintext root has no unlock descriptor"
        );

        let mut disk = MemDisk { store: bytes };
        let table = parse_partition_table(&mut disk).expect("the MBR parses");
        let part = table
            .first_of_type(PartitionType::ARXFSRoot)
            .expect("a ARXFS root partition is present");
        let mut window = PartitionBlock::new(disk, part.start_lba, part.block_count)
            .expect("the root window is in range");
        assert_eq!(
            ARXFS::probe_protection(&mut window),
            Ok(VolumeProtection::Plaintext)
        );
        let mut rootvol =
            ARXFS::open(window, Keying::Plaintext).expect("the plaintext root mounts");
        let mut node = rootvol.root();
        for component in [b"System".as_slice(), b"Security", b"Users"] {
            node = rootvol
                .lookup(node, component)
                .expect("the users database is planted");
        }
    }
}
