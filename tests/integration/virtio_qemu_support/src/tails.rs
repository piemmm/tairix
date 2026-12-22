//! The verticals and the device tails their reloaded drivers run, generic
//! over the transport, so every port's verticals run the same device code.

use alloc::vec::Vec;

use tairix_abi::driver::accelerator::{Accelerator, CipherAlgorithm, CipherDirection, CipherJob};
use tairix_abi::driver::block::Block;
use tairix_abi::driver::filesystem::{
    FilesystemRead, FilesystemSecurity, FilesystemWrite, NodeKind, NodeSecurity,
};
use tairix_abi::driver::input::{Input, InputEvent, InputEventKind, POINTER_BUTTON_CODE_BASE};
use tairix_abi::{DriverError, DriverHandle};
use tairix_caps::CapabilitySet;
use tairix_drv_accelerator_virtio_crypto::{
    register as crypto_register, VirtioCrypto, VIRTIO_CRYPTO_DEVICE_ID,
};
use tairix_drv_fs_arxfs::ARXFS;
use tairix_drv_fs_fat32::Fat32;
use tairix_drv_input_virtio_input::register as input_register;
use tairix_drv_storage_virtio_blk::{register as block_register, VirtioBlk, VIRTIO_BLK_DEVICE_ID};
use tairix_itest_port_kernel::{note, SERIAL_SINK};
use tairix_kernel_core::forever;
use tairix_reclaim::FreeMemorySource;
use tairix_virtio::{Transport, VirtioHost};
use tairix_virtio_input::{VirtioInput, VIRTIO_INPUT_DEVICE_ID};

use crate::port::PortTransport;
use crate::scenario::Vertical;

/// A block device: the sector the runner planted at LBA 0 read back, and LBA 1
/// written and read back.
pub const BLOCK: Vertical = Vertical {
    device: VIRTIO_BLK_DEVICE_ID,
    register: block_register,
    tail: block_round_trip::<PortTransport>,
    start: "virtio-blk: scenario start",
};

/// A planted FAT32 volume mounted through the real driver: its file read
/// back, a fresh one written and read back.
pub const FAT32_VOLUME: Vertical = Vertical {
    device: VIRTIO_BLK_DEVICE_ID,
    register: block_register,
    tail: fat32_round_trip::<PortTransport>,
    start: "fat32: scenario start",
};

/// A planted ARXFS volume mounted through the real driver: its file read
/// back, a fresh one written and read back, then both link kinds made and
/// followed through the production filesystem cache.
pub const ARXFS_VOLUME: Vertical = Vertical {
    device: VIRTIO_BLK_DEVICE_ID,
    register: block_register,
    tail: arxfs_round_trip::<PortTransport>,
    start: "arxfs: scenario start",
};

/// The users-root volume read by the kernel's boot-time users-database load,
/// whose database must authenticate the planted account and refuse a wrong
/// password.
pub const USERS_DB: Vertical = Vertical {
    device: VIRTIO_BLK_DEVICE_ID,
    register: block_register,
    tail: users_db_load::<PortTransport>,
    start: "users-db: scenario start",
};

/// A key the runner injects through the monitor, decoded pressed then
/// released.
pub const KEYPRESS: Vertical = Vertical {
    device: VIRTIO_INPUT_DEVICE_ID,
    register: input_register,
    tail: keypress::<PortTransport>,
    start: "virtio-input: scenario start",
};

/// A right button the runner injects through the monitor, decoded as
/// `BTN_RIGHT` pressed then released.
pub const POINTER_BUTTON: Vertical = Vertical {
    device: VIRTIO_INPUT_DEVICE_ID,
    register: input_register,
    tail: pointer_button::<PortTransport>,
    start: "virtio-input: pointer-button scenario start",
};

/// The NIST SP 800-38A AES-128-CBC known answer, encrypted and decrypted on
/// the accelerator.
pub const AES_CBC: Vertical = Vertical {
    device: VIRTIO_CRYPTO_DEVICE_ID,
    register: crypto_register,
    tail: aes_cbc::<PortTransport>,
    start: "virtio-crypto: scenario start",
};

/// A logical sector's bytes.
const SECTOR_LEN: usize = 512;

/// Whether `sector` is the one the runner planted at LBA 0.
fn sector0_matches(sector: &[u8; SECTOR_LEN]) -> bool {
    sector
        .iter()
        .enumerate()
        .all(|(i, b)| *b == tairix_itest_witness::sector0_byte(i))
}

/// What the tail writes to LBA 1: distinct from LBA 0's pattern, so a stale
/// read cannot pass.
fn sector1() -> [u8; SECTOR_LEN] {
    let mut sector = [0; SECTOR_LEN];
    for (i, byte) in sector.iter_mut().enumerate() {
        *byte = i.to_le_bytes()[0] ^ 0xA5;
    }
    sector
}

/// Read the planted LBA 0 back, then write LBA 1 and read it back.
fn block_round_trip<Tr: Transport>(
    transport: Tr,
    host: &dyn VirtioHost,
) -> Result<(), &'static str> {
    let mut blk = VirtioBlk::open(transport, host).map_err(|_| "virtio-blk open")?;
    note("virtio-qemu: virtio-blk online");
    let mut planted = [0u8; SECTOR_LEN];
    blk.read_blocks(0, &mut planted)
        .map_err(|_| "read sector 0")?;
    if !sector0_matches(&planted) {
        return Err("sector 0 pattern mismatch");
    }
    note("virtio-qemu: sector 0 verified");
    let written = sector1();
    blk.write_blocks(1, &written)
        .map_err(|_| "write sector 1")?;
    let mut read = [0u8; SECTOR_LEN];
    blk.read_blocks(1, &mut read)
        .map_err(|_| "read-back sector 1")?;
    if read != written {
        return Err("sector 1 round-trip mismatch");
    }
    note("virtio-qemu: sector 1 round-trip verified");
    Ok(())
}

/// The files a planted volume's tail reads and writes, and its notes on each,
/// from the fixture the runner planted the volume from.
struct Files {
    planted: &'static [u8],
    planted_content: &'static [u8],
    created: &'static [u8],
    created_content: &'static [u8],
    read_note: &'static str,
    written_note: &'static str,
}

/// The planted FAT32 volume's files.
const FAT32_FILES: Files = Files {
    planted: tairix_test_fat32_image::PLANTED_FILE_NAME,
    planted_content: tairix_test_fat32_image::PLANTED_FILE_CONTENT,
    created: tairix_test_fat32_image::NEW_FILE_NAME,
    created_content: tairix_test_fat32_image::NEW_FILE_CONTENT,
    read_note: "virtio-qemu: fat32 planted file verified",
    written_note: "virtio-qemu: fat32 write round-trip verified",
};

/// The planted ARXFS volume's files.
const ARXFS_FILES: Files = Files {
    planted: tairix_test_arxfs_image::PLANTED_FILE_NAME,
    planted_content: tairix_test_arxfs_image::PLANTED_FILE_CONTENT,
    created: tairix_test_arxfs_image::NEW_FILE_NAME,
    created_content: tairix_test_arxfs_image::NEW_FILE_CONTENT,
    read_note: "virtio-qemu: arxfs planted file verified",
    written_note: "virtio-qemu: arxfs write round-trip verified",
};

/// Read the planted file back, then create, write and read back a fresh one.
fn file_round_trip<F: FilesystemRead + FilesystemWrite>(
    fs: &mut F,
    files: &Files,
) -> Result<(), &'static str> {
    let root = fs.root();
    let planted = fs
        .lookup(root, files.planted)
        .map_err(|_| "lookup planted file")?;
    let mut buf = [0u8; 128];
    let read = fs
        .read_at(planted, 0, &mut buf)
        .map_err(|_| "read planted file")?;
    if buf.get(..read) != Some(files.planted_content) {
        return Err("planted file contents mismatch");
    }
    note(files.read_note);
    let file = fs
        .create(
            root,
            files.created,
            NodeKind::RegularFile,
            &NodeSecurity::created(NodeKind::RegularFile, 0, 0),
        )
        .map_err(|_| "create new file")?;
    let written = fs
        .write_at(file, 0, files.created_content)
        .map_err(|_| "write new file")?;
    if written != files.created_content.len() {
        return Err("short write of new file");
    }
    let created = fs
        .lookup(root, files.created)
        .map_err(|_| "lookup new file")?;
    let mut back = [0u8; 128];
    let read = fs
        .read_at(created, 0, &mut back)
        .map_err(|_| "read-back new file")?;
    if back.get(..read) != Some(files.created_content) {
        return Err("new file round-trip mismatch");
    }
    note(files.written_note);
    Ok(())
}

/// Mount the planted FAT32 volume and round-trip its files.
fn fat32_round_trip<Tr: Transport>(
    transport: Tr,
    host: &dyn VirtioHost,
) -> Result<(), &'static str> {
    let blk = VirtioBlk::open(transport, host).map_err(|_| "virtio-blk open")?;
    let mut fs = Fat32::open(blk).map_err(|_| "fat32 mount")?;
    note("virtio-qemu: fat32 volume mounted");
    file_round_trip(&mut fs, &FAT32_FILES)
}

/// Mount the planted ARXFS volume, round-trip its files, and run the link
/// phases over it.
fn arxfs_round_trip<Tr: Transport>(
    transport: Tr,
    host: &dyn VirtioHost,
) -> Result<(), &'static str> {
    use tairix_test_arxfs_image as image;

    let blk = VirtioBlk::open(transport, host).map_err(|_| "virtio-blk open")?;
    let geometry = blk.geometry().map_err(|_| "arxfs geometry")?;
    if geometry.block_count != image::TOTAL_SECTORS
        || usize::try_from(geometry.block_size).ok() != Some(image::SECTOR_BYTES)
    {
        return Err("arxfs device geometry mismatch");
    }
    let mut fs = ARXFS::open(blk, image::FIXTURE_KEYING).map_err(|_| "arxfs mount")?;
    note("virtio-qemu: arxfs volume mounted");
    file_round_trip(&mut fs, &ARXFS_FILES)?;
    link_vfs_round_trip(fs)
}

/// Mount the planted users-root volume, run the kernel's boot-time
/// users-database load against it, and require the database to hold exactly
/// the planted account, authenticate it, and refuse a wrong password.
fn users_db_load<Tr: Transport>(transport: Tr, host: &dyn VirtioHost) -> Result<(), &'static str> {
    use tairix_test_arxfs_image as image;

    let blk = VirtioBlk::open(transport, host).map_err(|_| "virtio-blk open")?;
    let mut fs = ARXFS::open(blk, image::FIXTURE_KEYING).map_err(|_| "users-root mount")?;
    note("virtio-qemu: users-root volume mounted");
    let db = tairix_kernel_core::load_users_db(&mut fs, &SERIAL_SINK)
        .map_err(|_| "users database load")?;
    // Human accounts only: the system identities are compiled into the
    // kernel, never seeded to disk.
    if db.records().len() != 1 {
        return Err("users database record count mismatch");
    }
    note("virtio-qemu: users database loaded");
    let record = db
        .authenticate(
            image::USERS_FIXTURE_USERNAME,
            image::USERS_FIXTURE_PASSWORD.as_bytes(),
        )
        .map_err(|_| "planted account refused")?;
    if record.username() != image::USERS_FIXTURE_USERNAME {
        return Err("authenticated record names the wrong account");
    }
    if db
        .authenticate(image::USERS_FIXTURE_USERNAME, b"wrong password")
        .is_ok()
    {
        return Err("a wrong password must be refused");
    }
    note("virtio-qemu: users database authenticates");
    Ok(())
}

/// Ample free memory, so the cache's pressure gauge sits in its normal band
/// and reclaim never interferes with the link phases.
struct AmpleMemory;

impl FreeMemorySource for AmpleMemory {
    fn free_bytes(&self) -> usize {
        1 << 28
    }

    fn total_bytes(&self) -> usize {
        1 << 30
    }
}

/// The mount point the link phases project the volume at.
const LINK_MOUNT: &str = "/Storage/arx";

/// Make both link kinds on the planted volume through the production
/// filesystem cache, and resolve each with the secured boot reader, on real
/// hardware in a freestanding build: a cache forwarding a link method by
/// omission would answer "no links" on every volume (`plans/SYMLINKS.md`).
fn link_vfs_round_trip<B: Block>(fs: ARXFS<B>) -> Result<(), &'static str> {
    use tairix_abi::driver::filesystem::MountFlags;
    use tairix_kernel_core::fs::{Attachment, CachedFs, Credentials, Metadata, Mode, Path, Vfs};
    use tairix_kernel_sec::{GroupId, UserId};
    use tairix_reclaim::{CacheBudget, MemoryPressure, ReclaimOwner};

    let pressure: &'static MemoryPressure =
        forever(alloc::boxed::Box::new(MemoryPressure::over(&AmpleMemory)));
    let mut cached = CachedFs::new(
        fs,
        CacheBudget::from_backing(1 << 22),
        ReclaimOwner::FilesystemVolume { volume: 1 },
        pressure,
        &SERIAL_SINK,
    )
    .map_err(|_| "the volume's cache")?;

    // The fixture's nodes are owned by uid and gid 0, so that is the
    // principal.
    let owner = UserId(0);
    let group = GroupId(0);
    let vfs = Vfs::with_default_layout(owner, group).map_err(|_| "the default layout")?;
    let caps = CapabilitySet::empty();
    let cred = Credentials {
        uid: owner,
        gid: group,
        supplementary_gids: &[],
        caps: &caps,
    };
    let mount = Path::parse(LINK_MOUNT).map_err(|_| "mount path")?;
    let handle = DriverHandle::from_raw(9).map_err(|_| "driver handle")?;
    vfs.mounts_write()
        .attach_at(
            Attachment::new(handle, None, MountFlags::default()),
            mount,
            Metadata::new(owner, group, Mode::from_bits(0o755)),
        )
        .map_err(|_| "mount the volume")?;
    note("virtio-qemu: link-vfs volume projected");

    let planted = tairix_test_arxfs_image::PLANTED_FILE_NAME;
    symbolic_link_phase(&vfs, &mut cached, &cred, planted)?;
    note("virtio-qemu: symbolic link round-trips through the cache");
    hard_link_phase(&vfs, &mut cached, &cred, planted)?;
    note("virtio-qemu: hard link round-trips through the cache");
    parent_phase(&mut cached)?;
    note("virtio-qemu: a directory's parent climbs through the cache");
    Ok(())
}

/// A path under [`LINK_MOUNT`], parsed through the one caller grammar.
fn under(name: &str) -> Result<tairix_kernel_core::fs::Path, &'static str> {
    tairix_kernel_core::fs::Path::parse(&alloc::format!("{LINK_MOUNT}/{name}")).map_err(|_| "path")
}

/// The bytes of the regular file `name` under [`LINK_MOUNT`] reaches, as the
/// secured boot reader returns them through the cache, a final link
/// followed.
fn read_through<F>(
    vfs: &tairix_kernel_core::fs::Vfs,
    cached: &mut F,
    cred: &tairix_kernel_core::fs::Credentials<'_>,
    name: &str,
) -> Result<Vec<u8>, &'static str>
where
    F: FilesystemRead + FilesystemSecurity,
{
    /// Larger than any file the fixture plants.
    const LARGEST: u64 = 128;
    let mut bytes = Vec::new();
    vfs.read_bounded_via_secured(
        cred,
        &under(name)?,
        cached,
        tairix_abi::fs::FinalLink::Follow,
        LARGEST,
        0,
        usize::MAX,
        &mut bytes,
    )
    .map_err(|_| "read through the secured walk")?;
    Ok(bytes)
}

/// A symbolic link made through the cache stores its target verbatim, and the
/// secured walk follows it to the target's bytes.
fn symbolic_link_phase<F>(
    vfs: &tairix_kernel_core::fs::Vfs,
    cached: &mut F,
    cred: &tairix_kernel_core::fs::Credentials<'_>,
    planted: &[u8],
) -> Result<(), &'static str>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity,
{
    let root = cached.root();
    let record = NodeSecurity::created(NodeKind::Symlink, 0, 0);
    let link = cached
        .create_link(root, b"alias", planted, &record)
        .map_err(|_| "symlink through the cache")?;
    let mut stored = [0u8; 128];
    let len = cached
        .read_link(link, &mut stored)
        .map_err(|_| "readlink through the cache")?;
    if stored.get(..len) != Some(planted) {
        return Err("the stored target did not come back verbatim");
    }
    if read_through(vfs, cached, cred, "alias")? != tairix_test_arxfs_image::PLANTED_FILE_CONTENT {
        return Err("reading through the link reached the wrong bytes");
    }
    Ok(())
}

/// A second name made through the cache reaches the planted node, the
/// format's own name count is carried up through the cache, and the secured
/// walk reads the node's bytes through the new name.
fn hard_link_phase<F>(
    vfs: &tairix_kernel_core::fs::Vfs,
    cached: &mut F,
    cred: &tairix_kernel_core::fs::Credentials<'_>,
    planted: &[u8],
) -> Result<(), &'static str>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity,
{
    let root = cached.root();
    let node = cached
        .lookup(root, planted)
        .map_err(|_| "lookup the planted file")?;
    cached
        .link(root, b"second", node)
        .map_err(|_| "link through the cache")?;
    let second = cached
        .lookup(root, b"second")
        .map_err(|_| "lookup the second name")?;
    if second != node {
        return Err("the two names did not reach one node");
    }
    let info = cached.node_info(node).map_err(|_| "stat the node")?;
    if info.nlink != 2 {
        return Err("the format's own name count was not carried up");
    }
    if read_through(vfs, cached, cred, "second")? != tairix_test_arxfs_image::PLANTED_FILE_CONTENT {
        return Err("the second name reached the wrong bytes");
    }
    Ok(())
}

/// A directory made through the cache names the root as its parent, and the
/// root names itself: the climb a canonical path is spelled by.
fn parent_phase<F>(cached: &mut F) -> Result<(), &'static str>
where
    F: FilesystemRead + FilesystemWrite + FilesystemSecurity,
{
    let root = cached.root();
    let sub = cached
        .create(
            root,
            b"climb",
            NodeKind::Directory,
            &NodeSecurity::created(NodeKind::Directory, 0, 0),
        )
        .map_err(|_| "make a directory through the cache")?;
    if cached.parent(sub).map_err(|_| "parent of the directory")? != root {
        return Err("a directory's parent was not the root");
    }
    if cached.parent(root).map_err(|_| "parent of the root")? != root {
        return Err("the root was not its own parent");
    }
    Ok(())
}

/// Polls one edge may take: the wait itself parks on the event queue's
/// interrupt, so this bounds only frame markers and spurious wakes.
const MAX_INPUT_POLLS: usize = 64;

/// `BTN_RIGHT`, the right button's code. QEMU's HMP `mouse_button` help
/// mislabels its state bits, and a runner trusting it sent the middle button
/// (`0x112`); requiring this code fails closed on that regression.
const POINTER_BUTTON_RIGHT_CODE: u16 = POINTER_BUTTON_CODE_BASE + 1;

/// Poll until a key edge of `value` (1 pressed, 0 released), of `code` where
/// given, is decoded within the budget; frame markers and any other event are
/// skipped.
fn wait_for_edge<Tr: Transport>(
    input: &mut VirtioInput<'_, Tr>,
    code: Option<u16>,
    value: i32,
) -> Result<bool, &'static str> {
    let mut events = [InputEvent {
        kind: InputEventKind::Key,
        reserved0: 0,
        code: 0,
        value: 0,
    }; 1];
    for _ in 0..MAX_INPUT_POLLS {
        let decoded = input.poll(&mut events).map_err(|_| "virtio-input poll")?;
        let [event] = events;
        if decoded >= 1
            && event.kind == InputEventKind::Key
            && event.value == value
            && code.is_none_or(|code| event.code == code)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bring the input device online, announce it, and decode the injected key
/// pressed then released.
fn keypress<Tr: Transport>(transport: Tr, host: &dyn VirtioHost) -> Result<(), &'static str> {
    let mut input = VirtioInput::open(transport, host).map_err(|_| "virtio-input open")?;
    note(tairix_itest_witness::VIRTIO_INPUT_READY);
    if !wait_for_edge(&mut input, None, 1)? {
        return Err("virtio-input: no key press decoded");
    }
    note("virtio-qemu: virtio-input key press decoded");
    if !wait_for_edge(&mut input, None, 0)? {
        return Err("virtio-input: no key release decoded");
    }
    note("virtio-qemu: virtio-input key release decoded");
    Ok(())
}

/// Bring the pointer online, announce it, and decode the injected right
/// button pressed then released.
fn pointer_button<Tr: Transport>(transport: Tr, host: &dyn VirtioHost) -> Result<(), &'static str> {
    let mut input = VirtioInput::open(transport, host).map_err(|_| "virtio-input open")?;
    note(tairix_itest_witness::VIRTIO_INPUT_READY);
    if !wait_for_edge(&mut input, Some(POINTER_BUTTON_RIGHT_CODE), 1)? {
        return Err("virtio-input: no right-button press decoded");
    }
    note("virtio-qemu: virtio-input right-button press decoded");
    if !wait_for_edge(&mut input, Some(POINTER_BUTTON_RIGHT_CODE), 0)? {
        return Err("virtio-input: no right-button release decoded");
    }
    note("virtio-qemu: virtio-input right-button release decoded");
    Ok(())
}

/// The NIST SP 800-38A F.2.1/F.2.2 AES-128-CBC known answer: a published
/// vector, so what the device returns is held to AES-CBC itself rather than
/// to a second implementation.
mod aes_cbc_kat {
    /// `2b7e151628aed2a6abf7158809cf4f3c`.
    pub(super) const KEY: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    /// `000102030405060708090a0b0c0d0e0f`.
    pub(super) const IV: [u8; 16] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    /// The four plain-text blocks, concatenated.
    pub(super) const PLAIN: [u8; 64] = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a, 0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf,
        0x8e, 0x51, 0x30, 0xc8, 0x1c, 0x46, 0xa3, 0x5c, 0xe4, 0x11, 0xe5, 0xfb, 0xc1, 0x19, 0x1a,
        0x0a, 0x52, 0xef, 0xf6, 0x9f, 0x24, 0x45, 0xdf, 0x4f, 0x9b, 0x17, 0xad, 0x2b, 0x41, 0x7b,
        0xe6, 0x6c, 0x37, 0x10,
    ];
    /// The four cipher-text blocks the key and vector must produce.
    pub(super) const CIPHER: [u8; 64] = [
        0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19,
        0x7d, 0x50, 0x86, 0xcb, 0x9b, 0x50, 0x72, 0x19, 0xee, 0x95, 0xdb, 0x11, 0x3a, 0x91, 0x76,
        0x78, 0xb2, 0x73, 0xbe, 0xd6, 0xb8, 0xe3, 0xc1, 0x74, 0x3b, 0x71, 0x16, 0xe6, 0x9e, 0x22,
        0x22, 0x95, 0x16, 0x3f, 0xf1, 0xca, 0xa1, 0x68, 0x1f, 0xac, 0x09, 0x12, 0x0e, 0xca, 0x30,
        0x75, 0x86, 0xe1, 0xa7,
    ];
}

/// Which of the accelerator's honest refusals kept it from coming up.
fn open_refusal(err: DriverError) -> &'static str {
    match err {
        DriverError::Unsupported => {
            "virtio-crypto open: the device is not ready, or offers no cipher this driver implements"
        }
        DriverError::NoSpace | DriverError::LengthOutOfRange => {
            "virtio-crypto open: the DMA pool could not carve the driver's staging"
        }
        DriverError::DeviceFault => {
            "virtio-crypto open: the device advertised no data queue, or a queue failed to program"
        }
        _ => "virtio-crypto open: refused",
    }
}

/// The note the accelerator tail makes once the device is up, so bring-up and
/// arithmetic read apart in the transcript.
const ACCEL_READY_MARKER: &str = "virtio-qemu: virtio-crypto device open";

/// Encrypt the known-answer plain text on the device and require the
/// published cipher text, then decrypt it and require the plain text back: a
/// session bound to the wrong direction still yields bytes one way, so only
/// the round trip catches it.
fn aes_cbc<Tr: Transport>(transport: Tr, host: &dyn VirtioHost) -> Result<(), &'static str> {
    let mut accel = VirtioCrypto::open(transport, host).map_err(open_refusal)?;
    note(ACCEL_READY_MARKER);
    let report = accel.device_report();
    if !report.ciphers.contains(CipherAlgorithm::AesCbc) {
        return Err("virtio-crypto: the device offered no AES-CBC");
    }
    if report.max_job_bytes < aes_cbc_kat::PLAIN.len() as u64 {
        return Err("virtio-crypto: the device's job ceiling is below the vector");
    }
    let mut encrypted = [0u8; aes_cbc_kat::PLAIN.len()];
    accel
        .cipher(CipherJob {
            algorithm: CipherAlgorithm::AesCbc,
            direction: CipherDirection::Encrypt,
            key: &aes_cbc_kat::KEY,
            iv: &aes_cbc_kat::IV,
            input: &aes_cbc_kat::PLAIN,
            output: &mut encrypted,
        })
        .map_err(|_| "virtio-crypto: the encrypt job was refused")?;
    if encrypted != aes_cbc_kat::CIPHER {
        return Err("virtio-crypto: the device did not produce the AES-CBC vector");
    }
    note("virtio-qemu: virtio-crypto encrypt matches the NIST AES-CBC vector");
    let mut plain = [0u8; aes_cbc_kat::CIPHER.len()];
    accel
        .cipher(CipherJob {
            algorithm: CipherAlgorithm::AesCbc,
            direction: CipherDirection::Decrypt,
            key: &aes_cbc_kat::KEY,
            iv: &aes_cbc_kat::IV,
            input: &aes_cbc_kat::CIPHER,
            output: &mut plain,
        })
        .map_err(|_| "virtio-crypto: the decrypt job was refused")?;
    if plain != aes_cbc_kat::PLAIN {
        return Err("virtio-crypto: the decrypt did not return the plain text");
    }
    note("virtio-qemu: virtio-crypto decrypt returns the plain text");
    Ok(())
}
