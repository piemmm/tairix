//! Host tests for the runtime volume attach/detach service.
//!
//! The lifecycle test drives the whole D3b path in-process against the
//! real global boot statics (`LATE_FILESYSTEM`, `VOLUME_FOREST`,
//! `VOLUME_SERVICE`, `LATE_IDENTITY`, `LATE_STORAGE_GID`, the recorded
//! shared-memory facility): a FAT32 image is served over a genuine call
//! endpoint from a task of the test's host boot (the shape a user-space
//! block driver has), attached under the storage-group identity map (D3d), read and
//! written through the production `fs_*` service as a group member —
//! with a non-member's write refused — and detached. It is the **only**
//! test in this crate that touches those statics (the system-mount tests
//! deliberately avoid them), and it runs as one sequential test function
//! so the set-once cells are installed exactly once.
//!
//! Its scenarios extend past that first volume to the surprise-removal,
//! re-insert, sibling-extent, and unknown-medium paths, and to the link
//! round trip over an attached ARXFS volume — the one place both link
//! kinds are driven through the real service and therefore through the
//! production wrapper chain, which every other link test bypasses — and to
//! descriptors held across renames, unlinks, detaches and removals on real
//! formats, which no in-memory driver can stand in for.
//!
//! Every volume is served as on a running system (`plans/FSSERVE.md` FSS5):
//! the attach publishes its volume node, and the harness plays `devmgr` and
//! the format's driver bundle, opening the real driver over the volume's grant
//! and answering the kernel's proxy through `lib/fsserve` from a task of its
//! own until the node leaves the tree. Every thread that waits or wakes is a
//! task of that boot, so a round trip blocks rather than spins.

extern crate std;

use std::boxed::Box;
use std::string::String;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc as StdArc, Condvar, Mutex};
use std::time::Duration;
use std::vec;
use std::vec::Vec;

use tairix_abi::blkio::{
    encode_error_completion, BlkCompletion, BlkDeviceIdentity, BlkMedium, BlkOp, BlkRemovability,
    BlkRemovabilityEvidence, BlkRequest, BlkTransport, BLK_COMPLETION_LEN, BLK_DATA_LEN,
    BLK_DEVICE_IDENTITY_LEN, BLK_REQUEST_LEN,
};
use tairix_abi::driver::block::Block;
use tairix_abi::driver::filesystem::NameMatching;
use tairix_abi::driver::filesystem::{
    FilesystemRead, FilesystemSecurity, FilesystemStats, FilesystemWrite, NodeKind, NodeSecurity,
    Unpinned, VolumeHost as _, VolumeStats,
};
use tairix_abi::fs::{
    OpenFlags, FS_INITIAL_UMASK, FS_NEW_DIR_MODE, FS_NEW_FILE_MODE, FS_OWNER_UNCHANGED,
};
use tairix_abi::fsserve::{FSSERVE_REPLY_MAX, FSSERVE_REQUEST_MAX, FSSERVE_WINDOW_LEN};
use tairix_abi::hwtree::{HwDeviceClass, HwNode, HwResource, HW_NODE_ROOT, HW_NODE_ROOT_ID};
use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::sysinfo::{MountAvailability, MountRecord, RemovedWrites, VolumeClass};
use tairix_abi::time::Time64;
use tairix_abi::volume::{
    DetachMode, ReplayAnswer, VolumeAttachRequest, VolumeDetachRequest, VolumeFsType,
    VolumeReplayRequest,
};
use tairix_abi::{
    CapabilityId, CapabilityQuery, DriverError, DriverHandle, Errno, FileStat, LockRange, ProcId,
    RenameFlags, UnlinkFlags,
};
use tairix_caps::CapabilitySet;
use tairix_drv_fs_adfs::{Adfs, Variant};
use tairix_drv_fs_arxfs::{EntropySource, Keying, ARXFS};
use tairix_drv_fs_ext4::Ext4;
use tairix_drv_fs_fat32::Fat32;
use tairix_drv_fs_iso9660::Iso9660;
use tairix_drv_fs_udf::{FormatOptions, Udf};
use tairix_fsserve::{
    Clock, GrantedVolume, ServedArchive, ServedFilesystem, ServedFormat, ServedHost, Server,
    VolumeAccess, WritebackBudget,
};
use tairix_hash::{HashSeed, SipHash13};
use tairix_kernel_core::devres::{install_shared_mem_facility, SharedChunk, SharedMemFacility};
use tairix_kernel_core::filelock::{self, LockedNode, Request};
use tairix_kernel_core::fs::served::{mint_served_endpoint, LANE_ENDPOINT_DEPTH};
use tairix_kernel_core::fs::{
    Acting, At, Authority, CreateMode, FilesystemService, FinalLink, FrozenAuthority, Grant,
    NodeHandle, OfferingServer, Opened, Principal, ServeChannel, Start,
};
use tairix_kernel_core::fswatch::WatchRegistry;
use tairix_kernel_core::test_boot::{serve_next, HostBoot, StoppableTask};
use tairix_kernel_core::waitq::park_calling_task;
use tairix_kernel_core::{sharedreg, Path, Vfs};
use tairix_kernel_ipc::{CallEndpoint, CallEndpointLimits, EndpointId, ReceivedCall};
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_kernel_sec::{
    GroupId, GroupRecord, IdentityTableBuilder, ProcessId, UserId, UserRecord,
};
use tairix_log::{Event, FieldValue, Level, Sink};
use tairix_reclaim::{FreeMemorySource, MemoryPressure, Unpressured};

use crate::hwtree_store::HwTreeStore;
use crate::root_mount::LATE_IDENTITY;
use crate::served_volume::Granted as _;
use crate::system_mount::{FS_SERVICE, LATE_FILESYSTEM, VOLUME_FOREST};
use crate::test_support::{RamBlock, BLOCK_SIZE};
use crate::volume_policy::LATE_STORAGE_GID;
use crate::volume_service::{RuntimeVolumeService, UnavailableFs, VOLUME_SERVICE};
use tairix_kernel_core::callreg::EndpointVanishObserver as _;
use tairix_kernel_core::VolumeService as _;

/// One audited decision: its event id, its level, the volume it names, its
/// cause, and the counts it carries.
struct Audit {
    id: u32,
    level: Level,
    volume: Option<String>,
    texts: Vec<(String, String)>,
    counts: Vec<(String, u64)>,
}

/// Records every event the service audits, so a scenario can assert what it
/// was told.
struct Recorded(Mutex<Vec<Audit>>);

impl Sink for Recorded {
    fn write_event(&self, event: &Event<'_>) {
        // The recording is the test's, not the kernel's, whose sink allocates
        // nothing: none of its requests is the code under test's to refuse.
        tairix_fuzzseed::meter::refusing_after(usize::MAX, || self.record(event));
    }
}

impl Recorded {
    fn record(&self, event: &Event<'_>) {
        let texts: Vec<(String, String)> = event
            .fields
            .iter()
            .filter_map(|field| match field.value {
                FieldValue::Str(text) => Some((String::from(field.key), String::from(text))),
                _ => None,
            })
            .collect();
        let counts = event
            .fields
            .iter()
            .filter_map(|field| match field.value {
                FieldValue::UnsignedInt(count) => Some((String::from(field.key), count)),
                _ => None,
            })
            .collect();
        let audit = Audit {
            id: event.id.0,
            level: event.level,
            volume: texts
                .iter()
                .find(|(key, _)| key == "volume")
                .map(|(_, text)| text.clone()),
            texts,
            counts,
        };
        self.0.lock().unwrap().push(audit);
    }
}

static SINK: Recorded = Recorded(Mutex::new(Vec::new()));

/// The causes of every `id` event audited for `volume`, in order.
fn audited(id: u32, volume: &str) -> Vec<Option<String>> {
    audited_text(id, volume, "cause")
}

/// The level of every `id` event audited for `volume`, in order.
fn audited_levels(id: u32, volume: &str) -> Vec<Level> {
    SINK.0
        .lock()
        .unwrap()
        .iter()
        .filter(|audit| audit.id == id && audit.volume.as_deref() == Some(volume))
        .map(|audit| audit.level)
        .collect()
}

/// The `key` text of every `id` event audited for `volume`, in order.
fn audited_text(id: u32, volume: &str, key: &str) -> Vec<Option<String>> {
    SINK.0
        .lock()
        .unwrap()
        .iter()
        .filter(|audit| audit.id == id && audit.volume.as_deref() == Some(volume))
        .map(|audit| {
            audit
                .texts
                .iter()
                .find(|(named, _)| named == key)
                .map(|(_, text)| text.clone())
        })
        .collect()
}

/// The `key` count of every `id` event audited for `volume`, in order.
fn audited_count(id: u32, volume: &str, key: &str) -> Vec<Option<u64>> {
    SINK.0
        .lock()
        .unwrap()
        .iter()
        .filter(|audit| audit.id == id && audit.volume.as_deref() == Some(volume))
        .map(|audit| {
            audit
                .counts
                .iter()
                .find(|(named, _)| named == key)
                .map(|&(_, count)| count)
        })
        .collect()
}

/// The service's own event ids, as the volume manager and an operator read
/// them back.
const ATTACH_REFUSED: u32 = 4173;
const DETACHED: u32 = 4174;
const DETACH_REFUSED: u32 = 4175;
const EJECTED_AT_SEAT: u32 = 4213;
const SURPRISE_REMOVED_CLEAN: u32 = 4176;
const SURPRISE_REMOVED_LOST: u32 = 4178;
const FORCE_UNMOUNTED: u32 = 4179;
const ATTACHED_READ_ONLY: u32 = 4180;
const NAME_TAKEN: u32 = 4181;
const SERVE_RESUMED: u32 = 4193;
const SERVE_REFUSED: u32 = 4194;
const SERVER_LOST: u32 = 4195;
const VOLUME_RETITLED: u32 = 4220;
const VOLUME_RETITLE_REFUSED: u32 = 4221;
const REINSERT_UNCONFIRMED: u32 = 4237;
const REPLAY_ANSWERED: u32 = 4238;
const REPLAY_REFUSED: u32 = 4239;

/// What a fixture device states as its identity where its scenario has its
/// medium proven by it, and what another device states.
const UNIT: Option<BlkDeviceIdentity> = BlkDeviceIdentity::new([0x17; BLK_DEVICE_IDENTITY_LEN]);
const OTHER_UNIT: Option<BlkDeviceIdentity> =
    BlkDeviceIdentity::new([0x71; BLK_DEVICE_IDENTITY_LEN]);

/// The address-space registry endpoint teardown revokes per-endpoint
/// grants against.
///
/// Destroying an endpoint and withdrawing the authority naming its id are
/// one step, so the teardown takes the registry that holds those grants.
/// These scenarios drive the block service directly rather than through a
/// granted task, so it stays empty and nothing is revoked; it exists so the
/// scenarios exercise the production teardown, not a variant of it.
static ASPACES: tairix_sync::RwLock<tairix_kernel_core::aspace::AddressSpaceRegistry> =
    tairix_sync::RwLock::new(tairix_kernel_core::aspace::AddressSpaceRegistry::new());

/// A fixed, ample memory source for the pressure gauge.
struct AmpleSource;
impl FreeMemorySource for AmpleSource {
    fn free_bytes(&self) -> usize {
        1 << 30
    }
    fn total_bytes(&self) -> usize {
        1 << 30
    }
}
static AMPLE: AmpleSource = AmpleSource;

/// A caller that holds no capability: the per-inode records on the test
/// volume gate nothing, so the secured read needs none.
struct NoCaps;
impl CapabilityQuery for NoCaps {
    fn holds(&self, _cap: CapabilityId) -> bool {
        false
    }
}

/// The storage group's gid on this test system, and the two ordinary
/// principals the identity-map assertions run as: a member of the group
/// and a non-member.
const STORAGE_GID: u32 = 100;
const MEMBER_UID: u32 = 1000;
const OUTSIDER_UID: u32 = 2000;

/// A principal whose primary group is the one owning the ext ACL fixture's
/// `/f`, so the ACL, not the mode's group triad, decides its access.
const GROUP_PEER_UID: u32 = 3000;
const FIXTURE_GID: u32 = 1000;

/// A caller holding only `CAP_FS_MOUNT`, the authority over any volume.
struct MountAuthority;
impl CapabilityQuery for MountAuthority {
    fn holds(&self, cap: CapabilityId) -> bool {
        cap == CapabilityId::FS_MOUNT
    }
}

/// The system principal holding the mount authority, as the volume manager
/// and `unmount` ask.
fn admin() -> Principal<'static> {
    Principal {
        uid: 0,
        gid: 0,
        caps: &MountAuthority,
        at_seat: false,
    }
}

/// `uid`, in its primary group `gid`, holding nothing.
fn plain(uid: u32, gid: u32) -> Principal<'static> {
    Principal {
        uid,
        gid,
        caps: &NoCaps,
        at_seat: false,
    }
}

/// A caller holding only `CAP_FS_CHOWN`, the authority an owner reassignment
/// needs.
struct Chown;
impl CapabilityQuery for Chown {
    fn holds(&self, cap: CapabilityId) -> bool {
        cap == CapabilityId::FS_CHOWN
    }
}

/// A descriptor of what an open through the production service pinned,
/// acting as its opener; dropped, it lets the pin go as a close does.
struct Descriptor {
    handle: Option<NodeHandle>,
    uid: u32,
    granted: bool,
}

/// What a creator that names no mode asks of a new file under the initial
/// umask, when `flags` may create: born `0o644`.
fn creating(flags: OpenFlags) -> CreateMode {
    if flags.contains(OpenFlags::CREATE) {
        CreateMode::new(FS_NEW_FILE_MODE, FS_INITIAL_UMASK)
            .expect("a creator's default is in range")
    } else {
        CreateMode::NONE
    }
}

/// `path`, an absolute one, as the filesystem service takes it.
fn root(path: &str) -> At<'_> {
    At {
        start: Start::Root,
        path,
    }
}

/// What a creator that names no mode asks of a new directory under the
/// initial umask: born `0o755`.
fn new_dir() -> CreateMode {
    CreateMode::new(FS_NEW_DIR_MODE, FS_INITIAL_UMASK).expect("a creator's default is in range")
}

impl Descriptor {
    /// The opener's own descriptor of `path`, opened as `uid` under `flags`.
    fn open(uid: u32, path: &str, flags: OpenFlags) -> Result<Self, Errno> {
        match FS_SERVICE.open(uid, &NoCaps, root(path), flags, creating(flags))? {
            Opened::Node {
                node,
                projection,
                opened_as,
                at_floor,
                ..
            } => Ok(Self {
                handle: Some(NodeHandle {
                    node,
                    projection,
                    authority: Authority::Holder,
                    opened_as,
                    at_floor,
                }),
                uid,
                granted: false,
            }),
            Opened::Catalog(_) => Err(Errno::IsADirectory),
        }
    }

    /// What an `fd_grant` of this descriptor hands on: the same node, under
    /// its opener's identity frozen with a grant.
    fn granted(&self) -> Self {
        let authority = Authority::Frozen(FrozenAuthority {
            uid: self.uid,
            caps: CapabilitySet::empty(),
            grant: Some(Grant {
                write_ceiling: None,
                subtree: None,
            }),
        });
        Self {
            handle: Some(NodeHandle {
                authority,
                ..self.handle().clone()
            }),
            uid: self.uid,
            granted: true,
        }
    }

    fn handle(&self) -> &NodeHandle {
        self.handle.as_ref().expect("held until dropped")
    }

    fn acting(&self) -> Acting<'static> {
        Acting {
            uid: self.uid,
            caps: &NoCaps,
            granted: self.granted,
        }
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        FS_SERVICE.read_node(self.handle(), &self.acting(), offset, buf)
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        FS_SERVICE.write_node(self.handle(), &self.acting(), offset, false, data)
    }

    fn stat(&self) -> Result<FileStat, Errno> {
        FS_SERVICE.stat_node(self.handle(), &self.acting())
    }

    /// The key a lock taken through this descriptor is filed under.
    fn key(&self) -> LockedNode {
        LockedNode::of(&self.handle().node)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let volume = StdArc::clone(handle.node.volume());
            drop(handle);
            FS_SERVICE.reap(&volume);
        }
    }
}

/// Read `path` at `offset` as `uid` through a descriptor of its own.
fn read_as(uid: u32, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
    Descriptor::open(uid, path, OpenFlags::READ)?.read(offset, buf)
}

/// Write `data` to `path` at `offset` as `uid` through a descriptor of its
/// own.
fn write_as(uid: u32, path: &str, offset: u64, data: &[u8]) -> Result<usize, Errno> {
    Descriptor::open(uid, path, OpenFlags::WRITE)?.write(offset, data)
}

/// Open `path` as `uid` under `flags` and close it again: what an open alone
/// does.
fn open_as(uid: u32, path: &str, flags: OpenFlags) -> Result<(), Errno> {
    Descriptor::open(uid, path, flags).map(drop)
}

/// 64 MiB — comfortably past the FAT32 minimum cluster count.
const SECTORS_64MIB: u64 = (64 << 20) / 512;

/// Backing size for the ARXFS fixture volume: large enough for the
/// format's metadata plus a handful of nodes, small enough that serving it
/// block by block over the call endpoint stays quick.
const SECTORS_8MIB: u64 = (8 << 20) / 512;

/// Inode count the ARXFS fixture volume is formatted with.
const ARXFS_INODES: u32 = 64;

/// Where the one block-service window's frames are numbered, and where the
/// served filesystem windows' are numbered from.
const BLOCK_WINDOW_PHYS: u64 = 0x4000_0000;
const SERVED_WINDOW_PHYS: u64 = 0x1_0000_0000;

/// The pages a served filesystem's data window spans.
const SERVED_WINDOW_PAGES: u64 = (FSSERVE_WINDOW_LEN / PAGE_SIZE) as u64;

/// The pages a block service's data window spans.
const BLOCK_WINDOW_PAGES: u64 = (BLK_DATA_LEN / PAGE_SIZE) as u64;

/// Where the facility double maps a region for its owner: here plus the
/// region's first frame.
const MAPPING_BASE: u64 = 0x9000_0000;

/// A leaked test window, carried with its provenance to the thread that
/// serves it rather than as an address an interpreter cannot follow.
#[derive(Clone, Copy)]
struct Window(*mut u8);

// SAFETY: every window is leaked process-lifetime memory, and the
// request/reply protocol gives one side at a time the turn.
unsafe impl Send for Window {}

impl Window {
    fn ptr(self) -> *mut u8 {
        self.0
    }
}

/// The shared-memory facility double behind the kernel's windows: every
/// block-service region resolves to the one leaked `BLK_DATA_LEN` window the
/// scenarios' block servers write through, and each served filesystem's
/// window to a buffer of its own. A region comes in several chunks, as a
/// fragmented allocator hands it out, at frames that never abut.
struct TestFacility {
    window: *mut u8,
    /// Every chunk handed out, with where the kernel reaches it.
    chunks: Mutex<Vec<(SharedChunk, Window)>>,
    next_served: AtomicU64,
    /// The heap requests each driver's serve is granted before the rest are
    /// refused, as a heap running out partway does; `usize::MAX` refuses none.
    serve_grants: AtomicUsize,
    /// The heap requests the last serve granted them all made.
    serve_requests: AtomicUsize,
}
// SAFETY: the windows are leaked process-lifetime memory; the facility only
// hands their raw pointers out and frees nothing.
unsafe impl Sync for TestFacility {}

impl TestFacility {
    /// The window of the region mapped at `va`, as its driver reaches it.
    fn mapped(&self, va: u64) -> Window {
        let first = va - MAPPING_BASE;
        self.chunks
            .lock()
            .unwrap()
            .iter()
            .find(|(chunk, _)| chunk.phys_base == first)
            .map(|&(_, at)| at)
            .expect("a region this facility mapped")
    }
}

/// The chunks a fragmented allocator hands `pages` out in: each the largest
/// power of two short of what is left, the last page alone.
fn fragments(pages: u64) -> impl Iterator<Item = u64> {
    let mut left = pages;
    core::iter::from_fn(move || {
        let take = match left {
            0 => return None,
            1 => 1,
            _ => 1 << (left - 1).ilog2(),
        };
        left -= take;
        Some(take)
    })
}

impl SharedMemFacility for TestFacility {
    fn alloc_region(&self, pages: u64) -> Result<Vec<SharedChunk>, Errno> {
        let (first, buffer) = match pages {
            SERVED_WINDOW_PAGES => {
                let window: &'static mut [u8] =
                    tairix_kernel_core::forever(vec![0u8; FSSERVE_WINDOW_LEN].into_boxed_slice());
                // Two windows apart, as each window's frames are spread twice
                // as wide as its bytes.
                let first = SERVED_WINDOW_PHYS
                    + self.next_served.fetch_add(1, Ordering::Relaxed)
                        * 2
                        * FSSERVE_WINDOW_LEN as u64;
                (first, window.as_mut_ptr())
            }
            BLOCK_WINDOW_PAGES => (BLOCK_WINDOW_PHYS, self.window),
            _ => return Err(Errno::OutOfMemory),
        };
        let mut known = self.chunks.lock().unwrap();
        let mut chunks = Vec::new();
        let mut offset = 0;
        for pages in fragments(pages) {
            let chunk = SharedChunk {
                phys_base: first + 2 * offset * PAGE_SIZE as u64,
                order: pages.trailing_zeros(),
                pages,
            };
            // Every block region is the one window, already known after the
            // first.
            if !known.iter().any(|(held, _)| *held == chunk) {
                let at = buffer.wrapping_add(usize::try_from(offset).unwrap() * PAGE_SIZE);
                known.push((chunk, Window(at)));
            }
            chunks.push(chunk);
            offset += pages;
        }
        Ok(chunks)
    }
    fn map_region(
        &self,
        chunks: &[SharedChunk],
        _memory: tairix_kernel_mem::SharedMemory,
    ) -> Result<u64, Errno> {
        Ok(MAPPING_BASE + chunks[0].phys_base)
    }
    fn unmap_region(&self, _base: u64, _len: usize) -> Result<(), Errno> {
        Ok(())
    }
    fn free_region(&self, _chunks: &[SharedChunk], _memory: tairix_kernel_mem::SharedMemory) {}
    fn kernel_window(&self, chunk: &SharedChunk) -> Option<core::ptr::NonNull<u8>> {
        // Only a chunk handed out, whole, is one the kernel reaches.
        self.chunks
            .lock()
            .unwrap()
            .iter()
            .find(|(held, _)| held == chunk)
            .and_then(|&(_, at)| core::ptr::NonNull::new(at.ptr()))
    }
}

/// The served device: image bytes, the storage medium its geometry reply
/// declares, a flush counter, and a count of the geometry queries served.
///
/// The geometry count is how many times a consumer *connected* to this
/// device: connecting is the only thing that asks for the geometry, so the
/// count is the observable form of "how many block clients exist for this
/// one device" — the fact every volume on a disk must share one
/// (`plans/FIX-IO.md`).
struct ServedDevice {
    block: RamBlock,
    medium: Option<BlkMedium>,
    flushes: usize,
    geometries: usize,
    /// The block whose write the stick is pulled straight after, if any.
    pull_after: Option<u64>,
    pulled: bool,
    /// Taken by the first request: the server says it has the request, then
    /// answers nothing until the gate opens — a device that stops answering.
    hold_first: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    /// The publication the device's medium is served under: a request made
    /// for another is refused stale, as a medium-changing driver's is.
    binding: u64,
    /// What the device states tells it from every other of its kind.
    identity: Option<BlkDeviceIdentity>,
    /// Whether its geometry reply declares it write-protected.
    write_protected: bool,
}

impl ServedDevice {
    /// A device whose geometry reply declares the medium its block backing
    /// reports, stating no identity.
    fn new(block: RamBlock) -> Self {
        Self {
            medium: block.medium(),
            block,
            flushes: 0,
            geometries: 0,
            pull_after: None,
            pulled: false,
            hold_first: None,
            binding: 0,
            identity: None,
            write_protected: false,
        }
    }

    /// A device whose geometry reply declares it write-protected, as a
    /// pressed disc's drive does.
    fn write_protected(block: RamBlock) -> Self {
        Self {
            write_protected: true,
            ..Self::new(block)
        }
    }

    /// A device pulled the moment a write covering `lba` lands: that write
    /// is kept, and every request after it fails as a removed stick's does.
    fn pulled_after(block: RamBlock, lba: u64) -> Self {
        Self {
            pull_after: Some(lba),
            ..Self::new(block)
        }
    }

    /// A device whose geometry reply carries a medium word this ABI does not
    /// define — a driver naming a medium the client cannot recognise.
    fn unclassified(block: RamBlock) -> Self {
        Self {
            medium: None,
            ..Self::new(block)
        }
    }
}

/// The completion `device` answers `call` with, written to `reply`, moving
/// data through `window`: its length.
fn answer_block(
    device: &Mutex<ServedDevice>,
    window: *mut u8,
    call: &ReceivedCall,
    reply: &mut [u8],
) -> usize {
    let held = device.lock().unwrap().hold_first.take();
    if let Some((received, gate)) = held {
        received.send(()).unwrap();
        gate.recv().unwrap();
    }
    match BlkRequest::decode(&call.request) {
        Err(err) => encode_error_completion(reply, err).unwrap(),
        Ok(_) if device.lock().unwrap().pulled => {
            encode_error_completion(reply, Errno::DeviceOffline).unwrap()
        }
        Ok(request)
            if request.op != BlkOp::Geometry
                && request.binding != device.lock().unwrap().binding =>
        {
            encode_error_completion(reply, Errno::Stale).unwrap()
        }
        Ok(request) => {
            let mut device = device.lock().unwrap();
            let bytes = request.blocks as usize * BLOCK_SIZE;
            match request.op {
                BlkOp::Geometry => {
                    device.geometries += 1;
                    let geometry = device.block.geometry().unwrap();
                    BlkCompletion {
                        block_size: geometry.block_size,
                        block_count: geometry.block_count,
                        flags: if device.write_protected {
                            tairix_abi::blkio::BLK_FLAG_READ_ONLY
                        } else {
                            0
                        },
                        medium: device.medium,
                        disc_layout: None,
                        name: device.block.device_name(),
                        binding: device.binding,
                    }
                    .encode(reply)
                    .unwrap()
                }
                BlkOp::Read => {
                    let mut buf = vec![0u8; bytes];
                    match device.block.read_blocks(request.lba, &mut buf) {
                        // SAFETY: test window of BLK_DATA_LEN bytes,
                        // protocol-alternated access, bytes bounded
                        // by the serving contract.
                        Ok(()) => unsafe {
                            core::ptr::copy_nonoverlapping(buf.as_ptr(), window, bytes);
                            BlkCompletion::default().encode(reply).unwrap()
                        },
                        Err(err) => encode_error_completion(reply, err.as_errno()).unwrap(),
                    }
                }
                BlkOp::Write => {
                    let mut buf = vec![0u8; bytes];
                    // SAFETY: as for the read arm.
                    unsafe {
                        core::ptr::copy_nonoverlapping(window, buf.as_mut_ptr(), bytes);
                    }
                    match device.block.write_blocks(request.lba, &buf) {
                        Ok(()) => {
                            let end = request.lba + u64::from(request.blocks);
                            device.pulled = device
                                .pull_after
                                .is_some_and(|lba| (request.lba..end).contains(&lba));
                            BlkCompletion::default().encode(reply).unwrap()
                        }
                        Err(err) => encode_error_completion(reply, err.as_errno()).unwrap(),
                    }
                }
                BlkOp::Flush => {
                    device.flushes += 1;
                    BlkCompletion::default().encode(reply).unwrap()
                }
                BlkOp::Identity => {
                    let stated = BlkDeviceIdentity::encode(device.identity);
                    // SAFETY: as for the read arm.
                    unsafe {
                        core::ptr::copy_nonoverlapping(stated.as_ptr(), window, stated.len());
                    }
                    BlkCompletion::default().encode(reply).unwrap()
                }
            }
        }
    }
}

/// Serve blkio requests over `endpoint` against `device`, moving data
/// through `window`, from a task of the calling thread's boot until it is
/// stopped.
fn serve(
    endpoint: StdArc<CallEndpoint>,
    window: Window,
    device: StdArc<Mutex<ServedDevice>>,
) -> StoppableTask {
    tairix_kernel_core::test_boot::serve(endpoint, &SINK, move |call, reply| {
        answer_block(&device, window.ptr(), call, reply)
    })
}

/// Build, register, and return the per-LUN block-service endpoint, owned
/// by the task `owner` (the serving driver's identity — the one the
/// endpoint-teardown path matches on unplug).
fn register_endpoint(id: u64, owner: u64) -> StdArc<CallEndpoint> {
    let creator = TaskCapabilities::derive(
        ProcessId(owner),
        UserId(0),
        CapabilitySet::empty(),
        CapabilitySet::empty(),
        &SINK,
    )
    .expect("derived");
    let endpoint = StdArc::new(
        CallEndpoint::create(
            EndpointId(id),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: u32::try_from(BLK_REQUEST_LEN).unwrap(),
                max_reply: u32::try_from(BLK_COMPLETION_LEN).unwrap(),
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &SINK,
        )
        .expect("endpoint"),
    );
    tairix_kernel_core::callreg::register(StdArc::clone(&endpoint), &SINK)
        .expect("register endpoint");
    endpoint
}

/// The hardware tree the service publishes its volume nodes into, and the
/// block-service node every scenario's volume manager runs for.
static TREE: HwTreeStore = HwTreeStore::new();
const PUBLISHER: u32 = 2;

/// A port a device can be pulled from, and the block-service node of the
/// stick on it.
const REMOVABLE_PORT: u32 = 3;
const ON_REMOVABLE_PORT: u32 = 4;

/// Whether the drivers started from now on defer their commits, as a driver
/// with a monotonic clock does, rather than publishing every operation.
static DEFER: AtomicBool = AtomicBool::new(false);

/// Run `f` with each driver `facility` serves granted only `grants` heap
/// requests.
fn with_serve_grants<T>(facility: &TestFacility, grants: usize, f: impl FnOnce() -> T) -> T {
    facility.serve_grants.store(grants, Ordering::Relaxed);
    let out = f();
    facility.serve_grants.store(usize::MAX, Ordering::Relaxed);
    out
}

/// Each volume node a test driver serves, and the process that driver runs
/// as.
static DRIVEN: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// The served volume each test driver was started for, in turn.
static STARTED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// The process numbers test drivers run as.
static NEXT_DRIVER: AtomicU64 = AtomicU64::new(0x7D_0000);

/// The host each test driver reports its held writes through, by the node it
/// serves.
static HOSTS: Mutex<Vec<(u32, &'static ServedHost<DriverClock>)>> = Mutex::new(Vec::new());

/// Have the driver serving `node` tell the kernel, from its next reply on,
/// that it holds writes it has not published, as one deferring its commits
/// does.
fn hold_unpublished(node: u32) {
    let host = HOSTS
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(served, _)| *served == node)
        .map(|&(_, host)| host)
        .expect("a driver serves the node");
    host.writeback_due(DriverHandle::from_raw(1).expect("a handle"), Some(u64::MAX));
}

/// A test driver's clock: frozen when it defers, so a commit it holds falls
/// due only when a scenario says, and absent otherwise.
struct DriverClock {
    defer: bool,
}

impl Clock for DriverClock {
    fn now_ns(&self) -> Option<u64> {
        self.defer.then_some(1)
    }

    fn wall_time(&self) -> Option<Time64> {
        None
    }
}

/// The kernel's operations on one served volume, as its driver's syscalls
/// reach them past the grant check.
struct ServiceAccess(u64);

impl VolumeAccess for ServiceAccess {
    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), Errno> {
        let len = buf.len();
        VOLUME_SERVICE.read(self.0, lba, len, &mut |offset, chunk| {
            buf[offset..offset + chunk.len()].copy_from_slice(chunk);
            Ok(())
        })
    }

    fn write(&self, lba: u64, buf: &[u8]) -> Result<(), Errno> {
        VOLUME_SERVICE.write(self.0, lba, buf.len(), &mut |offset, chunk| {
            let len = chunk.len();
            chunk.copy_from_slice(&buf[offset..offset + len]);
            Ok(())
        })
    }

    fn ctl(
        &self,
        ctl: &tairix_abi::volume::VolumeCtl,
    ) -> Result<Option<tairix_abi::volume::VolumeInfo>, Errno> {
        VOLUME_SERVICE.ctl(self.0, ctl)
    }

    fn region_read(&self, region: u8, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let len = buf.len();
        VOLUME_SERVICE.archive_read(self.0, region, offset, len, &mut |at, chunk| {
            buf[at..at + chunk.len()].copy_from_slice(chunk);
            Ok(())
        })
    }

    fn region_write(&self, region: u8, offset: u64, buf: &[u8]) -> Result<(), Errno> {
        VOLUME_SERVICE.archive_write(self.0, region, offset, buf.len(), &mut |at, chunk| {
            let len = chunk.len();
            chunk.copy_from_slice(&buf[at..at + len]);
            Ok(())
        })
    }
}

/// Attach `request` as the volume manager does, then serve each volume node
/// the attach published as `devmgr` and the format's driver would.
fn attach_served(
    facility: &'static TestFacility,
    request: &VolumeAttachRequest<'_>,
) -> Result<(), Errno> {
    let attached = VOLUME_SERVICE.attach(request, Some(PUBLISHER));
    serve_published(facility, PUBLISHER);
    attached
}

/// Each volume node under `parent` no driver serves yet: its id, the served
/// volume its grant names, and the format its key binds.
fn undriven_volume_nodes(parent: u32) -> Vec<(u32, u64, VolumeFsType)> {
    let mut found = Vec::new();
    TREE.for_each_node(&mut |node| {
        if node.parent() != parent {
            return;
        }
        let Some(volume) = node.resources().iter().find_map(HwResource::volume_id) else {
            return;
        };
        let fstype = VolumeFsType::ALL
            .into_iter()
            .find(|fstype| {
                node.match_keys()
                    .iter()
                    .any(|key| key.compatible_bytes() == fstype.served_compatible())
            })
            .expect("a volume node names its format");
        found.push((node.id(), volume, fstype));
    });
    let driven = DRIVEN.lock().unwrap();
    found.retain(|(node, ..)| driven.iter().all(|(served, _)| served != node));
    found
}

/// Wait as the calling boot task on the hardware tree's changes, as `devmgr`
/// waits, until `look` finds what it waits for: asked at once and after each
/// change.
fn on_tree_changes<T>(mut look: impl FnMut() -> Option<T>) -> T {
    let task = HostBoot::current().task();
    tairix_kernel_core::HW_TREE_WAITQ
        .register(task, tairix_kernel_core::NO_DEADLINE)
        .expect("filed");
    let found = loop {
        if let Some(found) = look() {
            break found;
        }
        assert!(park_calling_task(), "a boot's task parks");
    };
    tairix_kernel_core::HW_TREE_WAITQ.deregister(task);
    found
}

/// Start a driver for every volume node under `publisher` none serves, each
/// having served or refused its volume before this returns.
fn serve_published(facility: &'static TestFacility, publisher: u32) {
    for (node, volume, fstype) in undriven_volume_nodes(publisher) {
        start_driver(facility, node, volume, fstype);
    }
}

/// Start the driver of `fstype` for volume node `node`, as `devmgr` loads its
/// bundle, and wait until it has served or refused volume `volume`.
fn start_driver(facility: &'static TestFacility, node: u32, volume: u64, fstype: VolumeFsType) {
    let owner = NEXT_DRIVER.fetch_add(1, Ordering::Relaxed);
    DRIVEN.lock().unwrap().push((node, owner));
    STARTED.lock().unwrap().push(volume);
    let defer = DEFER.load(Ordering::Relaxed);
    let (offered, outcome) = mpsc::channel();
    let driver = Driver {
        facility,
        node,
        volume,
        owner,
        defer,
    };
    match fstype {
        VolumeFsType::ARXFS => driver.start::<tairix_drv_fs_arxfs::Served>(offered),
        VolumeFsType::Ext4 => driver.start::<tairix_drv_fs_ext4::Served>(offered),
        VolumeFsType::Fat32 => driver.start::<tairix_drv_fs_fat32::Served>(offered),
        VolumeFsType::Iso9660 => driver.start::<tairix_drv_fs_iso9660::Served>(offered),
        VolumeFsType::Udf => driver.start::<tairix_drv_fs_udf::Served>(offered),
        VolumeFsType::Adfs => driver.start::<tairix_drv_fs_adfs::Served>(offered),
        VolumeFsType::Affs => driver.start::<tairix_drv_fs_affs::Served>(offered),
        VolumeFsType::Zip
        | VolumeFsType::Tar
        | VolumeFsType::Gzip
        | VolumeFsType::Bzip2
        | VolumeFsType::Spark
        | VolumeFsType::ArcFs
        | VolumeFsType::Rar
        | VolumeFsType::Dfs
        | VolumeFsType::Squash => driver.start_archive::<tairix_drv_fs_archive::Served>(offered),
    }
    // Every path of the driver's start sends, and a driver that dies first
    // drops the sender, so this waits on completion rather than the clock.
    outcome
        .recv()
        .expect("the driver serves or refuses its volume");
}

/// The process a scenario's driver for `node` runs as.
fn driver_of(node: u32) -> u64 {
    DRIVEN
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(served, _)| *served == node)
        .map(|&(_, owner)| owner)
        .expect("a driver serves the node")
}

/// One served driver, as its bundle runs.
#[derive(Clone, Copy)]
struct Driver {
    facility: &'static TestFacility,
    node: u32,
    volume: u64,
    owner: u64,
    defer: bool,
}

/// How a served driver opens the volume its grant names.
type Open<S> = fn(
    GrantedVolume<ServiceAccess>,
    bool,
    WritebackBudget,
    &'static (dyn tairix_fsserve::Sink + Sync),
) -> Result<tairix_fsserve::Opened<S>, DriverError>;

impl Driver {
    fn start<F: ServedFormat + 'static>(self, offered: mpsc::Sender<()>) {
        let open: Open<F::Fs<GrantedVolume<ServiceAccess>>> = F::open;
        drop(HostBoot::current().spawn(move || self.run(&offered, open)));
    }

    fn start_archive<F: ServedArchive + 'static>(self, offered: mpsc::Sender<()>) {
        let open: Open<F::Fs<ServiceAccess>> = F::open;
        drop(HostBoot::current().spawn(move || self.run(&offered, open)));
    }

    /// Open the volume over its grant, offer it, and answer the kernel until
    /// the node leaves the tree — when `devmgr` unloads the driver — or its
    /// endpoint goes; the driver's process then ends, taking its endpoint.
    fn run<S: ServedFilesystem>(self, offered: &mpsc::Sender<()>, open: Open<S>) {
        let host: &'static ServedHost<DriverClock> =
            tairix_kernel_core::forever(Box::new(ServedHost::new(DriverClock {
                defer: self.defer,
            })));
        HOSTS.lock().unwrap().push((self.node, host));
        let budget = WritebackBudget {
            backing: 1 << 30,
            gauge: &Unpressured,
        };
        let opened = GrantedVolume::open(ServiceAccess(self.volume)).and_then(|granted| {
            let read_only = granted.info().read_only;
            open(granted, read_only, budget, &tairix_log::DiscardSink)
        });
        let mut opened = match opened {
            Ok(opened) => opened,
            Err(why) => {
                let _ = VOLUME_SERVICE.refuse(self.volume, why);
                let _ = offered.send(());
                return;
            }
        };
        opened.fs.set_volume_host(
            DriverHandle::from_raw(self.volume).expect("a volume id"),
            host,
        );
        let offer = opened.offer();
        let (channel, window) = self.channel();
        let endpoint = StdArc::clone(&channel.endpoint);
        let grants = self.facility.serve_grants.load(Ordering::Relaxed);
        let (outcome, metering) = tairix_fuzzseed::meter::metered(|| {
            tairix_fuzzseed::meter::refusing_after(grants, || {
                VOLUME_SERVICE.serve(self.volume, &offer, channel)
            })
        });
        if grants == usize::MAX {
            self.facility
                .serve_requests
                .store(metering.allocations, Ordering::Relaxed);
        }
        let _ = offered.send(());
        if outcome.is_ok() {
            let mut server = Server::new(opened.fs, host).expect("a server");
            let mut reply = vec![0u8; FSSERVE_REPLY_MAX];
            // `devmgr` unloads the driver once its node leaves the tree, so the
            // tree's change wakes it as a kill would.
            let task = HostBoot::current().task();
            tairix_kernel_core::HW_TREE_WAITQ
                .register(task, tairix_kernel_core::NO_DEADLINE)
                .expect("filed");
            let unloaded = || !TREE.is_live(self.node);
            while !unloaded() {
                let answer = |call: &ReceivedCall, reply: &mut [u8]| {
                    // SAFETY: the window is a leaked `FSSERVE_WINDOW_LEN`-byte
                    // buffer alive for the process, and the proxy leaves it
                    // alone while a call it posted is in service, so this is
                    // the only borrow of it in use.
                    let window =
                        unsafe { core::slice::from_raw_parts_mut(window, FSSERVE_WINDOW_LEN) };
                    server.answer(&call.request, window, reply)
                };
                if serve_next(&endpoint, &mut reply, &SINK, &unloaded, answer).is_err() {
                    break;
                }
            }
            tairix_kernel_core::HW_TREE_WAITQ.deregister(task);
        }
        tairix_kernel_core::callreg::teardown_owned_by(self.owner, &ASPACES, &SINK);
    }

    /// The endpoint and data window the kernel makes a driver at
    /// `volume_serve`, and the window's bytes.
    fn channel(self) -> (ServeChannel, *mut u8) {
        let creator = TaskCapabilities::derive(
            ProcessId(self.owner),
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            &SINK,
        )
        .expect("derived");
        let endpoint = StdArc::new(
            CallEndpoint::create_served(
                EndpointId(mint_served_endpoint().expect("an endpoint id")),
                &creator,
                CallEndpointLimits {
                    max_request: u32::try_from(FSSERVE_REQUEST_MAX).unwrap(),
                    max_reply: u32::try_from(FSSERVE_REPLY_MAX).unwrap(),
                    per_sender: LANE_ENDPOINT_DEPTH,
                },
                tairix_abi::RLIMIT_INFINITY,
                &SINK,
            )
            .expect("a served endpoint"),
        );
        tairix_kernel_core::callreg::register(StdArc::clone(&endpoint), &SINK)
            .expect("register the served endpoint");
        let (va, region) =
            sharedreg::create(self.facility, ProcessId(self.owner), SERVED_WINDOW_PAGES)
                .expect("a data window");
        let window = sharedreg::kernel_hold(self.facility, region).expect("held");
        (
            ServeChannel { endpoint, window },
            self.facility.mapped(va).ptr(),
        )
    }
}

/// The seat's authority reaches a removable device's volume and nothing
/// else; the mount authority reaches every volume.
#[test]
fn the_seats_authority_reaches_only_a_removable_volume() {
    use crate::volume_service::DeviceAuthority;
    for class in [VolumeClass::Local, VolumeClass::Network, VolumeClass::Image] {
        assert!(!DeviceAuthority::Seat.reaches(class), "{class:?}");
        assert!(DeviceAuthority::Mount.reaches(class), "{class:?}");
    }
    assert!(DeviceAuthority::Seat.reaches(VolumeClass::Removable));
    assert!(DeviceAuthority::Mount.reaches(VolumeClass::Removable));
}

/// The removal record keeps the newest removals, numbered without a gap, so a
/// reader further behind than it keeps sees exactly how many it missed; a
/// volume published under no identity names nothing a reader could join, and
/// takes no number.
#[test]
fn the_removal_record_keeps_the_newest_numbered_in_turn() {
    use super::Removals;
    use tairix_abi::sysinfo::VOLUME_REMOVALS_KEPT;
    let mut removals = Removals::new();
    removals.record([0; 16], RemovedWrites::Lost);
    let kept = u8::try_from(VOLUME_REMOVALS_KEPT).expect("fits");
    for at in 1..=kept + 3 {
        removals.record([at; 16], RemovedWrites::None);
    }
    let listed: Vec<_> = removals.kept.iter().copied().collect();
    assert_eq!(listed.len(), VOLUME_REMOVALS_KEPT);
    assert_eq!(listed[0].sequence(), 4, "the oldest three fell out");
    assert_eq!(listed[0].volume_id(), [4; 16]);
    assert!(listed
        .windows(2)
        .all(|pair| pair[1].sequence() == pair[0].sequence() + 1));
    let newest = listed.last().expect("one kept");
    assert_eq!(newest.sequence(), u64::from(kept) + 3);
    assert_eq!(newest.volume_id(), [kept + 3; 16]);
}

#[test]
fn a_reattached_mount_takes_its_new_posture_in_place() {
    let vfs =
        Vfs::with_default_layout(UserId(0), GroupId(0)).expect("the default layout fits in memory");
    let handle = tairix_abi::DriverHandle::from_raw(0x7A11).expect("handle");
    let path = tairix_kernel_core::Path::parse("/Storage/usb9").expect("path");
    vfs.mounts_write()
        .attach_at(
            tairix_kernel_core::Attachment::new(handle, None, super::mount_flags(false)),
            path.owned().expect("held"),
            super::mount_template(tairix_abi::VolumeFsType::Ext4),
        )
        .expect("the volume was attached writable");
    super::reattach(
        &vfs,
        tairix_kernel_core::Attachment::new(handle, None, super::mount_flags(true)),
        path.owned().expect("held"),
        super::mount_template(tairix_abi::VolumeFsType::Ext4),
    )
    .expect("the mount moves to its new posture");
    let mounts = vfs.mounts();
    let resolved = mounts.resolve(&path);
    assert!(
        resolved.is_read_only(),
        "read-only before any driver serves it"
    );
    assert_eq!(resolved.path(), &path, "under the same path");
}

/// The stand-in answers a climb and a byte write with the transient device
/// fault a vanished disk is, never a refusal that would read as a format
/// limit.
#[test]
fn the_unavailable_stand_in_faults_a_climb_and_every_byte_write() {
    let mut fs = UnavailableFs;
    let root = fs.root();
    assert_eq!(fs.parent(root), Err(DriverError::DeviceFault));
    assert_eq!(fs.write_at(root, 0, b"x"), Err(DriverError::DeviceFault));
    assert_eq!(fs.write_all(root, 0, b"x"), Err(DriverError::DeviceFault));
    assert_eq!(fs.truncate(root, 0), Err(DriverError::DeviceFault));
    assert_eq!(fs.punch(root, 0, 1), Err(DriverError::DeviceFault));
}

/// The stand-in refuses a new hold with the device fault, and every release
/// of one taken on the driver it replaced succeeds: that hold went with it.
#[test]
fn the_unavailable_stand_in_refuses_a_hold_and_settles_every_release() {
    let mut fs = UnavailableFs;
    let root = fs.root();
    assert_eq!(fs.pin(root), Err(DriverError::DeviceFault));
    assert_eq!(fs.unpin(root), Ok(Unpinned::Released));
    assert_eq!(fs.release_pins(), Ok(()));
}

#[test]
fn an_unwired_service_fails_closed() {
    let service = RuntimeVolumeService::new();
    let attach = VolumeAttachRequest {
        endpoint: 1,
        window: 1,
        first_lba: 0,
        blocks: 8,
        fstype: VolumeFsType::Fat32,
        name: b"usb1",
    };
    assert_eq!(
        service.attach(&attach, Some(PUBLISHER)),
        Err(Errno::NotImplemented)
    );
    assert_eq!(service.awaiting_server(1), Err(Errno::NotImplemented));
    assert_eq!(
        service.refuse(1, DriverError::BadMagic),
        Err(Errno::NotImplemented)
    );
    assert_eq!(
        service.ctl(1, &tairix_abi::volume::VolumeCtl::Info),
        Err(Errno::NotImplemented)
    );
    let offer = tairix_abi::netattach::OfferId::new(1).expect("an id");
    assert_eq!(
        service.offer_ctl(1, offer, tairix_abi::netattach::FsserveCtl::Alive),
        Err(Errno::NotImplemented)
    );
    assert_eq!(
        service.attach_offered(&admin(), ASKER, offer, &private_attach("share", None)),
        Err(Errno::NotImplemented)
    );
    assert_eq!(
        service.detach(
            &VolumeDetachRequest {
                volume_id: [7; 16],
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotImplemented)
    );
    assert_eq!(
        service.retitle(
            &admin(),
            &[7; 16],
            &tairix_abi::driver::filesystem::VolumeTitle::EMPTY
        ),
        Err(Errno::NotImplemented)
    );
}

/// The `/`-view components the root published as `id` resolves to, as text.
fn resolved(id: &[u8; 16]) -> Option<Vec<String>> {
    VOLUME_FOREST
        .resolve(id)
        .map(|prefix| prefix.components().map(String::from).collect())
}

/// A registry entry for the volume `name` keyed `id` on device `(9, 1)`, for a
/// test that drives the registry's own methods rather than an attach.
fn registered(name: &str, id: [u8; 16]) -> super::AttachedVolume {
    super::AttachedVolume {
        class: VolumeClass::Removable,
        id,
        identity: id,
        name: String::from(name),
        title: tairix_abi::driver::filesystem::VolumeTitle::EMPTY,
        path: Path::parse("/Storage/usb1").expect("a path"),
        handle: DriverHandle::from_raw(0x7E57).expect("a handle"),
        endpoint: 9,
        window: 1,
        device: None,
        publisher: 0,
        journal: StdArc::new(tairix_sync::SpinLock::new(
            tairix_kernel_core::fs::RetainedWrites::new(
                512,
                tairix_reclaim::CacheBudget::from_backing(1 << 20),
            ),
        )),
        fstype: VolumeFsType::Fat32,
        mount: super::Mount::Pending,
        served: None,
        node: None,
        first_lba: 0,
        blocks: 1,
        served_extent: (0, 1),
        availability: super::Availability::Available,
        claimed: false,
    }
}

/// A volume name the heap cannot copy is stated as `unknown`, with nothing to
/// allocate.
#[test]
fn a_name_the_heap_cannot_copy_is_stated_as_unknown_without_allocating() {
    let stated = tairix_fuzzseed::meter::refusing_after(0, || super::stated_name("usb1"));
    assert_eq!(stated, "unknown");
    assert_eq!(super::stated_name("usb1"), "usb1");
}

/// A detach finds a volume whose name the heap cannot copy, stating it as
/// `unknown` where the copy aborted the kernel, and claims it under the name
/// it found it by rather than copying the name again.
#[test]
fn a_detach_claims_a_volume_whose_name_the_heap_cannot_copy() {
    let service = RuntimeVolumeService::new();
    let id = [0x71; 16];
    service.state.lock().push(registered("usb1", id));
    let found = tairix_fuzzseed::meter::refusing_above(0, || service.attached_device(&id));
    let (named, device) = found.expect("the volume is attached");
    assert_eq!((named.as_ref(), device), ("unknown", Some((9, 1))));
    let (named, _) = service.attached_device(&id).expect("attached");
    let claim = tairix_fuzzseed::meter::refusing_above(0, || {
        service.claim_for_detach(&id, Some((9, 1)), super::DeviceAuthority::Mount, named)
    });
    let super::DetachClaim::Held(claim, target) = claim else {
        panic!("the detach holds the volume");
    };
    assert_eq!(target.name, "usb1");
    drop(claim);
    assert!(!service.state.lock()[0].claimed, "and lets it go");
}

/// Device slots no operation holds and no present volume names retire on an
/// exhausted heap, a slot at a time, where gathering them aborted the kernel.
#[test]
fn unused_devices_retire_on_an_exhausted_heap() {
    let service = RuntimeVolumeService::new();
    service.state.lock().push(registered("usb1", [0x72; 16]));
    for window in [1, 2] {
        service.devices.lock().push(super::DeviceSlot {
            endpoint: 9,
            window,
            op: StdArc::new(tairix_kernel_core::SleepLock::new(())),
            connected: None,
            pins: 0,
            retracted: false,
        });
    }
    tairix_fuzzseed::meter::refusing_above(0, || service.retire_unused_devices());
    let left: Vec<u64> = service
        .devices
        .lock()
        .iter()
        .map(|slot| slot.window)
        .collect();
    assert_eq!(left, [1], "the slot a present volume names stays");
}

/// Every unused slot retires in one call, those past a slot still in use and
/// those beside each other alike.
#[test]
fn every_unused_device_retires_around_one_in_use() {
    let service = RuntimeVolumeService::new();
    let mut volume = registered("usb2", [0x73; 16]);
    volume.window = 3;
    service.state.lock().push(volume);
    for window in 1..=5 {
        service.devices.lock().push(super::DeviceSlot {
            endpoint: 9,
            window,
            op: StdArc::new(tairix_kernel_core::SleepLock::new(())),
            connected: None,
            pins: usize::from(window == 5),
            retracted: false,
        });
    }
    service.retire_unused_devices();
    let left: Vec<u64> = service
        .devices
        .lock()
        .iter()
        .map(|slot| slot.window)
        .collect();
    assert_eq!(left, [3, 5], "the slot in use and the pinned one stay");
}

/// A catalog path the heap cannot hold is refused for want of memory at
/// whichever of its allocations the heap refuses — never aborted on, and
/// never taken for a name the catalog could not show.
#[test]
fn a_catalog_path_the_heap_cannot_hold_is_refused_for_memory() {
    let mut granted = 0;
    loop {
        match tairix_fuzzseed::meter::refusing_after(granted, || super::storage_path("usb1")) {
            Ok(path) => {
                assert_eq!(path.components(), ["Storage", "usb1"]);
                break;
            }
            Err(refusal) => assert_eq!(refusal, ("path_unallocated", Errno::OutOfMemory)),
        }
        granted += 1;
        assert!(granted < 8, "the path was never built");
    }
    assert!(granted >= 2, "the text and a component were each refused");
}

/// The audit of a volume the forest shows nowhere names it `unknown`, with
/// nothing to allocate.
#[test]
fn a_volume_shown_nowhere_is_audited_as_unknown_without_allocating() {
    let shown = tairix_fuzzseed::meter::refusing_after(0, || super::shown_name(&[0x5A; 16]));
    assert_eq!(shown, "unknown");
}

/// Want of memory connecting a device's client is audited as every other
/// allocation of an attach is, never as an endpoint it could not use.
#[test]
fn a_client_short_of_memory_is_refused_for_memory() {
    assert_eq!(
        super::client_refusal(Errno::OutOfMemory),
        ("device_unallocated", Errno::OutOfMemory)
    );
    assert_eq!(
        super::client_refusal(Errno::NotFound),
        ("endpoint_unusable", Errno::NotFound)
    );
}

/// The stand-in answers for a title with the device fault a vanished disk is,
/// never the refusal of a format that keeps none.
#[test]
fn the_unavailable_stand_in_faults_its_title() {
    use tairix_abi::driver::filesystem::{FilesystemLabel as _, VolumeTitle};
    let mut fs = UnavailableFs;
    assert_eq!(fs.label(), Err(DriverError::DeviceFault));
    assert_eq!(
        fs.set_label(&VolumeTitle::EMPTY),
        Err(DriverError::DeviceFault)
    );
}

/// The identity table the lifecycle test installs: the system principal,
/// a member of the storage group, and a non-member.
fn identity_with_storage_member() -> tairix_kernel_sec::IdentityTable {
    let mut identity = IdentityTableBuilder::new();
    for gid in [0, STORAGE_GID, OUTSIDER_UID, FIXTURE_GID] {
        identity.push_group(GroupRecord { gid: GroupId(gid) });
    }
    for (uid, gid) in [
        (0, 0),
        (MEMBER_UID, STORAGE_GID),
        (OUTSIDER_UID, OUTSIDER_UID),
        (GROUP_PEER_UID, FIXTURE_GID),
    ] {
        identity.push_user(UserRecord {
            uid: UserId(uid),
            primary_gid: GroupId(gid),
            supplementary_gids: Vec::new(),
            capability_grants: CapabilitySet::empty(),
        });
    }
    identity.verify(&SINK).expect("identity table")
}

/// Format a FAT32 image carrying `hello.txt` with `payload` under the
/// caller-minted BPB `serial`, returning the image and its volume
/// identity.
fn fat32_image(serial: u32, payload: &[u8]) -> (RamBlock, [u8; 16]) {
    let mut fs = Fat32::format(RamBlock::new(SECTORS_64MIB), serial).expect("format");
    let root = fs.root();
    let file = fs
        .create(
            root,
            b"hello.txt",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    fs.write_at(file, 0, payload).expect("write");
    let image = fs.into_block();
    let identity = Fat32::open(RamBlock {
        data: image.data.clone(),
    })
    .expect("probe")
    .volume_identity();
    (image, identity)
}

/// The mount-table record the System Information mount list publishes for
/// the volume attached under `source`.
fn mount_record(source: &[u8]) -> MountRecord {
    FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .into_iter()
        .find(|record| record.source_bytes() == source)
        .unwrap_or_else(|| std::panic!("no mount snapshot record for {source:?}"))
}

/// The storage-group identity map governs ordinary users on the attached
/// volume: every node appears system-owned under the storage group, files
/// `rw-rw-r--`, so a member reads and writes, a non-member reads but is
/// refused a write — and the on-disk FAT volume never stores any of it.
fn assert_identity_mapped_access() {
    let mut buf = [0u8; 64];
    let stat = FS_SERVICE
        .stat(
            MEMBER_UID,
            &NoCaps,
            root("/Storage/usb1/hello.txt"),
            FinalLink::Follow,
        )
        .expect("member stats the file");
    assert_eq!(
        (stat.mode, stat.uid, stat.gid),
        (0o664, 0, STORAGE_GID),
        "the identity map presents system ownership under the storage group"
    );
    let n = read_as(MEMBER_UID, "/Storage/usb1/hello.txt", 0, &mut buf).expect("member reads");
    assert_eq!(&buf[..n], b"runtime volume payload");
    write_as(MEMBER_UID, "/Storage/usb1/hello.txt", 0, b"R")
        .expect("member writes through the group grant");
    assert_eq!(
        write_as(OUTSIDER_UID, "/Storage/usb1/hello.txt", 0, b"X").err(),
        Some(Errno::PermissionDenied),
        "a non-member's write is refused"
    );
    let n = read_as(OUTSIDER_UID, "/Storage/usb1/hello.txt", 0, &mut buf)
        .expect("a non-member still reads (other class)");
    assert_eq!(&buf[..1], b"R", "the member's write landed");
    assert!(n >= 1);
}

/// A member makes a file and a folder of its own on the mapped volume — what
/// a copy onto removable media is — and an explicit mode change is refused as
/// one the format cannot store.
fn assert_a_member_creates_on_the_volume() {
    let made = "/Storage/usb1/made.txt";
    let create = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    open_as(MEMBER_UID, made, create).expect("a member creates a file on the medium");
    let wrote = write_as(MEMBER_UID, made, 0, b"copied").expect("and fills it");
    assert_eq!(wrote, 6);
    let mut buf = [0u8; 16];
    let n = read_as(MEMBER_UID, made, 0, &mut buf).expect("and reads it back");
    assert_eq!(&buf[..n], b"copied");
    let stat = FS_SERVICE
        .stat(MEMBER_UID, &NoCaps, root(made), FinalLink::Follow)
        .expect("stat");
    assert_eq!(
        (stat.mode, stat.uid, stat.gid),
        (0o664, 0, STORAGE_GID),
        "a new file is owned as every file of the volume is"
    );
    FS_SERVICE
        .mkdir(MEMBER_UID, &NoCaps, root("/Storage/usb1/folder"), new_dir())
        .expect("a member makes a folder");
    open_as(MEMBER_UID, "/Storage/usb1/folder/inner.txt", create).expect("and a file inside it");
    assert_eq!(
        FS_SERVICE
            .set_mode(0, &NoCaps, root(made), 0o600, FinalLink::Follow)
            .err(),
        Some(Errno::NotSupported),
        "the format stores no mode of its own"
    );
    assert_eq!(
        FS_SERVICE
            .set_owner(
                0,
                &Chown,
                root(made),
                OUTSIDER_UID,
                FS_OWNER_UNCHANGED,
                FinalLink::Follow
            )
            .err(),
        Some(Errno::NotSupported),
        "nor any owner"
    );
}

/// The boot statics the lifecycle test installs, the only test that touches
/// them: what its scenarios read back of that wiring.
struct Booted {
    pressure: &'static MemoryPressure,
    watches: &'static WatchRegistry,
    window: *mut u8,
    facility: &'static TestFacility,
}

/// Install the boot statics as production wires them.
fn boot() -> Booted {
    let pressure: &'static MemoryPressure =
        tairix_kernel_core::forever(Box::new(MemoryPressure::over(&AMPLE)));
    // The directory-watch registry production wires, so every volume the
    // scenarios attach claims its change table as a hot-plugged one does.
    let watches: &'static WatchRegistry =
        tairix_kernel_core::forever(Box::new(WatchRegistry::new()));
    let mut port = HwNode::new(REMOVABLE_PORT, HW_NODE_ROOT_ID, HwDeviceClass::Bus);
    port.set_removable(true);
    TREE.seed(vec![
        HwNode::new(HW_NODE_ROOT_ID, HW_NODE_ROOT, HwDeviceClass::Root),
        HwNode::new(PUBLISHER, HW_NODE_ROOT_ID, HwDeviceClass::Storage),
        port,
        HwNode::new(ON_REMOVABLE_PORT, REMOVABLE_PORT, HwDeviceClass::Storage),
        crate::virtual_bus::node(),
        crate::volume_service::image_volumes_node(),
    ])
    .expect("seed the scenarios' tree once");
    VOLUME_SERVICE.install(&SINK, pressure, Some(watches), &TREE);
    // The production boot wiring also registers the service as the
    // endpoint-vanish observer (the surprise-removal trigger).
    tairix_kernel_core::callreg::install_vanish_observer(&VOLUME_SERVICE);
    // Arm the storage-group identity map (production: the root unlock
    // resolves the group by name and installs its gid) and install the
    // identity table the `fs_*` group resolution reads.
    LATE_STORAGE_GID.install(GroupId(STORAGE_GID));
    LATE_IDENTITY
        .install(identity_with_storage_member())
        .expect("install identity once");
    let window: &'static mut [u8] =
        tairix_kernel_core::forever(vec![0u8; BLK_DATA_LEN].into_boxed_slice());
    let window = window.as_mut_ptr();
    let facility: &'static TestFacility = tairix_kernel_core::forever(Box::new(TestFacility {
        window,
        chunks: Mutex::new(Vec::new()),
        next_served: AtomicU64::new(0),
        serve_grants: AtomicUsize::new(usize::MAX),
        serve_requests: AtomicUsize::new(0),
    }));
    install_shared_mem_facility(facility);
    LATE_FILESYSTEM
        .install_vfs(
            Vfs::with_default_layout(UserId(0), GroupId(0))
                .expect("the default layout fits in memory"),
        )
        .expect("install the default-layout mount table once");
    Booted {
        pressure,
        watches,
        window,
        facility,
    }
}

/// Whether some volume could claim the change table of the volume `identity`:
/// refused while that volume is attached, granted once it has gone.
fn table_free(booted: &Booted, identity: [u8; 16]) -> bool {
    booted
        .watches
        .claim(identity, NameMatching::Exact, booted.pressure)
        .is_ok()
}

#[test]
fn attach_read_detach_lifecycle_over_a_served_fat32_volume() {
    let _host = HostBoot::claim();
    let booted = boot();
    let (window_ptr, facility) = (booted.window, booted.facility);

    // --- The volume: a formatted FAT32 image carrying one file. ---
    let (image, expected_identity) = fat32_image(0x0D15_C001, b"runtime volume payload");
    let device_blocks = (image.data.len() / BLOCK_SIZE) as u64;

    // --- The served block service. ---
    let endpoint_id = 0xB1D0_5E17_0000_0001_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_0001);
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );

    // The shared region the request names: created through the recorded
    // facility so the kernel hold resolves it.
    let (_va, region_id) = sharedreg::create(facility, ProcessId(0x70_0002), 8).expect("region");

    // --- Attach. ---
    let attach = VolumeAttachRequest {
        endpoint: endpoint_id,
        window: region_id,
        first_lba: 0,
        blocks: device_blocks,
        fstype: VolumeFsType::Fat32,
        name: b"usb1",
    };
    attach_served(facility, &attach).expect("attach");
    assert_eq!(
        resolved(&expected_identity),
        Some(vec![String::from("Storage"), String::from("usb1")]),
        "the volume's durable root is published under the catalog"
    );
    assert!(
        !table_free(&booted, expected_identity),
        "the attached volume feeds its change table, and no other volume may"
    );
    // A second attach of the same volume under another name is refused as
    // busy — it is attached already — and unwinds cleanly. It is not the name
    // conflict the volume manager would answer by trying yet another name.
    let dup = VolumeAttachRequest {
        name: b"usb2",
        ..attach
    };
    assert_eq!(attach_served(facility, &dup), Err(Errno::Busy));

    // --- Use: the mounted volume serves reads through the production
    // `fs_*` service under the system principal. ---
    let mut buf = [0u8; 64];
    let n = read_as(0, "/Storage/usb1/hello.txt", 0, &mut buf)
        .expect("read through the mounted volume");
    assert_eq!(&buf[..n], b"runtime volume payload");

    let medium = device.lock().unwrap().block.medium();
    assert_the_snapshot_reports(b"usb1", expected_identity, medium);

    assert_identity_mapped_access();
    assert_a_member_creates_on_the_volume();

    // An operation that resolved its file before the volume detached and
    // reaches the driver only after.
    let in_flight = LATE_FILESYSTEM
        .driver(served_handle("usb1"))
        .expect("served");
    let file = {
        let mut fs = in_flight.lock();
        let root = fs.root();
        fs.lookup(root, b"hello.txt").expect("resolves")
    };

    // --- Detach. ---
    let detach = VolumeDetachRequest {
        volume_id: expected_identity,
        mode: DetachMode::Plain,
    };
    assert_eq!(
        VOLUME_SERVICE.detach(&detach, &member()),
        Err(Errno::PermissionDenied),
        "a local volume is the mount authority's to detach"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach, &seated(member())),
        Err(Errno::PermissionDenied),
        "nor may the user at the seat eject a volume on a fixed port"
    );
    VOLUME_SERVICE.detach(&detach, &admin()).expect("detach");
    assert_eq!(
        in_flight.lock().write_at(file, 0, b"lost"),
        Err(DriverError::DeviceFault),
        "a write reaching a volume that has left is refused, not acknowledged and dropped"
    );
    drop(in_flight);
    assert_eq!(
        VOLUME_FOREST.resolve(&expected_identity),
        None,
        "the withdrawn identity no longer resolves"
    );
    assert_eq!(
        read_as(0, "/Storage/usb1/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "the retracted mount fails closed"
    );
    // A repeated detach fails closed.
    assert_eq!(
        VOLUME_SERVICE.detach(&detach, &admin()),
        Err(Errno::NotFound)
    );
    assert!(
        table_free(&booted, expected_identity),
        "detaching let its change table go"
    );

    server.stop();
    assert!(
        device.lock().unwrap().flushes >= 1,
        "detach commits the device cache"
    );

    run_scenarios(window_ptr, facility);
}

/// The mount snapshot reports the volume `source` names as available, under
/// its stable `identity` and on the `medium` its device declared: what the
/// unmount tooling resolves it by, and what a file manager picks its drive
/// icon by without guessing one.
fn assert_the_snapshot_reports(
    source: &[u8],
    identity: [u8; 16],
    medium: Option<tairix_abi::blkio::BlkMedium>,
) {
    let record = mount_record(source);
    assert_eq!(record.availability(), MountAvailability::Available);
    assert_eq!(record.volume_id(), identity);
    assert_eq!(
        record.medium(),
        medium,
        "the mount reports the medium the block device declared"
    );
}

/// Every further scenario, over the service the lifecycle test booted.
fn run_scenarios(window_ptr: *mut u8, facility: &'static TestFacility) {
    dirty_surprise_removal_scenario(window_ptr, facility);
    clean_surprise_removal_scenario(window_ptr, facility);
    pulling_a_partitioned_stick_retracts_every_volume_scenario(window_ptr, facility);
    forced_unmount_of_a_healthy_volume_scenario(window_ptr, facility);
    the_user_at_the_seat_ejects_a_removable_volume_scenario(window_ptr, facility);
    a_recovered_volume_lists_as_the_port_it_returned_on_scenario(window_ptr, facility);
    verified_reinsert_replays_scenario(window_ptr, facility);
    mutated_reinsert_conflicts_scenario(window_ptr, facility);
    sibling_volumes_share_one_client_scenario(window_ptr, facility);
    unrecognised_medium_mounts_as_unknown_scenario(window_ptr, facility);
    link_round_trip_through_the_real_service_scenario(window_ptr, facility);
    a_taken_catalog_name_is_answered_as_taken_scenario(window_ptr, facility);
    a_volume_its_driver_refuses_to_write_mounts_read_only_scenario(window_ptr, facility);
    an_ext2_volume_mounts_as_ext2_scenario(window_ptr, facility);
    an_ext_volume_keeps_its_on_disk_ownership_scenario(window_ptr, facility);
    a_stick_pulled_mid_commit_returns_read_only_scenario(window_ptr, facility);
    an_unpublished_transaction_is_recorded_lost_scenario(window_ptr, facility);
    a_device_that_stops_answering_holds_up_no_other_scenario(window_ptr, facility);
    a_disc_image_attaches_read_only_scenario(window_ptr, facility);
    a_udf_volume_attaches_writable_scenario(window_ptr, facility);
    an_adfs_volume_attaches_writable_scenario(window_ptr, facility);
    a_changed_medium_retracts_its_volume_and_serves_the_next_scenario(window_ptr, facility);
    a_medium_that_leaves_while_its_volume_attaches_retracts_it_scenario(window_ptr, facility);
    a_medium_that_leaves_while_its_volume_recovers_retracts_it_scenario(window_ptr, facility);
    an_attach_naming_a_retracted_publication_is_refused_scenario();
    a_volume_built_short_of_memory_leaves_nothing_in_service_scenario(window_ptr, facility);
    a_held_descriptor_holds_its_volume_attached_scenario(window_ptr, facility);
    a_descriptor_stays_with_its_node_scenario(window_ptr, facility);
    a_fat_files_lock_follows_it_through_writes_and_renames_scenario(window_ptr, facility);
    a_lost_driver_is_restarted_and_serves_again_scenario(window_ptr, facility);
    a_volume_its_driver_cannot_open_is_retracted_scenario(window_ptr, facility);
    a_driver_offering_another_format_is_refused_scenario(window_ptr, facility);
    a_conflicted_volume_its_driver_refuses_is_kept_scenario(window_ptr, facility);
    a_volume_awaiting_its_driver_detaches_scenario(window_ptr, facility);
    a_volume_out_of_the_table_still_detaches_scenario(window_ptr, facility);
    a_network_volume_is_attached_by_its_principal_alone_scenario(facility);
    an_offer_is_attached_by_the_program_it_is_for_alone_scenario(facility);
    a_target_that_cannot_be_bound_leaves_the_offer_scenario(facility);
    a_network_volume_is_named_from_its_label_scenario(facility);
    an_offer_is_abandoned_only_unattached_scenario(facility);
    an_offer_abandoned_during_its_attach_scenario(facility);
    offers_waiting_for_one_process_are_bounded_scenario(facility);
    offers_waiting_for_a_process_go_with_it_scenario(facility);
    a_network_volume_is_presented_as_its_principal_may_ask_scenario(facility);
    a_network_volume_leaves_with_its_server_scenario(facility);
    a_lost_network_volume_waits_for_its_owner_scenario(facility);
    a_network_volume_reads_as_its_connection_stands_scenario(facility);
    a_bind_within_a_network_volume_leaves_with_it_scenario(facility);
    image_scenarios::run(window_ptr, facility);
    twin_scenarios::run(window_ptr, facility);
    retitle_scenarios::run(window_ptr, facility);
}

/// Where the FAT32 volume `image` keeps its `FSInfo` free-cluster hint,
/// which a foreign mount rewrites.
fn fsinfo_free_hint(image: &[u8]) -> core::ops::Range<usize> {
    let bpb = tairix_fsprobe::fat32_bpb(image).expect("a FAT32 volume");
    let sector = usize::from(bpb.fsinfo_sector) * usize::from(bpb.bytes_per_sector);
    let at = sector + tairix_fat::fsinfo::at::FREE;
    at..at + 4
}

#[path = "image_volume_scenarios.rs"]
mod image_scenarios;

#[path = "volume_twins_tests.rs"]
mod twin_scenarios;

#[path = "volume_retitle_tests.rs"]
mod retitle_scenarios;

/// The served volume, and the node it is published as, of the attached
/// volume named `name`.
fn served_volume(name: &str) -> (u64, u32) {
    let state = VOLUME_SERVICE.state.lock();
    let volume = state
        .iter()
        .find(|volume| volume.name == name)
        .expect("the volume is attached");
    let (_, node) = volume.node.expect("its node is published");
    (volume.served.as_ref().expect("in service").id(), node)
}

/// What a grant on `volume` reads of its first block, or why not.
fn read_first_block(volume: u64) -> Result<(), Errno> {
    VOLUME_SERVICE.read(volume, 0, BLOCK_SIZE, &mut |_, _| Ok(()))
}

/// A driver that dies leaves its volume mounted behind the fail-closed
/// stand-in, reporting itself recovering; the node stays published, so the
/// driver `devmgr` restarts serves the same volume again and it returns to
/// service.
fn a_lost_driver_is_restarted_and_serves_again_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C080, b"restarted payload");
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0080,
            owner: 0x70_1080,
            region_task: 0x70_0080,
            name: b"again1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    assert_volume_reads("/Storage/again1/hello.txt", b"restarted payload");
    let (volume, node) = served_volume("again1");
    let held = Descriptor::open(0, "/Storage/again1/hello.txt", OpenFlags::READ)
        .expect("a descriptor of the volume");

    tairix_kernel_core::callreg::teardown_owned_by(driver_of(node), &ASPACES, &SINK);
    assert_eq!(
        audited(SERVER_LOST, "again1"),
        [Some(String::from("nothing_unpublished"))]
    );
    assert_eq!(
        mount_record(b"again1").availability(),
        MountAvailability::Recovering
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        read_as(0, "/Storage/again1/hello.txt", 0, &mut buf).err(),
        Some(Errno::DeviceFault),
        "the stand-in answers until a driver serves the volume again"
    );
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::DeviceFault),
        "a descriptor held across the loss answers the device fault while the volume waits"
    );
    assert!(
        TREE.is_live(node),
        "the node stays for the restarted driver"
    );
    assert_eq!(VOLUME_SERVICE.awaiting_server(volume), Ok(()));

    start_driver(facility, node, volume, VolumeFsType::Fat32);
    assert_eq!(audited(SERVE_RESUMED, "again1"), [None]);
    assert_eq!(
        mount_record(b"again1").availability(),
        MountAvailability::Available
    );
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::Stale),
        "its hold went with the lost driver, so the restarted one never answers it"
    );
    drop(held);
    assert_volume_reads("/Storage/again1/hello.txt", b"restarted payload");
    assert_eq!(
        VOLUME_SERVICE.awaiting_server(volume),
        Err(Errno::AlreadyExists),
        "no second driver may serve it too"
    );
    retire(identity, DetachMode::Plain, round);
    assert!(!TREE.is_live(node), "the detach withdrew its node");
    assert_every_attached_volume_is_served();
}

/// A volume the kernel's probe recognises but its driver will not open — an
/// ext volume with an incompatible feature no driver here knows — is
/// retracted with the driver's refusal on record, never published.
fn a_volume_its_driver_cannot_open_is_retracted_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let identity = [0xEA; 16];
    let mut image = ext4_image(identity);
    image.data[EXT4_INCOMPAT_BYTE] |= 0x80;
    let owner = 0x70_1081;
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0081,
            owner,
            region_task: 0x70_0081,
            name: b"badext",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice::new(image),
    );
    round
        .outcome
        .expect("the attach succeeds: only the driver can tell");
    assert_eq!(
        audited(SERVE_REFUSED, "badext"),
        [Some(String::from("driver_refused"))]
    );
    assert_eq!(VOLUME_FOREST.resolve(&identity), None, "never published");
    let mut buf = [0u8; 8];
    assert_eq!(
        read_as(0, "/Storage/badext/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "nor mounted"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotFound),
        "nothing remains to detach"
    );
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    round.server.stop();
    assert_every_attached_volume_is_served();
}

/// The kernel holds a driver to the volume's own probe: a driver offering it
/// as another format is refused and the volume retracted, so its grant then
/// reaches nothing. Before any driver serves it, its grant reaches only whole
/// blocks of its own extent.
fn a_driver_offering_another_format_is_refused_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C082, b"impostor payload");
    let copy = RamBlock {
        data: image.data.clone(),
    };
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let owner = 0x70_1082;
    let round = insert_unserved(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0082,
            owner,
            region_task: 0x70_0082,
            name: b"liar1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    let (volume, node) = served_volume("liar1");
    read_first_block(volume).expect("a grant reads its own volume");
    assert_eq!(
        VOLUME_SERVICE.read(volume, blocks, BLOCK_SIZE, &mut |_, _| Ok(())),
        Err(Errno::LengthOutOfRange),
        "never past its end"
    );
    assert_eq!(
        VOLUME_SERVICE.read(volume, 0, BLOCK_SIZE / 2, &mut |_, _| Ok(())),
        Err(Errno::LengthOutOfRange),
        "and only in whole blocks"
    );
    assert_eq!(read_first_block(volume + 1000), Err(Errno::NotFound));

    let budget = WritebackBudget {
        backing: 1 << 30,
        gauge: &Unpressured,
    };
    let offer = tairix_drv_fs_fat32::Served::open(copy, false, budget, &tairix_log::DiscardSink)
        .expect("the copy opens")
        .offer();
    let liar = Driver {
        facility,
        node,
        volume,
        owner: NEXT_DRIVER.fetch_add(1, Ordering::Relaxed),
        defer: false,
    };
    let (channel, _) = liar.channel();
    let lie = tairix_abi::fsserve::ServeOffer {
        format: tairix_abi::volume::FormatName::Ext4,
        ..offer
    };
    assert_eq!(
        VOLUME_SERVICE.serve(volume, &lie, channel),
        Err(Errno::BadMagic)
    );
    assert_eq!(
        audited(SERVE_REFUSED, "liar1"),
        [Some(String::from("format_mismatch"))]
    );
    assert!(!TREE.is_live(node), "its node is withdrawn");
    assert_eq!(read_first_block(volume), Err(Errno::NotFound));
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotFound)
    );
    tairix_kernel_core::callreg::teardown_owned_by(liar.owner, &ASPACES, &SINK);
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    round.server.stop();
}

/// A conflicted re-insert whose driver will not serve it is kept, read-only
/// behind its stand-in: its retained set is the audited force-unmount's to
/// discard, never a refusal's.
fn a_conflicted_volume_its_driver_refuses_is_kept_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let round = dirty_yank_round(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1083,
            endpoint_id: 0xB1D0_5E17_0000_0083,
            serial: 0x0D15_C083,
            region_task: 0x70_0083,
            name: b"keep1",
            unflushed: Unflushed::DeviceWrite,
        },
    );
    let mut mutated = round.at_yank;
    let hint = fsinfo_free_hint(&mutated);
    mutated[hint].copy_from_slice(&4321u32.to_le_bytes());
    let inserted = insert_unserved(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0084,
            owner: 0x70_1084,
            region_task: 0x70_0084,
            name: b"keep1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(RamBlock { data: mutated }),
    );
    inserted
        .outcome
        .expect("the conflicted re-insert is attached");
    let (volume, node) = served_volume("keep1");
    VOLUME_SERVICE
        .refuse(volume, DriverError::DeviceFault)
        .expect("its driver refuses it");
    assert_eq!(
        audited(SERVE_REFUSED, "keep1"),
        [Some(String::from("driver_refused"))]
    );
    assert!(!TREE.is_live(node), "no driver will serve it");
    assert_eq!(
        mount_record(b"keep1").availability(),
        MountAvailability::RecoveryConflict,
        "it stays, its retained set held"
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        round.held.read(0, &mut buf),
        Err(Errno::Stale),
        "a descriptor held across the removal reaches nothing of the returned volume"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotEmpty),
        "only its retained set refuses the plain detach, not the stale descriptor"
    );
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Force,
            },
            &admin(),
        )
        .expect("the audited force retracts it");
    assert_eq!(VOLUME_FOREST.resolve(&round.identity), None);
    inserted.server.stop();
}

/// A volume no driver has served yet has no mount to take out of the table,
/// so a plain detach withdraws it at once: its node, its grant and its entry.
fn a_volume_awaiting_its_driver_detaches_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C085, b"awaiting payload");
    let owner = 0x70_1085;
    let round = insert_unserved(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0085,
            owner,
            region_task: 0x70_0085,
            name: b"wait1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    let (volume, node) = served_volume("wait1");
    assert_eq!(VOLUME_SERVICE.awaiting_server(volume), Ok(()));
    let before = VOLUME_SERVICE.removals().expect("listed");
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("a volume no driver serves detaches plainly");
    assert_eq!(
        VOLUME_SERVICE.removals().expect("listed"),
        before,
        "an eject is no removal"
    );
    assert_eq!(audited(DETACHED, "wait1"), [None]);
    assert!(!TREE.is_live(node), "its node is withdrawn");
    assert_eq!(
        read_first_block(volume),
        Err(Errno::NotFound),
        "and its grant reaches nothing"
    );
    assert_eq!(VOLUME_FOREST.resolve(&identity), None);
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    round.server.stop();
    assert_every_attached_volume_is_served();
}

/// A volume the registry still calls mounted but the table no longer holds —
/// as a reattach the heap refused leaves one — detaches plainly: the detach
/// asks the table, never the registry, whether there is a mount to take.
fn a_volume_out_of_the_table_still_detaches_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C086, b"untabled payload");
    let owner = 0x70_1086;
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0086,
            owner,
            region_task: 0x70_0086,
            name: b"gone1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    let handle = served_handle("gone1");
    LATE_FILESYSTEM
        .vfs()
        .expect("installed")
        .mounts_write()
        .detach(handle, tairix_kernel_core::BindsWithin::Refuse)
        .expect("the mount leaves the table");
    retire(identity, DetachMode::Plain, round);
    assert_eq!(audited(DETACHED, "gone1"), [None]);
    assert_eq!(VOLUME_FOREST.resolve(&identity), None);
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    assert_every_attached_volume_is_served();
}

/// A drive whose medium changes retracts the node it published the first
/// under, its endpoint living on: the first medium's volume is retracted at
/// once, not left mounted refusing every request, and the next medium
/// attaches over the same endpoint through a fresh client and the window
/// its own publication conferred.
fn a_changed_medium_retracts_its_volume_and_serves_the_next_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (first, first_identity) = fat32_image(0x0D15_C040, b"first disc payload");
    let (second, second_identity) = fat32_image(0x0D15_C041, b"second disc payload");
    let owner = 0x70_1050;
    let endpoint_id = 0xB1D0_5E17_0000_0050_u64;
    let endpoint = register_endpoint(endpoint_id, owner);
    let blocks = (first.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice {
        binding: 1,
        ..ServedDevice::new(first)
    }));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, first_region) = sharedreg::create(facility, ProcessId(0x70_0050), 8).expect("region");
    let attach = |window: u64, name: &[u8]| {
        attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name,
            },
        )
    };
    attach(first_region, b"disc1").expect("attach the first disc");
    assert_volume_reads("/Storage/disc1/hello.txt", b"first disc payload");

    {
        let mut drive = device.lock().unwrap();
        drive.block = second;
        drive.binding = 2;
    }
    tairix_kernel_core::callreg::notify_publication_retracted(&[endpoint_id]);
    assert_eq!(
        VOLUME_FOREST.resolve(&first_identity),
        None,
        "the first disc's root retracts"
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        read_as(0, "/Storage/disc1/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "the first disc's mount is gone, not left refusing"
    );

    let (_va, second_region) =
        sharedreg::create(facility, ProcessId(0x70_0051), 8).expect("region");
    attach(second_region, b"disc2").expect("the next disc attaches over the same endpoint");
    assert_volume_reads("/Storage/disc2/hello.txt", b"second disc payload");
    assert!(VOLUME_FOREST.resolve(&second_identity).is_some());
    assert_eq!(
        device.lock().unwrap().geometries,
        2,
        "the next disc is reached through a fresh client"
    );
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: second_identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("the second disc detaches");
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    server.stop();
    assert_every_attached_volume_is_served();
}

/// The driver answers every request an attach makes, then retracts the
/// publication before the volume is entered: the volume is retracted as the
/// attach lets go, never published over a medium that has left.
fn a_medium_that_leaves_while_its_volume_attaches_retracts_it_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C060, b"departing payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let owner = 0x70_1060;
    let endpoint_id = 0xB1D0_5E17_0000_0060_u64;
    let (received, has_request) = mpsc::channel();
    let (open_gate, gate) = mpsc::channel();
    let device = StdArc::new(Mutex::new(ServedDevice {
        hold_first: Some((received, gate)),
        ..ServedDevice::new(image)
    }));
    let server = serve(
        register_endpoint(endpoint_id, owner),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0060), 8).expect("region");
    let attaching = HostBoot::current().spawn(move || {
        attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window: region,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name: b"gone1",
            },
        )
    });
    let held = has_request.recv_timeout(Duration::from_secs(60));
    if held.is_ok() {
        tairix_kernel_core::callreg::notify_publication_retracted(&[endpoint_id]);
    }
    // Answered whatever happened, so a failure never wedges the suite.
    open_gate.send(()).unwrap();
    held.expect("the device holds the attach's first request");
    assert_eq!(attaching.join(), Ok(()));
    assert_eq!(
        VOLUME_FOREST.resolve(&identity),
        None,
        "a volume built over a medium that left is not published"
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        read_as(0, "/Storage/gone1/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "nor mounted"
    );
    assert_eq!(audited(SURPRISE_REMOVED_CLEAN, "gone1"), [None]);
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    server.stop();
    assert_every_attached_volume_is_served();
}

/// A medium pulled with a write unflushed, put back, and pulled again while
/// its volume is recovered, the unit's endpoint living on throughout and its
/// device proving the medium: the recovered volume is retracted as the
/// recovery lets go, never restored over a medium that has left.
fn a_medium_that_leaves_while_its_volume_recovers_retracts_it_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C061, b"scenario payload");
    let pristine = image.data.clone();
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let owner = 0x70_1061;
    let endpoint_id = 0xB1D0_5E17_0000_0061_u64;
    let device = StdArc::new(Mutex::new(ServedDevice {
        binding: 1,
        identity: UNIT,
        ..ServedDevice::new(image)
    }));
    let server = serve(
        register_endpoint(endpoint_id, owner),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let attach = move |window: u64| {
        attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name: b"card1",
            },
        )
    };
    let (_va, first) = sharedreg::create(facility, ProcessId(0x70_0061), 8).expect("region");
    attach(first).expect("attach the card");
    write_as(0, "/Storage/card1/hello.txt", 0, b"D").expect("write dirties the journal");
    {
        let mut reader = device.lock().unwrap();
        reader.block = RamBlock { data: pristine };
        reader.binding = 2;
    }
    tairix_kernel_core::callreg::notify_publication_retracted(&[endpoint_id]);
    assert_eq!(
        mount_record(b"card1").availability(),
        MountAvailability::UnavailableDirty,
        "the pulled card's volume keeps its unflushed write"
    );

    let (received, has_request) = mpsc::channel();
    let (open_gate, gate) = mpsc::channel();
    {
        let mut reader = device.lock().unwrap();
        reader.binding = 3;
        reader.hold_first = Some((received, gate));
    }
    let (_va, second) = sharedreg::create(facility, ProcessId(0x70_0062), 8).expect("region");
    let recovering = HostBoot::current().spawn(move || attach(second));
    let held = has_request.recv_timeout(Duration::from_secs(60));
    if held.is_ok() {
        tairix_kernel_core::callreg::notify_publication_retracted(&[endpoint_id]);
    }
    open_gate.send(()).unwrap();
    held.expect("the reader holds the recovery's first request");
    assert_eq!(recovering.join(), Ok(()));
    assert_eq!(
        VOLUME_FOREST.resolve(&identity),
        None,
        "a volume recovered over a card that left again is retracted"
    );
    assert_eq!(
        audited(SURPRISE_REMOVED_CLEAN, "card1"),
        [None],
        "the replay was committed, so its retraction is clean"
    );
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    server.stop();
    assert_every_attached_volume_is_served();
}

/// An attach naming a window whose publication was retracted, while an
/// operation still holds its slot, is refused before the window's client is
/// asked anything: all it would be answered is stale.
fn an_attach_naming_a_retracted_publication_is_refused_scenario() {
    let pressure: &'static MemoryPressure =
        tairix_kernel_core::forever(Box::new(MemoryPressure::over(&AMPLE)));
    let service: &'static RuntimeVolumeService =
        tairix_kernel_core::forever(Box::new(RuntimeVolumeService::new()));
    service.install(&SINK, pressure, None, &TREE);
    let (endpoint, window) = (0xB1D0_5E17_0000_0063_u64, 0x63);
    let holder = service.pin_device(endpoint, window).expect("a slot");
    service.publication_retracted(EndpointId(endpoint));
    let request = VolumeAttachRequest {
        endpoint,
        window,
        first_lba: 0,
        blocks: 1,
        fstype: VolumeFsType::Fat32,
        name: b"stale1",
    };
    assert_eq!(service.attach(&request, Some(PUBLISHER)), Err(Errno::Stale));
    assert_eq!(
        audited(ATTACH_REFUSED, "stale1"),
        [Some(String::from("publication_retracted"))]
    );
    drop(holder);
}

/// A volume the heap refuses while it is built, however far the building got
/// — the copy of its name, once its last step, included — leaves nothing in
/// service, and is built once the heap has room.
fn a_volume_built_short_of_memory_leaves_nothing_in_service_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let pressure: &'static MemoryPressure =
        tairix_kernel_core::forever(Box::new(MemoryPressure::over(&AMPLE)));
    let service: &'static RuntimeVolumeService =
        tairix_kernel_core::forever(Box::new(RuntimeVolumeService::new()));
    service.install(&SINK, pressure, None, &TREE);
    let (endpoint_id, owner, region_task) = (0xB1D0_5E17_0000_0064_u64, 0x70_1064, 0x70_0064);
    let endpoint = register_endpoint(endpoint_id, owner);
    let (image, _) = fat32_image(0x0D15_C064, b"short of memory");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(region_task), 8).expect("region");
    let request = VolumeAttachRequest {
        endpoint: endpoint_id,
        window: region,
        first_lba: 0,
        blocks,
        fstype: VolumeFsType::Fat32,
        name: b"lean1",
    };
    let wiring = service.wiring().expect("wired");
    let pin = service.pin_device(endpoint_id, region).expect("a slot");
    let shared = service
        .connected(&pin, &request, wiring)
        .expect("connected");
    let mut probed =
        super::recognise_extent(&mut shared.window(), &request).expect("a FAT32 volume");
    // Nothing to read back, so the device is asked nothing while the heap
    // refuses.
    probed.evidence = None;
    let mut granted = 0;
    let built_volume = loop {
        let disk = shared.window();
        let built = tairix_fuzzseed::meter::refusing_after(granted, || {
            service.fresh_volume(
                &request,
                wiring,
                (&shared, disk),
                (&probed, "lean1", PUBLISHER, false),
            )
        });
        match built {
            Ok((_, volume)) => break volume,
            Err(refusal) => assert!(
                service.served.lock().is_empty(),
                "refused {refusal:?} after {granted} grants, a volume was left in service"
            ),
        }
        granted += 1;
        assert!(granted < 64, "the volume was never built");
    };
    service.retire_served(Some(&built_volume), None);
    assert!(service.served.lock().is_empty());
    drop((built_volume, shared, pin));
    service.retire_unused_devices();
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    server.stop();
}

/// The driver handle of the volume shown at `/Storage/<name>`.
fn served_handle(name: &str) -> DriverHandle {
    let at = Path::parse(&std::format!("/Storage/{name}")).expect("a path");
    LATE_FILESYSTEM
        .vfs()
        .expect("installed")
        .mounts()
        .volumes()
        .expect("volumes")
        .iter()
        .find(|(_, shown)| shown.as_ref() == Some(&at))
        .map(|(volume, _)| volume.driver())
        .expect("the volume is attached")
}

/// The per-scenario facts for [`attach_then_yank`]: the owning task, the
/// endpoint id, the image's minted serial, the shared-region creator, the
/// catalog name, and whether the journal is dirtied before the yank.
struct YankScenario {
    owner: u64,
    endpoint_id: u64,
    serial: u32,
    region_task: u64,
    name: &'static [u8],
    unflushed: Unflushed,
}

/// What a scenario volume holds that its medium never took when it is yanked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Unflushed {
    Nothing,
    /// A write the device took into its cache, which the journal retains.
    DeviceWrite,
}

/// The shared client of a disk the service has connected.
type DeviceClient = alloc::sync::Weak<
    crate::shared_block::SharedBlock<
        crate::block_cache::BlockCache<tairix_kernel_core::fs::blkclient::BlkClient>,
    >,
>;

/// The client of the disk served over `endpoint`, watched without being held.
fn device_client(endpoint: u64) -> DeviceClient {
    let devices = VOLUME_SERVICE.devices.lock();
    let shared = devices
        .iter()
        .find(|slot| slot.endpoint == endpoint)
        .and_then(|slot| slot.connected.as_ref())
        .expect("the disk is connected");
    alloc::sync::Arc::downgrade(&shared.device)
}

/// A volume whose device left holds nothing of it: no served volume, and,
/// once the slots no operation holds are retired, no client of the disk.
fn assert_the_departed_disk_is_let_go(identity: [u8; 16], client: &DeviceClient) {
    assert!(
        VOLUME_SERVICE
            .state
            .lock()
            .iter()
            .filter(|volume| volume.id == identity)
            .all(|volume| volume.served.is_none()),
        "a volume whose device left lets its served volume go"
    );
    VOLUME_SERVICE.retire_unused_devices();
    assert!(
        client.upgrade().is_none(),
        "and with it the departed disk's client"
    );
}

/// One served, attached FAT32 volume for the surprise-removal scenarios,
/// yanked by tearing its endpoint's owner down. Returns the volume's
/// identity after the server thread has ended, its disk's client as it
/// stood before the yank, and a descriptor of its `hello.txt` held across
/// the removal.
fn attach_then_yank(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    scenario: &YankScenario,
) -> ([u8; 16], DeviceClient, Descriptor) {
    let endpoint = register_endpoint(scenario.endpoint_id, scenario.owner);
    let (image, identity) = fat32_image(scenario.serial, b"scenario payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) =
        sharedreg::create(facility, ProcessId(scenario.region_task), 8).expect("region");
    attach_served(
        facility,
        &VolumeAttachRequest {
            endpoint: scenario.endpoint_id,
            window: region,
            first_lba: 0,
            blocks,
            fstype: VolumeFsType::Fat32,
            name: scenario.name,
        },
    )
    .expect("attach scenario volume");
    let name = core::str::from_utf8(scenario.name).expect("ascii name");
    let path = std::format!("/Storage/{name}/hello.txt");
    match scenario.unflushed {
        Unflushed::Nothing => {}
        // Dirty the volume's journal through the production write path.
        Unflushed::DeviceWrite => {
            write_as(0, &path, 0, b"D").expect("write dirties the journal");
        }
    }
    let held = Descriptor::open(0, &path, OpenFlags::READ).expect("a descriptor of the volume");
    let client = device_client(scenario.endpoint_id);
    // Yank the stick: the serving driver dies and the kernel tears its
    // endpoint down, which drives the vanish observer synchronously.
    tairix_kernel_core::callreg::teardown_owned_by(scenario.owner, &ASPACES, &SINK);
    server.stop();
    (identity, client, held)
}

/// Surprise removal with uncommitted writes (`plans/DEVICES.md` D4a): the
/// volume becomes unavailable-dirty — root visible, every operation
/// failing closed, plain detach refused.
fn dirty_surprise_removal_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let (identity, client, held) = attach_then_yank(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1002,
            endpoint_id: 0xB1D0_5E17_0000_0002,
            serial: 0x0D15_C002,
            region_task: 0x70_0003,
            name: b"usb2",
            unflushed: Unflushed::DeviceWrite,
        },
    );
    assert_eq!(
        newest_removal(),
        Some((identity, RemovedWrites::Held)),
        "the removal is recorded, its writes held"
    );
    let mut buf = [0u8; 32];
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::DeviceFault),
        "a descriptor held across the removal answers the device fault while it is away"
    );
    assert_links_and_attributes_fault_on_a_vanished_usb2(&held);
    drop(held);
    assert_the_departed_disk_is_let_go(identity, &client);
    assert_eq!(
        resolved(&identity),
        Some(vec![String::from("Storage"), String::from("usb2")]),
        "an unavailable-dirty volume's durable root stays visible"
    );
    assert_eq!(
        read_as(0, "/Storage/usb2/hello.txt", 0, &mut buf).err(),
        Some(Errno::DeviceFault),
        "new I/O on an unavailable-dirty volume fails closed, cache included"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::DeviceFault),
        "a plain detach never discards the retained set"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Lost,
            },
            &admin()
        ),
        Err(Errno::DeviceFault),
        "nor does one taking the lost, for a volume holding what it retained"
    );
    // The mount snapshot says the volume is unavailable-dirty — never a
    // volume that looks healthy — and still names its identity.
    let record = FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .into_iter()
        .find(|r| r.source_bytes() == b"usb2")
        .expect("the unavailable volume stays in the mount snapshot");
    assert_eq!(record.availability(), MountAvailability::UnavailableDirty);
    assert_eq!(record.volume_id(), identity);
    // The audited force-unmount is the deliberate exit: the retained set
    // is discarded, the root withdrawn, and the mount retracted.
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Force,
            },
            &admin(),
        )
        .expect("force-unmount discards and retracts the unavailable volume");
    assert_eq!(
        VOLUME_FOREST.resolve(&identity),
        None,
        "the force-unmounted identity no longer resolves"
    );
    assert_eq!(
        read_as(0, "/Storage/usb2/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "the force-retracted mount fails closed"
    );
    assert!(
        FS_SERVICE
            .mount_snapshot()
            .expect("snapshot")
            .iter()
            .all(|r| r.source_bytes() != b"usb2"),
        "the force-unmounted volume leaves the mount snapshot"
    );
    assert_eq!(
        newest_removal(),
        Some((identity, RemovedWrites::Held)),
        "a detach is no removal"
    );
    assert_every_attached_volume_is_served();
}

/// The newest removal the volume service lists: the removed volume's identity
/// and what became of its writes.
fn newest_removal() -> Option<([u8; 16], RemovedWrites)> {
    VOLUME_SERVICE
        .removals()
        .expect("the service lists its removals")
        .last()
        .map(|removal| (removal.volume_id(), removal.writes()))
}

/// The link and attribute surfaces of the vanished `usb2` fault like every
/// other operation, attributes reached through `held`, a descriptor kept
/// across the removal. Left at their ABI defaults the stand-in would answer
/// `NotSupported`, reporting a yanked disk as a format that never had links
/// or attributes — a permanent claim about a transient condition.
fn assert_links_and_attributes_fault_on_a_vanished_usb2(held: &Descriptor) {
    let mut buf = [0u8; 32];
    assert_eq!(
        FS_SERVICE
            .readlink(0, &NoCaps, root("/Storage/usb2/hello.txt"))
            .err(),
        Some(Errno::DeviceFault),
        "readlink on a vanished volume is a device fault, not a format limit"
    );
    assert_eq!(
        FS_SERVICE
            .symlink(0, &NoCaps, "hello.txt", root("/Storage/usb2/link"))
            .err(),
        Some(Errno::DeviceFault),
        "symlink on a vanished volume is a device fault, not a format limit"
    );
    assert_eq!(
        FS_SERVICE
            .link(
                0,
                &NoCaps,
                root("/Storage/usb2/hello.txt"),
                root("/Storage/usb2/second"),
                FinalLink::Keep,
            )
            .err(),
        Some(Errno::DeviceFault),
        "link on a vanished volume is a device fault, not a format limit"
    );
    assert_eq!(
        FS_SERVICE
            .attr_get_node(held.handle(), &held.acting(), b"user.k", &mut buf)
            .err(),
        Some(Errno::DeviceFault),
        "an attribute read on a vanished volume is a device fault, not a format limit"
    );
}

/// A volume that leaves leaves the namespace, not only the driver registry:
/// every volume the mount table still holds has a live driver.
fn assert_every_attached_volume_is_served() {
    let volumes = LATE_FILESYSTEM
        .vfs()
        .expect("installed")
        .mounts()
        .volumes()
        .expect("volumes");
    assert!(
        volumes
            .iter()
            .all(|(volume, _)| LATE_FILESYSTEM.driver(volume.driver()).is_ok()),
        "a retracted volume is still attached: {volumes:?}"
    );
}

/// Surprise removal with nothing uncommitted: the volume is simply
/// retracted — no drama.
fn clean_surprise_removal_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let (identity, client, held) = attach_then_yank(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1004,
            endpoint_id: 0xB1D0_5E17_0000_0003,
            serial: 0x0D15_C003,
            region_task: 0x70_0005,
            name: b"usb3",
            unflushed: Unflushed::Nothing,
        },
    );
    assert_eq!(
        newest_removal(),
        Some((identity, RemovedWrites::None)),
        "a clean removal is recorded with nothing lost"
    );
    let mut buf = [0u8; 32];
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::Stale),
        "a descriptor held across a clean removal reaches nothing"
    );
    drop(held);
    assert_the_departed_disk_is_let_go(identity, &client);
    assert_eq!(
        VOLUME_FOREST.resolve(&identity),
        None,
        "a clean surprise removal retracts the durable root"
    );
    assert_eq!(
        read_as(0, "/Storage/usb3/hello.txt", 0, &mut buf).err(),
        Some(Errno::NotFound),
        "the retracted mount fails closed"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotFound),
        "nothing remains to detach"
    );
    assert_every_attached_volume_is_served();
}

/// Pulling a stick that carries two volumes retracts both — they share the
/// one endpoint that vanished — and lets go of what its cache held, so no
/// volume is left over a dead device and none of the medium stays in memory.
fn pulling_a_partitioned_stick_retracts_every_volume_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (first, first_identity) = fat32_image(0x0D15_C010, b"first partition payload");
    let (second, second_identity) = fat32_image(0x0D15_C011, b"second partition payload");
    let extent_blocks = (first.data.len() / BLOCK_SIZE) as u64;
    let mut data = first.data;
    data.extend_from_slice(&second.data);
    let owner = 0x70_1030;
    let endpoint_id = 0xB1D0_5E17_0000_0030_u64;
    let endpoint = register_endpoint(endpoint_id, owner);
    let device = StdArc::new(Mutex::new(ServedDevice::new(RamBlock { data })));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0030), 8).expect("region");
    for (name, first_lba) in [(&b"pull1"[..], 0), (b"pull2", extent_blocks)] {
        attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window: region,
                first_lba,
                blocks: extent_blocks,
                fstype: VolumeFsType::Fat32,
                name,
            },
        )
        .expect("attach a partition");
    }
    assert_volume_reads("/Storage/pull1/hello.txt", b"first partition payload");
    assert_volume_reads("/Storage/pull2/hello.txt", b"second partition payload");
    let before = VOLUME_SERVICE.removals().expect("listed");

    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    server.stop();

    let after = VOLUME_SERVICE.removals().expect("listed");
    let newest = before
        .last()
        .map_or(0, tairix_abi::sysinfo::VolumeRemovalRecord::sequence);
    let added: Vec<_> = after
        .iter()
        .filter(|removal| removal.sequence() > newest)
        .collect();
    let mut removed: Vec<[u8; 16]> = added.iter().map(|removal| removal.volume_id()).collect();
    removed.sort_unstable();
    let mut both = vec![first_identity, second_identity];
    both.sort_unstable();
    assert_eq!(removed, both, "each volume the stick took is recorded once");
    assert_eq!(
        added
            .iter()
            .map(|removal| removal.sequence())
            .collect::<Vec<_>>(),
        [newest + 1, newest + 2],
        "numbered in turn"
    );

    for (identity, path) in [
        (first_identity, "/Storage/pull1/hello.txt"),
        (second_identity, "/Storage/pull2/hello.txt"),
    ] {
        assert_eq!(VOLUME_FOREST.resolve(&identity), None, "{path} retracts");
        let mut buf = [0u8; 8];
        assert_eq!(
            read_as(0, path, 0, &mut buf).err(),
            Some(Errno::NotFound),
            "{path} fails closed"
        );
    }
    assert_every_attached_volume_is_served();
    let cached: Vec<usize> = VOLUME_SERVICE
        .devices
        .lock()
        .iter()
        .filter(|slot| slot.endpoint == endpoint_id)
        .filter_map(|slot| slot.connected.as_ref())
        .map(|shared| {
            let mut held = usize::MAX;
            shared
                .device
                .try_with_device(|cache| held = cache.accounting().total_bytes());
            held
        })
        .collect();
    assert!(
        cached.iter().all(|&held| held == 0),
        "the removed medium's cached blocks are let go at once: {cached:?}"
    );
}

/// Surprise removal while the volume's driver holds a transaction it never
/// published: those writes were acknowledged and never reached the device, so
/// the removal is recorded as the loss it is, never as a clean one. The driver
/// says so in its own replies, which is all the kernel can know of a store it
/// does not hold.
fn an_unpublished_transaction_is_recorded_lost_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let identity = [0xE9; 16];
    let owner = 0x70_1030;
    DEFER.store(true, Ordering::Relaxed);
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0030,
            owner,
            region_task: 0x70_0030,
            name: b"usb9",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice::new(ext4_image(identity)),
    );
    DEFER.store(false, Ordering::Relaxed);
    round.outcome.expect("the volume attaches");
    write_as(0, "/Storage/usb9/hello.txt", 0, b"U")
        .expect("the driver takes the write into its open transaction");
    let held = Descriptor::open(0, "/Storage/usb9/hello.txt", OpenFlags::READ)
        .expect("a descriptor of the volume");
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    round.server.stop();
    assert_eq!(
        resolved(&identity),
        Some(vec![String::from("Storage"), String::from("usb9")]),
        "a volume that lost writes stays visible rather than retracting"
    );
    assert_eq!(
        mount_record(b"usb9").availability(),
        MountAvailability::UnavailableLost
    );
    assert_eq!(
        audited(SURPRISE_REMOVED_LOST, "usb9"),
        vec![Some(String::from("unpublished_writes"))]
    );
    let mut buf = [0u8; 8];
    assert_eq!(held.read(0, &mut buf), Err(Errno::DeviceFault));
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Lost,
            },
            &admin(),
        )
        .expect("taking the lost retracts it, as the audited force");
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::Stale),
        "the force revoked the descriptor held across the removal"
    );
    assert_eq!(
        audited_count(FORCE_UNMOUNTED, "usb9", "revoked_nodes"),
        [Some(1)]
    );
    assert_every_attached_volume_is_served();
}

/// One yank round for the re-insert scenarios: format a FAT32 image
/// carrying `hello.txt`, serve it, attach it under `name`, dirty the
/// journal through the production write path, and yank the serving
/// driver. Returns the volume identity, the image bytes as they stood
/// **before** the dirty write (the state a device that lost its cache
/// presents), the image bytes at yank time, and a descriptor of `hello.txt`
/// held across the removal.
struct YankedRound {
    identity: [u8; 16],
    pristine: Vec<u8>,
    at_yank: Vec<u8>,
    held: Descriptor,
}

fn dirty_yank_round(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    scenario: &YankScenario,
) -> YankedRound {
    dirty_yank_round_stating(window_ptr, facility, scenario, None)
}

/// [`dirty_yank_round`] over a device stating `stated`.
fn dirty_yank_round_stating(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    scenario: &YankScenario,
    stated: Option<BlkDeviceIdentity>,
) -> YankedRound {
    assert_eq!(
        scenario.unflushed,
        Unflushed::DeviceWrite,
        "a re-insert round always dirties the journal"
    );
    let endpoint = register_endpoint(scenario.endpoint_id, scenario.owner);
    let (image, identity) = fat32_image(scenario.serial, b"scenario payload");
    let pristine = image.data.clone();
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice {
        identity: stated,
        ..ServedDevice::new(image)
    }));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) =
        sharedreg::create(facility, ProcessId(scenario.region_task), 8).expect("region");
    attach_served(
        facility,
        &VolumeAttachRequest {
            endpoint: scenario.endpoint_id,
            window: region,
            first_lba: 0,
            blocks,
            fstype: VolumeFsType::Fat32,
            name: scenario.name,
        },
    )
    .expect("attach re-insert round volume");
    let path = std::format!(
        "/Storage/{}/hello.txt",
        core::str::from_utf8(scenario.name).expect("ascii name")
    );
    write_as(0, &path, 0, b"D").expect("write dirties the journal");
    let held = Descriptor::open(0, &path, OpenFlags::READ).expect("a descriptor of the volume");
    tairix_kernel_core::callreg::teardown_owned_by(scenario.owner, &ASPACES, &SINK);
    server.stop();
    let at_yank = device.lock().unwrap().block.data.clone();
    YankedRound {
        identity,
        pristine,
        at_yank,
        held,
    }
}

/// A served, inserted device and its round facts: the device (for image
/// assertions), the server the caller stops to end the round, and the attach
/// outcome.
struct Inserted {
    device: StdArc<Mutex<ServedDevice>>,
    server: StoppableTask,
    outcome: Result<(), Errno>,
}

/// The facts one inserted device is served and attached under.
struct Insertion {
    endpoint_id: u64,
    owner: u64,
    region_task: u64,
    name: &'static [u8],
    fstype: VolumeFsType,
}

/// Serve `device` and attach the volume it holds, as an inserted stick is,
/// its volume then served by its format's driver.
fn insert(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    insertion: &Insertion,
    device: ServedDevice,
) -> Inserted {
    insert_on(window_ptr, facility, (insertion, PUBLISHER), device)
}

/// [`insert`] over the block-service node `node`, whose place in the hardware
/// tree gives the volume its class.
fn insert_on(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    (insertion, node): (&Insertion, u32),
    device: ServedDevice,
) -> Inserted {
    let inserted = insert_unserved_on(window_ptr, facility, (insertion, node), device);
    serve_published(facility, node);
    inserted
}

/// [`insert`], with no driver started for the volume the attach published.
fn insert_unserved(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    insertion: &Insertion,
    device: ServedDevice,
) -> Inserted {
    insert_unserved_on(window_ptr, facility, (insertion, PUBLISHER), device)
}

/// [`insert_unserved`] over the block-service node `node`.
fn insert_unserved_on(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
    (insertion, node): (&Insertion, u32),
    device: ServedDevice,
) -> Inserted {
    let endpoint = register_endpoint(insertion.endpoint_id, insertion.owner);
    let blocks = (device.block.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(device));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) =
        sharedreg::create(facility, ProcessId(insertion.region_task), 8).expect("region");
    let outcome = VOLUME_SERVICE.attach(
        &VolumeAttachRequest {
            endpoint: insertion.endpoint_id,
            window: region,
            first_lba: 0,
            blocks,
            fstype: insertion.fstype,
            name: insertion.name,
        },
        Some(node),
    );
    Inserted {
        device,
        server,
        outcome,
    }
}

/// Verified re-insert (`plans/DEVICES.md` D4c): the device lost its
/// cached writes (the medium is the pre-write image), non-mutation is
/// proven from the evidence window, the device states the identity it
/// stated when the volume was attached, and the retained writes replay — the
/// dirty write is back on the medium and the volume returns to full
/// service under its original mount and published root.
fn verified_reinsert_replays_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let round = dirty_yank_round_stating(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1007,
            endpoint_id: 0xB1D0_5E17_0000_0005,
            serial: 0x0D15_C005,
            region_task: 0x70_0007,
            name: b"usb5",
            unflushed: Unflushed::DeviceWrite,
        },
        UNIT,
    );
    // Re-insert the pre-write image: the device accepted the writes into
    // its volatile cache and lost them with the power.
    let inserted = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0006,
            owner: 0x70_1008,
            region_task: 0x70_0008,
            name: b"usb5",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice {
            identity: UNIT,
            ..ServedDevice::new(RamBlock {
                data: round.pristine,
            })
        },
    );
    inserted.outcome.expect("the re-insert recovers the volume");

    // The volume is back in full service: available, its root published,
    // and the replayed write visible through the production service.
    let record = FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .into_iter()
        .find(|r| r.source_bytes() == b"usb5")
        .expect("the recovered volume appears in the mount snapshot");
    assert_eq!(record.availability(), MountAvailability::Available);
    assert_eq!(record.volume_id(), round.identity);
    assert_eq!(
        resolved(&round.identity),
        Some(vec![String::from("Storage"), String::from("usb5")]),
        "the durable root survived the whole unplug/re-insert cycle"
    );
    let mut buf = [0u8; 32];
    let n = read_as(0, "/Storage/usb5/hello.txt", 0, &mut buf)
        .expect("the recovered volume serves reads");
    assert_eq!(
        &buf[..1],
        b"D",
        "the retained dirty write was replayed onto the medium"
    );
    assert!(n >= 1);
    assert_eq!(
        round.held.read(0, &mut buf),
        Err(Errno::Stale),
        "the volume returned under a fresh registration a held descriptor never reaches"
    );
    // The recovered volume is writable again.
    write_as(0, "/Storage/usb5/hello.txt", 0, b"E").expect("the recovered volume accepts writes");

    // A clean detach ends the round: the replay left nothing uncommitted
    // that a flush cannot commit.
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("the recovered volume detaches cleanly");
    inserted.server.stop();
    assert!(
        inserted.device.lock().unwrap().flushes >= 1,
        "the replay committed the device cache"
    );
}

/// Mutated re-insert (`plans/DEVICES.md` D4c): the medium's evidence
/// window changed while unplugged (a foreign mount touched `FSInfo`), so
/// replay is refused — the volume returns read-only in the
/// recovery-conflict state with the retained set kept; a plain detach
/// stays refused and the audited force-unmount is the exit.
fn mutated_reinsert_conflicts_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let round = dirty_yank_round(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1009,
            endpoint_id: 0xB1D0_5E17_0000_0007,
            serial: 0x0D15_C006,
            region_task: 0x70_0009,
            name: b"usb6",
            unflushed: Unflushed::DeviceWrite,
        },
    );
    // A foreign mount updated the FSInfo free-cluster hint — inside the
    // evidence window, outside the identity.
    let mut mutated = round.at_yank;
    let hint = fsinfo_free_hint(&mutated);
    mutated[hint].copy_from_slice(&1234u32.to_le_bytes());
    let inserted = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0008,
            owner: 0x70_100A,
            region_task: 0x70_000A,
            name: b"usb6",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(RamBlock { data: mutated }),
    );
    inserted
        .outcome
        .expect("the conflicted re-insert still mounts (read-only)");

    // The volume is visible but conflicted: reads serve, writes are
    // refused by the read-only mount, and the snapshot says why.
    let record = FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .into_iter()
        .find(|r| r.source_bytes() == b"usb6")
        .expect("the conflicted volume appears in the mount snapshot");
    assert_eq!(record.availability(), MountAvailability::RecoveryConflict);
    let mut buf = [0u8; 32];
    read_as(0, "/Storage/usb6/hello.txt", 0, &mut buf).expect("the conflicted volume serves reads");
    assert_eq!(round.held.read(0, &mut buf), Err(Errno::Stale));
    assert_eq!(
        write_as(0, "/Storage/usb6/hello.txt", 0, b"X").err(),
        Some(Errno::ReadOnly),
        "the conflicted volume is read-only until acknowledged"
    );
    // The retained set is still held: a plain detach would discard it
    // silently, so it is refused; the audited force is the exit.
    assert_eq!(
        VOLUME_SERVICE.detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Plain,
            },
            &admin()
        ),
        Err(Errno::NotEmpty),
        "a plain detach never discards the conflicted volume's retained set"
    );
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Force,
            },
            &admin(),
        )
        .expect("force-unmount discards and retracts the conflicted volume");
    assert_eq!(VOLUME_FOREST.resolve(&round.identity), None);
    inserted.server.stop();
}

/// A force detach of a **healthy** volume commits cleanly — the flush
/// still runs and nothing is discarded; force only changes the outcome
/// when a clean commit is impossible (`plans/DEVICES.md` D4b).
fn forced_unmount_of_a_healthy_volume_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let endpoint_id = 0xB1D0_5E17_0000_0004_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_1006);
    let (image, identity) = fat32_image(0x0D15_C004, b"healthy force payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0006), 8).expect("region");
    attach_served(
        facility,
        &VolumeAttachRequest {
            endpoint: endpoint_id,
            window: region,
            first_lba: 0,
            blocks,
            fstype: VolumeFsType::Fat32,
            name: b"usb4",
        },
    )
    .expect("attach healthy volume");
    // Dirty the journal so a discard would be observable, then force.
    write_as(0, "/Storage/usb4/hello.txt", 0, b"F").expect("write dirties the journal");
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Force,
            },
            &admin(),
        )
        .expect("a force detach of a healthy volume succeeds");
    server.stop();
    assert!(
        device.lock().unwrap().flushes >= 1,
        "a force detach of a healthy volume still commits the device cache"
    );
    assert_eq!(
        VOLUME_FOREST.resolve(&identity),
        None,
        "the force-detached identity no longer resolves"
    );
}

/// `principal`, as the user at the seat.
fn seated(principal: Principal<'static>) -> Principal<'static> {
    Principal {
        at_seat: true,
        ..principal
    }
}

/// A removable device's volume is the seat user's to eject, as a plain
/// detach and only once nothing holds it open; that authority reaches no
/// other user and no forced detach.
fn the_user_at_the_seat_ejects_a_removable_volume_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let endpoint_id = 0xB1D0_5E17_0000_0087_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_1087);
    let (image, identity) = fat32_image(0x0D15_C087, b"ejected payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0087), 8).expect("region");
    VOLUME_SERVICE
        .attach(
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window: region,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name: b"eject1",
            },
            Some(ON_REMOVABLE_PORT),
        )
        .expect("the stick's volume attaches");
    serve_published(facility, ON_REMOVABLE_PORT);

    let detach = |mode| VolumeDetachRequest {
        volume_id: identity,
        mode,
    };
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(DetachMode::Plain), &member()),
        Err(Errno::PermissionDenied),
        "a user away from the seat may not eject it"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(DetachMode::Force), &seated(member())),
        Err(Errno::PermissionDenied),
        "the seat's authority does not reach a forced detach"
    );
    let held = Descriptor::open(0, "/Storage/eject1/hello.txt", OpenFlags::READ).expect("opens");
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(DetachMode::Plain), &seated(member())),
        Err(Errno::Busy),
        "a volume in use is refused to the seat as to anyone"
    );
    drop(held);
    assert!(audited_levels(EJECTED_AT_SEAT, "eject1").is_empty());
    VOLUME_SERVICE
        .detach(&detach(DetachMode::Plain), &seated(member()))
        .expect("the user at the seat ejects it");
    assert_eq!(
        audited_levels(EJECTED_AT_SEAT, "eject1"),
        [Level::Info],
        "the eject is audited as the seat's"
    );
    assert_eq!(VOLUME_FOREST.resolve(&identity), None);
    server.stop();
    assert!(
        device.lock().unwrap().flushes >= 1,
        "an eject commits the device cache"
    );
}

/// A volume recovered over its re-inserted device takes its class from the
/// port the device came back on, not the one it left: the stand-in answering
/// it until its driver serves it is listed so already, and once served it is
/// the user at the seat's to eject.
fn a_recovered_volume_lists_as_the_port_it_returned_on_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let round = dirty_yank_round_stating(
        window_ptr,
        facility,
        &YankScenario {
            owner: 0x70_1088,
            endpoint_id: 0xB1D0_5E17_0000_0088,
            serial: 0x0D15_C088,
            region_task: 0x70_0088,
            name: b"usb88",
            unflushed: Unflushed::DeviceWrite,
        },
        UNIT,
    );
    assert_eq!(mount_record(b"usb88").class(), VolumeClass::Local);
    let endpoint_id = 0xB1D0_5E17_0000_0089_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_1089);
    let blocks = (round.pristine.len() / BLOCK_SIZE) as u64;
    let pristine = RamBlock {
        data: round.pristine,
    };
    let device = StdArc::new(Mutex::new(ServedDevice {
        identity: UNIT,
        ..ServedDevice::new(pristine)
    }));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0089), 8).expect("region");
    VOLUME_SERVICE
        .attach(
            &VolumeAttachRequest {
                endpoint: endpoint_id,
                window: region,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name: b"usb88",
            },
            Some(ON_REMOVABLE_PORT),
        )
        .expect("the re-insert recovers the volume");
    let standing = mount_record(b"usb88");
    assert_eq!(standing.availability(), MountAvailability::Recovering);
    assert_eq!(
        standing.class(),
        VolumeClass::Removable,
        "the stand-in lists it as the port it came back on"
    );
    serve_published(facility, ON_REMOVABLE_PORT);
    assert_eq!(mount_record(b"usb88").class(), VolumeClass::Removable);
    drop(round.held);
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: round.identity,
                mode: DetachMode::Plain,
            },
            &seated(member()),
        )
        .expect("the user at the seat ejects it");
    server.stop();
}

/// Assert the file on the mounted volume at `path` holds exactly `expected`.
fn assert_volume_reads(path: &str, expected: &[u8]) {
    let mut buf = [0u8; 64];
    let n = read_as(0, path, 0, &mut buf).unwrap_or_else(|err| std::panic!("read {path}: {err:?}"));
    assert_eq!(&buf[..n], expected, "{path}");
}

/// Both mounted siblings of one disk serve, and rewrite, their own extent's
/// bytes: the staging window they share never hands one volume the other's
/// data (`plans/FIX-IO.md` invariant 9).
fn assert_each_sibling_serves_its_own_extent() {
    assert_volume_reads("/Storage/part1/hello.txt", b"first partition payload");
    assert_volume_reads("/Storage/part2/hello.txt", b"second partition payload");

    // Interleaved writes through both mounts stay on their own extents.
    write_as(0, "/Storage/part1/hello.txt", 0, b"1").expect("write the first partition");
    write_as(0, "/Storage/part2/hello.txt", 0, b"2").expect("write the second partition");
    assert_volume_reads("/Storage/part1/hello.txt", b"1irst partition payload");
    assert_volume_reads("/Storage/part2/hello.txt", b"2econd partition payload");
}

/// Two volumes on **one** disk share one block client, and that client is
/// released when the last of them goes (`plans/FIX-IO.md`).
///
/// A disk's volumes are served over one endpoint and one shared data
/// window, and the blkio protocol stages every transfer's bytes in that
/// window. A second client on the same device would therefore be a second
/// concurrent user of the one staging buffer: two transfers in flight
/// would overwrite each other's bytes and hand a reader another extent's
/// data — silent corruption, not a fault. So the service connects the
/// device once and serialises every volume's operations onto it.
///
/// Connecting is the only thing that queries the geometry, so the served
/// device's geometry count *is* the number of clients that ever existed for
/// it: this scenario pins that count rather than racing two mounts and
/// hoping to observe a corruption.
fn sibling_volumes_share_one_client_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    // One disk carrying two distinct FAT32 volumes back to back — the
    // ordinary partitioned stick.
    let (first, first_identity) = fat32_image(0x0D15_C007, b"first partition payload");
    let (second, second_identity) = fat32_image(0x0D15_C008, b"second partition payload");
    let extent_blocks = (first.data.len() / BLOCK_SIZE) as u64;
    let mut data = first.data;
    data.extend_from_slice(&second.data);
    let disk = RamBlock { data };

    let endpoint_id = 0xB1D0_5E17_0000_0007_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_1007);
    let device = StdArc::new(Mutex::new(ServedDevice::new(disk)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0008), 8).expect("region");

    let attach_extent = |name: &'static [u8], first_lba: u64| VolumeAttachRequest {
        endpoint: endpoint_id,
        window: region,
        first_lba,
        blocks: extent_blocks,
        fstype: VolumeFsType::Fat32,
        name,
    };
    attach_served(facility, &attach_extent(b"part1", 0)).expect("attach the first partition");
    attach_served(facility, &attach_extent(b"part2", extent_blocks))
        .expect("attach the second partition");

    assert_eq!(
        device.lock().unwrap().geometries,
        1,
        "both volumes on one disk drive one shared client, not one each"
    );

    assert_each_sibling_serves_its_own_extent();

    // Detaching commits through the same shared client: the device-cache
    // flush no longer opens a client of its own behind the sibling's back.
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: first_identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("detach the first partition");
    assert_eq!(
        device.lock().unwrap().geometries,
        1,
        "the detach-time device flush reuses the shared client"
    );
    // The surviving sibling still serves: retiring one volume never closes
    // a device another volume is still mounted on.
    assert_volume_reads("/Storage/part2/hello.txt", b"2econd partition payload");
    assert_eq!(
        device.lock().unwrap().geometries,
        1,
        "the surviving volume kept the one client, it did not reconnect"
    );

    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: second_identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("detach the second partition");

    // The disk's last volume went, so the shared client was released: a
    // fresh attach connects anew rather than reusing a retired one.
    attach_served(facility, &attach_extent(b"part1", 0)).expect("re-attach the first partition");
    assert_eq!(
        device.lock().unwrap().geometries,
        2,
        "the released client is re-connected, not resurrected"
    );
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: first_identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("detach the re-attached partition");

    server.stop();
}

/// A device whose geometry reply names a storage medium this ABI does not
/// define mounts as *unknown*, and still serves.
///
/// The mount record is what a file manager picks a drive icon from, so
/// answering with a class nobody declared would put a specific medium on
/// screen on the strength of a word the client could not read. Unknown is
/// the honest answer, and it resolves to the generic drive icon. The medium
/// is advisory, so failing to read it never costs the volume its mount.
fn unrecognised_medium_mounts_as_unknown_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C009, b"unclassified payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let endpoint_id = 0xB1D0_5E17_0000_0009_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_1009);
    let device = StdArc::new(Mutex::new(ServedDevice::unclassified(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0009), 8).expect("region");

    attach_served(
        facility,
        &VolumeAttachRequest {
            endpoint: endpoint_id,
            window: region,
            first_lba: 0,
            blocks,
            fstype: VolumeFsType::Fat32,
            name: b"odd1",
        },
    )
    .expect("attach the volume whose class word is unreadable");

    assert_eq!(
        mount_record(b"odd1").medium(),
        None,
        "an unreadable class word is reported unknown, never guessed"
    );
    assert_volume_reads("/Storage/odd1/hello.txt", b"unclassified payload");

    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("detach the volume whose class word is unreadable");

    server.stop();
}

/// A disk that stops answering mid-attach holds up only its own volumes:
/// another disk attaches and serves while the first waits on its device.
///
/// The stalled disk withholds its first answer, the connect's geometry, so
/// no transfer of its own has staged bytes in the one test window the other
/// disk's transfers use.
fn a_device_that_stops_answering_holds_up_no_other_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (stalled_image, stalled_identity) = fat32_image(0x0D15_C040, b"stalled payload");
    let stalled_blocks = (stalled_image.data.len() / BLOCK_SIZE) as u64;
    let stalled_endpoint = 0xB1D0_5E17_0000_0040_u64;
    let (received, has_request) = mpsc::channel();
    let (open_gate, gate) = mpsc::channel();
    let stalled = StdArc::new(Mutex::new(ServedDevice {
        hold_first: Some((received, gate)),
        ..ServedDevice::new(stalled_image)
    }));
    let stalled_server = serve(
        register_endpoint(stalled_endpoint, 0x70_1040),
        Window(window_ptr),
        StdArc::clone(&stalled),
    );
    let (_va, stalled_region) =
        sharedreg::create(facility, ProcessId(0x70_0040), 8).expect("region");
    let stalled_attach = HostBoot::current().spawn(move || {
        attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint: stalled_endpoint,
                window: stalled_region,
                first_lba: 0,
                blocks: stalled_blocks,
                fstype: VolumeFsType::Fat32,
                name: b"stall1",
            },
        )
    });
    has_request
        .recv_timeout(Duration::from_secs(60))
        .expect("the stalled disk holds the attach's first request");

    let (image, identity) = fat32_image(0x0D15_C041, b"healthy payload");
    let blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let endpoint = 0xB1D0_5E17_0000_0041_u64;
    let server = serve(
        register_endpoint(endpoint, 0x70_1041),
        Window(window_ptr),
        StdArc::new(Mutex::new(ServedDevice::new(image))),
    );
    let (_va, region) = sharedreg::create(facility, ProcessId(0x70_0041), 8).expect("region");
    let (attached, outcome) = mpsc::channel();
    let healthy_attach = HostBoot::current().spawn(move || {
        let result = attach_served(
            facility,
            &VolumeAttachRequest {
                endpoint,
                window: region,
                first_lba: 0,
                blocks,
                fstype: VolumeFsType::Fat32,
                name: b"well1",
            },
        );
        attached.send(result).unwrap();
    });
    let healthy = outcome.recv_timeout(Duration::from_secs(60));
    if healthy.is_ok() {
        assert_volume_reads("/Storage/well1/hello.txt", b"healthy payload");
    }
    // Answered whatever happened, so a failure never wedges the suite.
    open_gate.send(()).unwrap();
    assert_eq!(
        healthy,
        Ok(Ok(())),
        "the other disk attached while the stalled one waited on its device"
    );
    healthy_attach.join();
    assert_eq!(
        stalled_attach.join(),
        Ok(()),
        "the stalled disk attaches once it answers"
    );
    assert_volume_reads("/Storage/stall1/hello.txt", b"stalled payload");
    assert_every_attached_volume_is_served();

    for volume_id in [identity, stalled_identity] {
        VOLUME_SERVICE
            .detach(
                &VolumeDetachRequest {
                    volume_id,
                    mode: DetachMode::Plain,
                },
                &admin(),
            )
            .expect("detach");
    }
    for server in [server, stalled_server] {
        server.stop();
    }
}

/// Deterministic entropy for the fixture volume's key hierarchy. The
/// image never leaves this test, so a counter is the right source: a real
/// RNG would make the volume unreproducible for no gain.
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

/// Format a plaintext ARXFS image, as the attach path opens a removable
/// ARXFS volume, carrying one regular file.
fn arxfs_image(payload: &[u8]) -> (RamBlock, [u8; 16]) {
    let mut fs = ARXFS::format(
        RamBlock::new(SECTORS_8MIB),
        ARXFS_INODES,
        Keying::Plaintext,
        &mut FixtureEntropy { next: 1 },
    )
    .expect("format the fixture volume");
    let root = fs.root();
    let file = fs
        .create(
            root,
            b"target.txt",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    fs.write_at(file, 0, payload).expect("write");
    // The volume root must admit the system principal the service calls as,
    // because ARXFS carries its own per-inode records rather than taking a
    // mount template.
    fs.set_security(root, NodeSecurity::new(0o755, 0, 0))
        .expect("root security");
    fs.set_security(file, NodeSecurity::new(0o644, 0, 0))
        .expect("file security");
    fs.flush().expect("commit the fixture");
    let identity = fs.volume_uuid();
    (fs.into_block().expect("the volume closes"), identity)
}

/// Both link kinds, created and read back through the **real** global
/// `FS_SERVICE` over a served, attached ARXFS volume.
///
/// Every other link test in the tree builds a `Vfs` over a driver
/// directly and so never touches the production wrapper chain
/// (`CachedFs` inside `Box<dyn KernelFs>` behind
/// `MountedFilesystemService`). That is exactly how `read_link` /
/// `create_link` / `link` came to sit at their trait defaults in three
/// wrappers at once: the link surface answered "this volume has no links"
/// on every genuinely mounted volume while the whole `posix_fs_suite`
/// link vertical stayed green. This scenario is the one that would have
/// failed.
fn link_round_trip_through_the_real_service_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = arxfs_image(b"link target payload");
    let device_blocks = (image.data.len() / BLOCK_SIZE) as u64;
    let endpoint_id = 0xB1D0_5E17_0000_000A_u64;
    let endpoint = register_endpoint(endpoint_id, 0x70_100A);
    let device = StdArc::new(Mutex::new(ServedDevice::new(image)));
    let server = serve(
        StdArc::clone(&endpoint),
        Window(window_ptr),
        StdArc::clone(&device),
    );
    let (_va, region_id) = sharedreg::create(facility, ProcessId(0x70_200A), 8).expect("region");

    attach_served(
        facility,
        &VolumeAttachRequest {
            endpoint: endpoint_id,
            window: region_id,
            first_lba: 0,
            blocks: device_blocks,
            fstype: VolumeFsType::ARXFS,
            name: b"arx1",
        },
    )
    .expect("attach the ARXFS volume");

    // A symbolic link: created, then read back verbatim.
    FS_SERVICE
        .symlink(0, &NoCaps, "target.txt", root("/Storage/arx1/alias"))
        .expect("symlink through the production service");
    assert_eq!(
        FS_SERVICE
            .readlink(0, &NoCaps, root("/Storage/arx1/alias"))
            .expect("readlink through the production service"),
        String::from("target.txt"),
        "the stored target comes back verbatim through the wrapper chain"
    );
    // Following it reaches the target's bytes, so the link resolves rather
    // than merely existing.
    let mut buf = [0u8; 64];
    let read = read_as(0, "/Storage/arx1/alias", 0, &mut buf).expect("read through the link");
    assert_eq!(&buf[..read], b"link target payload");

    // A hard link: a second name reaching the same node, with the count
    // the format keeps visible through `stat`.
    FS_SERVICE
        .link(
            0,
            &NoCaps,
            root("/Storage/arx1/target.txt"),
            root("/Storage/arx1/second"),
            FinalLink::Keep,
        )
        .expect("link through the production service");
    let original = FS_SERVICE
        .stat(
            0,
            &NoCaps,
            root("/Storage/arx1/target.txt"),
            FinalLink::Keep,
        )
        .expect("stat the first name");
    let second = FS_SERVICE
        .stat(0, &NoCaps, root("/Storage/arx1/second"), FinalLink::Keep)
        .expect("stat the second name");
    assert_eq!(original.id, second.id, "both names reach one node");
    assert_eq!(original.nlink, 2, "the format's own count is carried up");
    assert_eq!(second.nlink, 2);

    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("detach the ARXFS volume");
    server.stop();
}

/// The byte of an ext4 superblock's `s_state` and its "errors detected" bit,
/// and the device block the superblock starts in.
const EXT4_STATE_BYTE: usize = 1024 + 0x3A;
const EXT4_STATE_ERRORS: u8 = 0x02;
const EXT4_SUPERBLOCK_LBA: u64 = (1024 / BLOCK_SIZE) as u64;

/// The top byte of an ext4 superblock's `s_feature_incompat`, whose high bit
/// no ext driver defines.
const EXT4_INCOMPAT_BYTE: usize = 1024 + 0x60 + 3;

/// Format the unjournaled ext4 image `Ext4::format` lays, carrying
/// `hello.txt`.
fn ext4_image(uuid: [u8; 16]) -> RamBlock {
    let mut fs = Ext4::format(RamBlock::new(SECTORS_8MIB), 128, uuid).expect("format");
    let root = fs.root();
    let file = fs
        .create(
            root,
            b"hello.txt",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    fs.write_at(file, 0, b"ext4 payload").expect("write");
    fs.into_block().expect("the volume closes")
}

/// A real `mke2fs` ext2 volume, as the ext driver's own tests keep it.
const EXT2_FIXTURE: &[u8] =
    include_bytes!("../../../drivers/filesystem/ext4/tests/fixtures/ext2.sparse");

/// A real e2fsprogs volume whose root is `0:0` `0755` and whose `/f` is
/// `1000:1000` `0664` under a POSIX ACL: named user 1000 `rw-`, named group
/// 2000 `r--`, owning group `r--`, mask `rw-`.
const EXT_ACL_FIXTURE: &[u8] =
    include_bytes!("../../../drivers/filesystem/ext4/tests/fixtures/acl_block.sparse");

#[path = "../../../drivers/filesystem/ext4/tests/support/sparse.rs"]
mod ext_fixture;

/// Detach the volume `identity` and end its serving round.
fn retire(identity: [u8; 16], mode: DetachMode, round: Inserted) {
    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode,
            },
            &admin(),
        )
        .expect("the volume detaches");
    round.server.stop();
}

/// A second volume asking for a catalog name the first holds is answered
/// "taken" and recorded as such, not as a refused volume, because the volume
/// manager tries its next name on that answer; the first volume is untouched.
/// The answer comes before the second filesystem is opened, so one that would
/// not even mount is still told its name is taken.
fn a_taken_catalog_name_is_answered_as_taken_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C00A, b"first");
    let first = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0010,
            owner: 0x70_1020,
            region_task: 0x70_0020,
            name: b"usb8",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    first.outcome.expect("the first volume attaches");
    let unmountable = RamBlock::new(SECTORS_64MIB);
    let second = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0011,
            owner: 0x70_1021,
            region_task: 0x70_0021,
            name: b"usb8",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(unmountable),
    );
    assert_eq!(second.outcome, Err(Errno::AlreadyExists));
    assert_eq!(
        audited(NAME_TAKEN, "usb8"),
        [None],
        "recorded as a taken name"
    );
    assert!(
        audited(ATTACH_REFUSED, "usb8").is_empty(),
        "a taken name is not a refused volume"
    );
    let mut buf = [0u8; 8];
    let n =
        read_as(0, "/Storage/usb8/hello.txt", 0, &mut buf).expect("the first volume still serves");
    assert_eq!(&buf[..n], b"first");
    retire(identity, DetachMode::Plain, first);
    second.server.stop();
}

/// An ext4 volume carrying errors a checker recorded is attached read-only
/// and the audit names why, so a write reads as a read-only file system and
/// not as a permission the user could be granted.
fn a_volume_its_driver_refuses_to_write_mounts_read_only_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let identity = [0xE4; 16];
    let mut image = ext4_image(identity);
    image.data[EXT4_STATE_BYTE] |= EXT4_STATE_ERRORS;
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0012,
            owner: 0x70_1022,
            region_task: 0x70_0022,
            name: b"ext4ro",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    assert_eq!(
        audited(ATTACHED_READ_ONLY, "ext4ro"),
        [Some(String::from("errors_recorded"))]
    );
    let mut buf = [0u8; 16];
    let n = read_as(0, "/Storage/ext4ro/hello.txt", 0, &mut buf)
        .expect("a read-only volume serves reads");
    assert_eq!(&buf[..n], b"ext4 payload");
    assert_eq!(
        write_as(0, "/Storage/ext4ro/hello.txt", 0, b"X").err(),
        Some(Errno::ReadOnly)
    );
    retire(identity, DetachMode::Plain, round);
}

/// The mount table names the ext generation a volume's features make it, as
/// `mount` reports it, not the driver serving it.
fn an_ext2_volume_mounts_as_ext2_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let image = ext_fixture::sparse(EXT2_FIXTURE);
    let identity = Ext4::open_read_only(RamBlock {
        data: image.clone(),
    })
    .expect("an ext2 volume")
    .volume_uuid();
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0015,
            owner: 0x70_1025,
            region_task: 0x70_0025,
            name: b"ext2vol",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice::new(RamBlock { data: image }),
    );
    round.outcome.expect("the volume attaches");
    assert_eq!(mount_record(b"ext2vol").fstype_bytes(), b"ext2");
    retire(identity, DetachMode::Plain, round);
}

/// An ext volume made elsewhere, served as a removable USB stick, is
/// presented with the ownership it stores — never mapped as an ownerless FAT
/// volume is — so its records reach every caller unchanged, a user who is
/// not its root's owner is refused at its top level, a node made there
/// carries its creator, and `chmod` and `chown` follow the ordinary owner and
/// capability rules.
fn an_ext_volume_keeps_its_on_disk_ownership_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let image = ext_fixture::sparse(EXT_ACL_FIXTURE);
    let identity = Ext4::open_read_only(RamBlock {
        data: image.clone(),
    })
    .expect("an e2fsprogs volume")
    .volume_uuid();
    let removable = BlkMedium::of_transport(BlkTransport::Usb)
        .with_removability(BlkRemovability::Removable(BlkRemovabilityEvidence::Inquiry));
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0016,
            owner: 0x70_1026,
            region_task: 0x70_0026,
            name: b"extown",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice {
            medium: Some(removable),
            ..ServedDevice::new(RamBlock { data: image })
        },
    );
    round.outcome.expect("the volume attaches");
    assert_the_volume_presents_its_records();
    assert_ownership_rules_govern_what_is_made();

    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Plain,
            },
            &admin(),
        )
        .expect("the volume detaches");
    round.server.stop();
    let kept = round.device.lock().unwrap().block.data.clone();
    let mut fs = Ext4::open(RamBlock { data: kept }).expect("the volume reopens");
    let shared = fs.lookup(fs.root(), b"shared").expect("shared");
    let file = fs.lookup(shared, b"mine.txt").expect("mine.txt");
    let stored = fs.security(file).expect("its record");
    assert_eq!(
        (stored.uid, stored.gid, stored.mode),
        (OUTSIDER_UID, STORAGE_GID, 0o600),
        "the medium stores what was made on it"
    );
}

/// The `(uid, gid, mode)` the node at `path` presents to `uid`.
fn owned(uid: u32, path: &str) -> (u32, u32, u32) {
    let stat = FS_SERVICE
        .stat(uid, &NoCaps, root(path), FinalLink::Follow)
        .expect("stat");
    (stat.uid, stat.gid, stat.mode)
}

/// The ACL fixture's records reach every caller as stored, the ACL decides
/// over the mode's group triad, and its root's owner alone makes anything
/// at the top level.
fn assert_the_volume_presents_its_records() {
    assert_eq!(owned(OUTSIDER_UID, "/Storage/extown"), (0, 0, 0o755));
    assert_eq!(
        owned(OUTSIDER_UID, "/Storage/extown/f"),
        (1000, FIXTURE_GID, 0o664)
    );
    let create = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    assert_eq!(
        FS_SERVICE
            .mkdir(MEMBER_UID, &NoCaps, root("/Storage/extown/mine"), new_dir())
            .err(),
        Some(Errno::PermissionDenied),
        "the volume's owner refuses a folder at its top level"
    );
    assert_eq!(
        open_as(MEMBER_UID, "/Storage/extown/mine.txt", create).err(),
        Some(Errno::PermissionDenied),
        "and a file"
    );
    let mut buf = [0u8; 8];
    read_as(GROUP_PEER_UID, "/Storage/extown/f", 0, &mut buf).expect("the owning group reads");
    assert_eq!(
        write_as(GROUP_PEER_UID, "/Storage/extown/f", 0, b"X").err(),
        Some(Errno::PermissionDenied),
        "the ACL's owning-group entry decides, not the mode's group triad"
    );
    write_as(MEMBER_UID, "/Storage/extown/f", 0, b"X").expect("the owner writes");
}

/// A node made on the volume carries its creator, and `chmod` and `chown`
/// follow the owner and capability rules of any volume.
fn assert_ownership_rules_govern_what_is_made() {
    FS_SERVICE
        .mkdir(0, &NoCaps, root("/Storage/extown/shared"), new_dir())
        .expect("the root's owner makes a folder");
    assert_eq!(owned(0, "/Storage/extown/shared").0, 0);
    FS_SERVICE
        .set_mode(
            0,
            &NoCaps,
            root("/Storage/extown/shared"),
            0o777,
            FinalLink::Follow,
        )
        .expect("its owner opens it to everyone");
    let mine = "/Storage/extown/shared/mine.txt";
    let create = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    open_as(MEMBER_UID, mine, create).expect("a member makes a file there");
    let (uid, gid, _) = owned(MEMBER_UID, mine);
    assert_eq!(
        (uid, gid),
        (MEMBER_UID, STORAGE_GID),
        "a new node carries its creator's user and group"
    );
    assert_eq!(
        FS_SERVICE
            .set_mode(OUTSIDER_UID, &NoCaps, root(mine), 0o666, FinalLink::Follow)
            .err(),
        Some(Errno::PermissionDenied),
        "only the owner changes its mode"
    );
    FS_SERVICE
        .set_mode(MEMBER_UID, &NoCaps, root(mine), 0o600, FinalLink::Follow)
        .expect("its owner does");
    assert_eq!(owned(MEMBER_UID, mine).2, 0o600);
    assert_eq!(
        FS_SERVICE
            .set_owner(
                MEMBER_UID,
                &NoCaps,
                root(mine),
                OUTSIDER_UID,
                FS_OWNER_UNCHANGED,
                FinalLink::Follow,
            )
            .err(),
        Some(Errno::PermissionDenied),
        "giving a node away needs the chown authority"
    );
    FS_SERVICE
        .set_owner(
            MEMBER_UID,
            &Chown,
            root(mine),
            OUTSIDER_UID,
            FS_OWNER_UNCHANGED,
            FinalLink::Follow,
        )
        .expect("which grants it");
    assert_eq!(owned(OUTSIDER_UID, mine).0, OUTSIDER_UID);
}

/// A stick pulled mid-commit (`plans/DEVICES.md` D4c): the volume had been
/// marked not clean and the pull came before the commit finished. Once its
/// retained writes are replayed onto the stick its device proves, the volume
/// needs a check, so it returns read-only and the recovery audit says why.
fn a_stick_pulled_mid_commit_returns_read_only_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let identity = [0xE5; 16];
    let owner = 0x70_1023;
    let pulled = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0013,
            owner,
            region_task: 0x70_0023,
            name: b"ext4pull",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice {
            identity: UNIT,
            ..ServedDevice::pulled_after(ext4_image(identity), EXT4_SUPERBLOCK_LBA)
        },
    );
    pulled.outcome.expect("the volume attaches writable");
    assert!(
        audited(ATTACHED_READ_ONLY, "ext4pull").is_empty(),
        "a clean volume attaches writable"
    );
    assert!(
        write_as(0, "/Storage/ext4pull/hello.txt", 0, b"D").is_err(),
        "the pull interrupts the commit"
    );
    tairix_kernel_core::callreg::teardown_owned_by(owner, &ASPACES, &SINK);
    pulled.server.stop();
    let kept = pulled.device.lock().unwrap().block.data.clone();

    let back = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0014,
            owner: 0x70_1024,
            region_task: 0x70_0024,
            name: b"ext4pull",
            fstype: VolumeFsType::Ext4,
        },
        ServedDevice {
            identity: UNIT,
            ..ServedDevice::new(RamBlock { data: kept })
        },
    );
    back.outcome.expect("the re-insert recovers the volume");
    assert_eq!(
        audited(ATTACHED_READ_ONLY, "ext4pull"),
        [Some(String::from("needs_check"))]
    );
    assert_eq!(
        write_as(0, "/Storage/ext4pull/hello.txt", 0, b"X").err(),
        Some(Errno::ReadOnly)
    );
    retire(identity, DetachMode::Plain, back);
}

/// A real `genisoimage` disc with Rock Ridge and Joliet.
const ISO_FIXTURE: &[u8] =
    include_bytes!("../../../drivers/filesystem/iso9660/tests/fixtures/rr-joliet.sparse");

/// An ISO 9660 disc image attaches read-only, the refusal audited as the
/// format's, and serves its files.
fn a_disc_image_attaches_read_only_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let image = ext_fixture::sparse(ISO_FIXTURE);
    let identity = Iso9660::open(RamBlock {
        data: image.clone(),
    })
    .expect("a disc")
    .volume_identity();
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0030,
            owner: 0x70_1030,
            region_task: 0x70_0030,
            name: b"disc",
            fstype: VolumeFsType::Iso9660,
        },
        ServedDevice::new(RamBlock { data: image }),
    );
    round.outcome.expect("the disc attaches");
    assert_eq!(
        audited(ATTACHED_READ_ONLY, "disc"),
        [Some(String::from("format_read_only"))]
    );
    assert_eq!(mount_record(b"disc").fstype_bytes(), b"iso9660");
    assert_volume_reads("/Storage/disc/README.TXT", b"hello\n");
    assert_eq!(
        write_as(0, "/Storage/disc/README.TXT", 0, b"X").err(),
        Some(Errno::ReadOnly)
    );
    retire(identity, DetachMode::Plain, round);
}

/// A UDF volume attaches writable: a file written through the production
/// service reads back.
fn a_udf_volume_attaches_writable_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let options = FormatOptions {
        label: "Exchange",
        revision: 0x0201,
        serial: [4; 8],
        now: tairix_abi::time::Time64::from_secs(1_700_000_000),
    };
    let udf = Udf::format(RamBlock::new(SECTORS_8MIB), &options).expect("formats");
    let identity = udf.volume_identity();
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0031,
            owner: 0x70_1031,
            region_task: 0x70_0031,
            name: b"exchange",
            fstype: VolumeFsType::Udf,
        },
        ServedDevice::new(udf.into_device()),
    );
    round.outcome.expect("the volume attaches");
    assert!(audited(ATTACHED_READ_ONLY, "exchange").is_empty());
    let create = OpenFlags::WRITE.union(OpenFlags::CREATE);
    open_as(0, "/Storage/exchange/note.txt", create).expect("a file is made");
    write_as(0, "/Storage/exchange/note.txt", 0, b"udf payload").expect("and written");
    assert_volume_reads("/Storage/exchange/note.txt", b"udf payload");
    retire(identity, DetachMode::Plain, round);
}

/// An ADFS volume attaches writable through the same path.
fn an_adfs_volume_attaches_writable_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let adfs = Adfs::format(RamBlock::new(1600), Variant::E).expect("formats");
    let identity = adfs.volume_identity();
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0032,
            owner: 0x70_1032,
            region_task: 0x70_0032,
            name: b"acorn",
            fstype: VolumeFsType::Adfs,
        },
        ServedDevice::new(adfs.into_device()),
    );
    round.outcome.expect("the volume attaches");
    let create = OpenFlags::WRITE.union(OpenFlags::CREATE);
    open_as(0, "/Storage/acorn/ReadMe", create).expect("a file is made");
    write_as(0, "/Storage/acorn/ReadMe", 0, b"filecore").expect("and written");
    assert_volume_reads("/Storage/acorn/ReadMe", b"filecore");
    retire(identity, DetachMode::Plain, round);
}

/// What the volume shown at `/Storage/<name>` reports of its space once
/// what it holds is committed.
fn space(name: &str) -> VolumeStats {
    let driver = LATE_FILESYSTEM.driver(served_handle(name)).expect("served");
    let mut fs = driver.lock();
    fs.flush().expect("commits");
    fs.stats().expect("its space")
}

/// A plain detach is refused while a descriptor holds one of the volume's
/// nodes, and changes nothing; a force revokes the descriptor, which then
/// answers stale, never reaching a volume attached under its name since.
fn a_held_descriptor_holds_its_volume_attached_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C070, b"held payload");
    let first = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0070,
            owner: 0x70_1070,
            region_task: 0x70_0070,
            name: b"held1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    first.outcome.expect("the volume attaches");
    let held = Descriptor::open(0, "/Storage/held1/hello.txt", OpenFlags::READ).expect("opens");
    let idle = VolumeDetachRequest {
        volume_id: identity,
        mode: DetachMode::Idle,
    };
    assert_eq!(VOLUME_SERVICE.detach(&idle, &admin()), Err(Errno::Busy));
    assert_eq!(
        audited_levels(DETACH_REFUSED, "held1"),
        [Level::Info],
        "an idle detach that found the volume in use is answered, not a warning"
    );
    let plain = VolumeDetachRequest {
        volume_id: identity,
        mode: DetachMode::Plain,
    };
    assert_eq!(VOLUME_SERVICE.detach(&plain, &admin()), Err(Errno::Busy));
    assert_eq!(
        audited(DETACH_REFUSED, "held1"),
        [
            Some(String::from("nodes_open")),
            Some(String::from("nodes_open"))
        ]
    );
    assert_eq!(
        audited_levels(DETACH_REFUSED, "held1"),
        [Level::Info, Level::Warn],
        "the user's own detach is still a refusal"
    );
    assert_eq!(
        audited_count(DETACH_REFUSED, "held1", "open_nodes"),
        [Some(1), Some(1)]
    );
    let mut buf = [0u8; 16];
    let n = held.read(0, &mut buf).expect("the refusal changed nothing");
    assert_eq!(&buf[..n], b"held payload");

    VOLUME_SERVICE
        .detach(
            &VolumeDetachRequest {
                volume_id: identity,
                mode: DetachMode::Force,
            },
            &admin(),
        )
        .expect("a force detach revokes what is held");
    assert_eq!(held.read(0, &mut buf), Err(Errno::Stale));
    assert_eq!(
        audited(FORCE_UNMOUNTED, "held1"),
        [Some(String::from("nodes_open"))]
    );
    assert_eq!(
        audited_count(FORCE_UNMOUNTED, "held1", "revoked_nodes"),
        [Some(1)]
    );
    first.server.stop();

    let (image, other) = fat32_image(0x0D15_C071, b"other payload");
    let second = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0071,
            owner: 0x70_1071,
            region_task: 0x70_0071,
            name: b"held1",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    second
        .outcome
        .expect("another volume attaches under the name");
    assert_volume_reads("/Storage/held1/hello.txt", b"other payload");
    assert_eq!(
        held.read(0, &mut buf),
        Err(Errno::Stale),
        "a revoked descriptor never reaches the volume attached under its name since"
    );
    drop(held);
    retire(other, DetachMode::Plain, second);
}

/// A descriptor of an ARXFS file stays with the node it opened: a rename,
/// another file under its old name, a link planted there and an unlink move
/// nothing, and the last close frees what the unlink left. Its opener keeps
/// writing a file it owns whatever the mode, while a grant and another
/// principal lose what the mode no longer gives.
fn a_descriptor_stays_with_its_node_scenario(window_ptr: *mut u8, facility: &'static TestFacility) {
    let (image, identity) = arxfs_image(b"original payload");
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0074,
            owner: 0x70_1074,
            region_task: 0x70_0074,
            name: b"arxn",
            fstype: VolumeFsType::ARXFS,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    a_descriptor_follows_its_node_past_its_names("arxn");
    an_unlinked_file_keeps_its_blocks_until_its_last_close("arxn");
    a_chmod_withdraws_what_a_fresh_open_would_be_refused("arxn");
    retire(identity, DetachMode::Plain, round);
}

/// The descriptor of `volume`'s `target.txt` reads and writes the node it
/// opened past a rename, another file taking the name, and a link planted
/// at the name it moved to.
fn a_descriptor_follows_its_node_past_its_names(volume: &str) {
    let at = |name: &str| std::format!("/Storage/{volume}/{name}");
    let rename = |from: &str, to: &str| {
        FS_SERVICE
            .rename(
                0,
                &NoCaps,
                root(&at(from)),
                root(&at(to)),
                RenameFlags::empty(),
                None,
                &|_, _| Ok(()),
            )
            .expect("renames");
    };
    let create = OpenFlags::WRITE.union(OpenFlags::CREATE);
    let mut buf = [0u8; 32];
    let first = Descriptor::open(
        0,
        &at("target.txt"),
        OpenFlags::READ.union(OpenFlags::WRITE),
    )
    .expect("opens");
    rename("target.txt", "moved.txt");
    open_as(0, &at("target.txt"), create).expect("another file takes the name");
    write_as(0, &at("target.txt"), 0, b"replacement").expect("fills it");
    let n = first.read(0, &mut buf).expect("reads");
    assert_eq!(
        &buf[..n],
        b"original payload",
        "it reads the node it opened"
    );
    first.write(0, b"O").expect("writes");
    assert_volume_reads(&at("moved.txt"), b"Original payload");
    assert_volume_reads(&at("target.txt"), b"replacement");

    open_as(0, &at("victim.txt"), create).expect("a victim");
    write_as(0, &at("victim.txt"), 0, b"victim payload").expect("fills it");
    rename("moved.txt", "away.txt");
    FS_SERVICE
        .symlink(0, &NoCaps, "victim.txt", root(&at("moved.txt")))
        .expect("a link planted at the name");
    first.write(0, b"P").expect("writes");
    assert_volume_reads(&at("victim.txt"), b"victim payload");
    assert_volume_reads(&at("away.txt"), b"Priginal payload");
}

/// An unlinked file of `volume` reads whole through its descriptor and keeps
/// its blocks until that descriptor, its last, closes.
fn an_unlinked_file_keeps_its_blocks_until_its_last_close(volume: &str) {
    let at = |name: &str| std::format!("/Storage/{volume}/{name}");
    // Incompressible, so the volume stores as many blocks as the file is long.
    let body: Vec<u8> = (0..(32u64 << 10) / 8)
        .flat_map(|word| {
            SipHash13::hash_bytes(HashSeed::UNKEYED, &word.to_le_bytes()).to_le_bytes()
        })
        .collect();
    open_as(0, &at("big.bin"), OpenFlags::WRITE.union(OpenFlags::CREATE)).expect("creates");
    write_as(0, &at("big.bin"), 0, &body).expect("fills it");
    let big = Descriptor::open(0, &at("big.bin"), OpenFlags::READ).expect("opens");
    let named = space(volume);
    let data = body.len() as u64 / u64::from(named.block_size);
    FS_SERVICE
        .unlink(
            0,
            &NoCaps,
            root(&at("big.bin")),
            UnlinkFlags::empty(),
            None,
            &|_, _| Ok(()),
        )
        .expect("unlinks");
    let mut back = vec![0u8; body.len()];
    assert_eq!(big.read(0, &mut back), Ok(body.len()));
    assert_eq!(
        back, body,
        "an unlinked file still reads through its descriptor"
    );
    assert_eq!(
        big.stat().map(|stat| stat.nlink),
        Ok(0),
        "no name reaches it"
    );
    let held = space(volume).free_blocks;
    assert!(
        held < named.free_blocks + data,
        "nothing came back with the name: {held} free against {}",
        named.free_blocks
    );
    drop(big);
    let after = space(volume).free_blocks;
    assert!(
        after >= held + data,
        "the last close gave its data blocks back: {after} free against {held} + {data}"
    );
}

/// A chmod of `volume`'s files leaves their owner's open descriptors
/// working, and withdraws from a grant and another principal what a fresh
/// open would now be refused.
fn a_chmod_withdraws_what_a_fresh_open_would_be_refused(volume: &str) {
    let at = |name: &str| std::format!("/Storage/{volume}/{name}");
    let mut buf = [0u8; 32];
    let made = Descriptor::open(0, &at("ro.txt"), OpenFlags::WRITE.union(OpenFlags::CREATE))
        .expect("creates");
    FS_SERVICE
        .set_mode(0, &NoCaps, root(&at("ro.txt")), 0o444, FinalLink::Follow)
        .expect("its owner makes it read-only");
    assert_eq!(
        made.write(0, b"still mine"),
        Ok(10),
        "the creating descriptor writes a file its opener owns"
    );
    assert_eq!(
        open_as(0, &at("ro.txt"), OpenFlags::WRITE),
        Err(Errno::PermissionDenied),
        "a fresh open asks the mode"
    );
    drop(made);

    let own = Descriptor::open(0, &at("target.txt"), OpenFlags::READ).expect("its owner opens it");
    let granted = own.granted();
    let other =
        Descriptor::open(MEMBER_UID, &at("target.txt"), OpenFlags::READ).expect("another opens it");
    assert!(granted.read(0, &mut buf).is_ok() && other.read(0, &mut buf).is_ok());
    FS_SERVICE
        .set_mode(
            0,
            &NoCaps,
            root(&at("target.txt")),
            0o000,
            FinalLink::Follow,
        )
        .expect("its owner shuts it");
    assert_eq!(granted.read(0, &mut buf), Err(Errno::PermissionDenied));
    assert_eq!(other.read(0, &mut buf), Err(Errno::PermissionDenied));
    let n = own
        .read(0, &mut buf)
        .expect("the owner's own descriptor keeps reading");
    assert_eq!(&buf[..n], b"replacement");
}

/// A lock is filed under its file's pin, which a write that grows a FAT file
/// across clusters and a rename that moves its entry leave alone: an opener
/// of the renamed file meets the lock the first opener took.
fn a_fat_files_lock_follows_it_through_writes_and_renames_scenario(
    window_ptr: *mut u8,
    facility: &'static TestFacility,
) {
    let (image, identity) = fat32_image(0x0D15_C075, b"lock payload");
    let round = insert(
        window_ptr,
        facility,
        &Insertion {
            endpoint_id: 0xB1D0_5E17_0000_0075,
            owner: 0x70_1075,
            region_task: 0x70_0075,
            name: b"lockfat",
            fstype: VolumeFsType::Fat32,
        },
        ServedDevice::new(image),
    );
    round.outcome.expect("the volume attaches");
    let rw = OpenFlags::READ.union(OpenFlags::WRITE);
    let first = Descriptor::open(0, "/Storage/lockfat/hello.txt", rw).expect("opens");
    let owner = filelock::mint_owner();
    filelock::acquire(&Request {
        file: first.key(),
        owner,
        pid: ProcessId(0x70_0075),
        task: 0x70_0075,
        range: LockRange::WHOLE,
        held: filelock::Held::Exclusive,
        limit: u64::MAX,
        waiting: false,
    })
    .expect("the first opener locks the file");
    first
        .write(0, &[0x4Cu8; 8192])
        .expect("a write grows the file across clusters");
    FS_SERVICE
        .rename(
            0,
            &NoCaps,
            root("/Storage/lockfat/hello.txt"),
            root("/Storage/lockfat/locked.txt"),
            RenameFlags::empty(),
            None,
            &|_, _| Ok(()),
        )
        .expect("renames");
    let second = Descriptor::open(0, "/Storage/lockfat/locked.txt", OpenFlags::READ)
        .expect("opens the renamed file");
    assert_eq!(second.key(), first.key(), "both opens reach one node");
    let conflict = filelock::query(
        second.key(),
        filelock::mint_owner(),
        LockRange::WHOLE,
        filelock::Held::Shared,
    );
    assert_eq!(
        conflict.map(|held| held.owner),
        Some(owner),
        "the first opener's lock stands in the way"
    );
    let _ = filelock::release_owner(owner);
    drop((first, second));
    retire(identity, DetachMode::Plain, round);
}

#[test]
fn an_evidence_window_anywhere_in_an_extent_is_read_as_its_whole_blocks() {
    let request = VolumeAttachRequest {
        endpoint: 1,
        window: 1,
        first_lba: 100,
        blocks: 1000,
        fstype: VolumeFsType::Udf,
        name: b"x",
    };
    let evidence = tairix_fsprobe::Evidence {
        offset: 64 * 2048 + 10,
        len: 4096,
    };
    // 512-byte blocks: from the block the window opens in to the one it
    // closes in, in the device's own block numbers.
    assert_eq!(
        crate::volume_service::evidence_blocks(&request, 512, evidence),
        Some((100 + 256, 9 * 512))
    );
    let past = tairix_fsprobe::Evidence {
        offset: 999 * 512,
        len: 1024,
    };
    assert_eq!(
        crate::volume_service::evidence_blocks(&request, 512, past),
        None
    );
}

/// The application identity the scenarios' network server runs as.
fn smbfs() -> tairix_abi::AppIdentity {
    tairix_abi::AppIdentity::new(
        "org.tairix.smbfs",
        tairix_abi::PublisherId::from_raw([7; 32]),
    )
    .expect("an application identity")
}

/// The lanes the scenarios' servers offer: four, filling one served window.
fn net_lanes() -> tairix_abi::fsserve::Lanes {
    tairix_abi::fsserve::Lanes::new(4, FSSERVE_WINDOW_LEN / 4).expect("lanes")
}

/// A share as an SMB server presents one: `hello.txt`, and no owner recorded
/// for anything.
fn share_fs() -> tairix_kernel_core::fs::memfs::RwMockFs {
    let mut fs = tairix_kernel_core::fs::memfs::RwMockFs::new().with_exact_names();
    let root = fs.root();
    let file = fs
        .create(
            root,
            b"hello.txt",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("a file");
    fs.write_at(file, 0, b"network payload").expect("its body");
    fs.forget_ownership(root);
    fs.forget_ownership(file);
    fs
}

/// A private attach under `name`, bound at `target` when one is given.
fn private_attach<'a>(
    name: &'a str,
    target: Option<&'a str>,
) -> tairix_abi::netattach::NetworkAttach<'a> {
    tairix_abi::netattach::NetworkAttach {
        name: Some(name),
        presentation: tairix_abi::netattach::Presentation::Private,
        read_only: false,
        target,
    }
}

/// A private attach the kernel names.
fn unnamed_attach() -> tairix_abi::netattach::NetworkAttach<'static> {
    tairix_abi::netattach::NetworkAttach {
        name: None,
        presentation: tairix_abi::netattach::Presentation::Private,
        read_only: false,
        target: None,
    }
}

/// The volume a network attach attached, failing the test with whatever it
/// answered instead.
fn network_attached(
    answer: Result<tairix_abi::netattach::NetworkAttachReply, Errno>,
) -> tairix_abi::netattach::AttachReply {
    match answer {
        Ok(tairix_abi::netattach::NetworkAttachReply::Attached(reply)) => reply,
        other => panic!("not attached: {other:?}"),
    }
}

/// The member of the storage group, holding nothing.
fn member() -> Principal<'static> {
    plain(MEMBER_UID, STORAGE_GID)
}

/// The program each network volume is offered for, as `mount` asks `smbfs`
/// for one.
const ASKER: ProcId = ProcId::from_raw([0xA5; 16]);

/// What a [`Gate`] tells the test waiting on it.
enum Arrived {
    /// A call reached the gated server while the gate was shut.
    Call,
    /// The attach the test ran beside the server returned.
    Returned(Result<tairix_abi::netattach::NetworkAttachReply, Errno>),
}

/// A gate a server's answers wait behind: shut, the serve loop reports each
/// call it receives and waits for it to open.
struct Gate {
    shut: Mutex<bool>,
    opened: Condvar,
    arrived: mpsc::Sender<Arrived>,
}

impl Gate {
    /// An open gate that reports through `arrived`.
    fn new(arrived: mpsc::Sender<Arrived>) -> StdArc<Self> {
        StdArc::new(Self {
            shut: Mutex::new(false),
            opened: Condvar::new(),
            arrived,
        })
    }

    fn shut(&self) {
        *self.shut.lock().unwrap() = true;
    }

    fn open(&self) {
        *self.shut.lock().unwrap() = false;
        self.opened.notify_all();
    }

    /// Let a received call through, reporting it and waiting first while the
    /// gate is shut.
    fn pass(&self) {
        let mut shut = self.shut.lock().unwrap();
        if *shut {
            let _ = self.arrived.send(Arrived::Call);
            while *shut {
                shut = self.opened.wait(shut).unwrap();
            }
        }
    }
}

/// What a test server's offer names: its key, the principal and the one
/// process of it the offer is for, and how the volume is shown.
#[derive(Clone, Copy)]
struct Made<'a> {
    key: [u8; 16],
    for_uid: u32,
    for_process: ProcId,
    source: &'a str,
    label: &'a str,
    /// The server process offering it, or a fresh one.
    server: Option<u64>,
}

/// A network filesystem server, as `smbfs` runs: the volume it offered, and
/// the task answering its lanes until its endpoint goes.
struct NetServer {
    owner: u64,
    offer: tairix_abi::netattach::OfferId,
    endpoint: StdArc<CallEndpoint>,
    host: &'static ServedHost<DriverClock>,
    server: Option<StoppableTask>,
}

impl NetServer {
    /// Offer `fs`, shown as `source` and labelled with its share as `smbfs`
    /// labels one, to `for_uid` under `key`, and serve it.
    fn offer(
        facility: &'static TestFacility,
        key: [u8; 16],
        for_uid: u32,
        source: &str,
        fs: tairix_kernel_core::fs::memfs::RwMockFs,
    ) -> Self {
        let share = source.rsplit('/').next().unwrap_or_default();
        Self::offer_with(facility, key, for_uid, source, share, fs, None)
    }

    /// [`Self::offer`] labelled `label`, each call answered only as `gate`
    /// lets it through.
    fn offer_with(
        facility: &'static TestFacility,
        key: [u8; 16],
        for_uid: u32,
        source: &str,
        label: &str,
        fs: tairix_kernel_core::fs::memfs::RwMockFs,
        gate: Option<StdArc<Gate>>,
    ) -> Self {
        let made = Made {
            key,
            for_uid,
            for_process: ASKER,
            source,
            label,
            server: None,
        };
        Self::try_offer(facility, &made, fs, gate).expect("offered")
    }

    /// Offer `fs` as `made` says, each call answered only as `gate` lets it
    /// through, or the kernel's refusal of the offer.
    fn try_offer(
        facility: &'static TestFacility,
        made: &Made<'_>,
        fs: tairix_kernel_core::fs::memfs::RwMockFs,
        gate: Option<StdArc<Gate>>,
    ) -> Result<Self, Errno> {
        let Made {
            key,
            for_uid,
            for_process,
            source,
            label,
            server,
        } = *made;
        let owner = server.unwrap_or_else(|| NEXT_DRIVER.fetch_add(1, Ordering::Relaxed));
        let lanes = net_lanes();
        let creator = TaskCapabilities::derive(
            ProcessId(owner),
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            &SINK,
        )
        .expect("derived");
        let endpoint = StdArc::new(
            CallEndpoint::create_served(
                EndpointId(mint_served_endpoint().expect("an endpoint id")),
                &creator,
                CallEndpointLimits {
                    max_request: u32::try_from(FSSERVE_REQUEST_MAX).unwrap(),
                    max_reply: u32::try_from(FSSERVE_REPLY_MAX).unwrap(),
                    per_sender: LANE_ENDPOINT_DEPTH,
                },
                tairix_abi::RLIMIT_INFINITY,
                &SINK,
            )
            .expect("a served endpoint"),
        );
        tairix_kernel_core::callreg::register(StdArc::clone(&endpoint), &SINK)
            .expect("register the served endpoint");
        let (va, region) = sharedreg::create(facility, ProcessId(owner), SERVED_WINDOW_PAGES)
            .expect("a data window");
        let window = sharedreg::kernel_hold(facility, region).expect("held");
        let bytes = facility.mapped(va);
        let id = tairix_kernel_core::fs::served::mint_offer().expect("an offer id");
        let app = smbfs();
        let offer = tairix_abi::netattach::NetworkOffer {
            serve: tairix_abi::fsserve::ServeOffer {
                root: fs.root(),
                name_matching: fs.name_matching(),
                node_identity: fs.node_identity(),
                attrs: false,
                title: false,
                title_apart: false,
                write_refusal: None,
                format: tairix_abi::volume::FormatName::Smb3,
            },
            for_uid,
            for_process,
            key,
            lanes,
            source,
            label,
        };
        let channel = ServeChannel {
            endpoint: StdArc::clone(&endpoint),
            window,
        };
        if let Err(refused) = VOLUME_SERVICE.offer(
            &OfferingServer {
                process: owner,
                app: &app,
            },
            &offer,
            id,
            channel,
        ) {
            tairix_kernel_core::callreg::take_down(endpoint.id(), &SINK);
            return Err(refused);
        }
        let host: &'static ServedHost<DriverClock> =
            tairix_kernel_core::forever(Box::new(ServedHost::new(DriverClock { defer: false })));
        let calls = StdArc::clone(&endpoint);
        let server = HostBoot::current().spawn_until_stopped(move |stopped| {
            let mut server = Server::new(fs, host).expect("a server");
            let mut reply = vec![0u8; FSSERVE_REPLY_MAX];
            let mut answer = |call: &ReceivedCall, reply: &mut [u8]| {
                if let Some(gate) = &gate {
                    gate.pass();
                }
                // SAFETY: the window is a leaked `FSSERVE_WINDOW_LEN`-byte
                // buffer alive for the process, and each lane leaves its span
                // alone while a call it posted is in service.
                let window =
                    unsafe { core::slice::from_raw_parts_mut(bytes.ptr(), FSSERVE_WINDOW_LEN) };
                server.answer(&call.request, window, reply)
            };
            while serve_next(&calls, &mut reply, &SINK, stopped, &mut answer).is_ok() {}
        });
        Ok(Self {
            owner,
            offer: id,
            endpoint,
            host,
            server: Some(server),
        })
    }

    /// Wait for the server to see its endpoint go.
    fn join(&mut self) {
        if let Some(server) = self.server.take() {
            server.join();
        }
    }

    /// The server process ends, taking its endpoint, as a crash would.
    fn exit(mut self) {
        tairix_kernel_core::callreg::teardown_owned_by(self.owner, &ASPACES, &SINK);
        if let Some(server) = self.server.take() {
            server.stop();
        }
    }
}

/// The service's network-volume event ids.
const NETWORK_ATTACH_REFUSED: u32 = 4302;
const NETWORK_DETACH_REFUSED: u32 = 4304;
const NETWORK_VOLUME_RETIRED: u32 = 4305;

/// An offer is attached by the one program it is for: to another
/// principal's, or another program of its own principal's, it does not exist.
fn an_offer_is_attached_by_the_program_it_is_for_alone_scenario(facility: &'static TestFacility) {
    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-ask",
        MEMBER_UID,
        "//nas/asked",
        share_fs(),
    );
    let attach = unnamed_attach();
    for (principal, process, said) in [
        (
            plain(OUTSIDER_UID, OUTSIDER_UID),
            ASKER,
            "an offer is no one else's to attach, nor to learn of",
        ),
        (
            member(),
            ProcId::from_raw([0x5A; 16]),
            "nor another program of the same principal's",
        ),
    ] {
        assert_eq!(
            VOLUME_SERVICE.attach_offered(&principal, process, server.offer, &attach),
            Err(Errno::NotFound),
            "{said}"
        );
    }
    let reply =
        network_attached(VOLUME_SERVICE.attach_offered(&member(), ASKER, server.offer, &attach));
    VOLUME_SERVICE
        .detach(&detach_of(reply.volume_id), &member())
        .expect("detach");
    server.join();
}

fn a_network_volume_is_attached_by_its_principal_alone_scenario(facility: &'static TestFacility) {
    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-one",
        MEMBER_UID,
        "//nas/one",
        share_fs(),
    );
    let attach = private_attach("share", None);
    let reply =
        network_attached(VOLUME_SERVICE.attach_offered(&member(), ASKER, server.offer, &attach));
    assert_eq!(reply.name(), "share");
    assert_eq!(
        VOLUME_SERVICE.attach_offered(&member(), ASKER, server.offer, &attach),
        Err(Errno::AlreadyExists),
        "an offer is attached once"
    );
    let record = mount_record(b"//nas/one");
    assert_eq!(record.owner(), Some(MEMBER_UID));
    assert_eq!(record.class(), tairix_abi::sysinfo::VolumeClass::Network);
    assert_eq!(
        record.flags(),
        tairix_abi::driver::filesystem::MountFlags::NOEXEC
    );
    assert_eq!(record.volume_id(), reply.volume_id);
    let mut buf = [0u8; 32];
    let n = read_as(MEMBER_UID, "/Storage/share/hello.txt", 0, &mut buf).expect("reads");
    assert_eq!(&buf[..n], b"network payload");
    assert_eq!(
        read_as(OUTSIDER_UID, "/Storage/share/hello.txt", 0, &mut buf),
        Err(Errno::PermissionDenied),
        "a private volume is its principal's alone"
    );
    let alive = tairix_abi::netattach::FsserveCtl::Alive;
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(server.owner, server.offer, alive),
        Ok(())
    );
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(server.owner + 1, server.offer, alive),
        Err(Errno::NotFound),
        "only the server that made an offer speaks for it"
    );

    let mut second = NetServer::offer(
        facility,
        *b"scenario-key-two",
        MEMBER_UID,
        "//nas/two",
        share_fs(),
    );
    assert_eq!(
        VOLUME_SERVICE.attach_offered(&member(), ASKER, second.offer, &attach),
        Ok(tairix_abi::netattach::NetworkAttachReply::NameRefused(
            Errno::AlreadyExists
        )),
        "a chosen name is given exactly or not at all"
    );
    assert_eq!(
        audited(NETWORK_ATTACH_REFUSED, "share"),
        vec![Some(String::from("name_in_use"))]
    );
    let again = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        second.offer,
        &unnamed_attach(),
    ));
    assert_eq!(again.name(), "two", "named from its label");

    let detach = |volume_id| VolumeDetachRequest {
        volume_id,
        mode: DetachMode::Plain,
    };
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(reply.volume_id), &plain(OUTSIDER_UID, OUTSIDER_UID)),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        audited(NETWORK_DETACH_REFUSED, "share"),
        vec![Some(String::from("not_owner"))]
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(reply.volume_id), &member()),
        Ok(())
    );
    server.join();
    assert!(!tairix_kernel_core::callreg::contains(server.endpoint.id()));
    assert_eq!(VOLUME_FOREST.resolve(&reply.volume_id), None);
    assert_eq!(
        read_as(MEMBER_UID, "/Storage/share/hello.txt", 0, &mut buf),
        Err(Errno::NotFound)
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(again.volume_id), &admin()),
        Ok(()),
        "the mount authority detaches anyone's"
    );
    second.join();
}

/// An attach naming no volume is named from the share's label, else its
/// source, as the policy names a disk; a chosen name outside the policy's
/// grammar is refused, and a refused name leaves the offer to be attached
/// again.
fn a_network_volume_is_named_from_its_label_scenario(facility: &'static TestFacility) {
    let mut first = NetServer::offer(
        facility,
        *b"scenario-key-hp1",
        MEMBER_UID,
        "//nas/Holiday Photos",
        share_fs(),
    );
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        first.offer,
        &unnamed_attach(),
    ));
    assert_eq!(reply.name(), "holiday-photos");
    let mut twin = NetServer::offer(
        facility,
        *b"scenario-key-hp2",
        MEMBER_UID,
        "//other/Holiday Photos",
        share_fs(),
    );
    for refused in ["Holiday Photos", "network_1a2b", "storage", ""] {
        assert_eq!(
            VOLUME_SERVICE.attach_offered(
                &member(),
                ASKER,
                twin.offer,
                &private_attach(refused, None)
            ),
            Ok(tairix_abi::netattach::NetworkAttachReply::NameRefused(
                Errno::OutOfRange
            )),
            "{refused:?} is no name a volume may be given"
        );
    }
    let twin_reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        twin.offer,
        &unnamed_attach(),
    ));
    assert!(
        twin_reply.name().starts_with("holiday-photos_"),
        "{}",
        twin_reply.name()
    );
    let mut unlabelled = NetServer::offer_with(
        facility,
        *b"scenario-key-hp3",
        MEMBER_UID,
        "//nas/ünï",
        "",
        share_fs(),
        None,
    );
    let unlabelled_reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        unlabelled.offer,
        &unnamed_attach(),
    ));
    assert_eq!(
        unlabelled_reply.name(),
        "nas-n",
        "no label, so named from the source"
    );
    for (server, volume) in [
        (&mut first, reply.volume_id),
        (&mut twin, twin_reply.volume_id),
        (&mut unlabelled, unlabelled_reply.volume_id),
    ] {
        VOLUME_SERVICE
            .detach(&detach_of(volume), &member())
            .expect("detach");
        server.join();
    }
}

/// A server abandons an offer no one attached, but never one attached.
fn an_offer_is_abandoned_only_unattached_scenario(facility: &'static TestFacility) {
    use tairix_abi::netattach::FsserveCtl;
    let mut unattached = NetServer::offer(
        facility,
        *b"scenario-key-ab1",
        MEMBER_UID,
        "//nas/abandoned",
        share_fs(),
    );
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(unattached.owner + 1, unattached.offer, FsserveCtl::Abandon),
        Err(Errno::NotFound),
        "only the server that made an offer gives it up"
    );
    assert_eq!(
        VOLUME_SERVICE.while_share_held(unattached.offer, || {
            VOLUME_SERVICE.offer_ctl(unattached.owner, unattached.offer, FsserveCtl::Abandon)
        }),
        Err(Errno::Busy),
        "an offer an attach holds is not taken from under it"
    );
    assert_eq!(
        audited(NETWORK_VOLUME_RETIRED, "//nas/abandoned"),
        vec![Some(String::from("abandoned"))],
        "but is abandoned as that attach lets it go untaken"
    );
    assert_eq!(
        VOLUME_SERVICE.attach_offered(&member(), ASKER, unattached.offer, &unnamed_attach()),
        Err(Errno::NotFound),
        "an abandoned offer is gone"
    );
    unattached.join();
    assert!(
        !tairix_kernel_core::callreg::contains(unattached.endpoint.id()),
        "and its endpoint with it"
    );

    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-ab2",
        MEMBER_UID,
        "//nas/kept",
        share_fs(),
    );
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &unnamed_attach(),
    ));
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(server.owner, server.offer, FsserveCtl::Abandon),
        Err(Errno::Busy),
        "an attached volume is detached, never abandoned"
    );
    let mut buf = [0u8; 32];
    assert!(read_as(MEMBER_UID, "/Storage/kept/hello.txt", 0, &mut buf).is_ok());
    VOLUME_SERVICE
        .detach(&detach_of(reply.volume_id), &member())
        .expect("detach");
    server.join();
}

/// An offer abandoned while its attach holds it is retired as that attach
/// lets it go, unless the attach took it.
fn an_offer_abandoned_during_its_attach_scenario(facility: &'static TestFacility) {
    let mut outer_fs = share_fs();
    let root = outer_fs.root();
    let directory = NodeSecurity::new(0o755, 0, 0);
    let empty = outer_fs
        .create(root, b"empty", NodeKind::Directory, &directory)
        .expect("a directory");
    let full = outer_fs
        .create(root, b"full", NodeKind::Directory, &directory)
        .expect("a directory");
    let inside = outer_fs
        .create(
            full,
            b"inside",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("a file in it");
    for node in [empty, full, inside] {
        outer_fs.forget_ownership(node);
    }
    let (arrived, arrivals) = mpsc::channel();
    let gate = Gate::new(arrived.clone());
    let mut outer = NetServer::offer_with(
        facility,
        *b"scenario-key-abo",
        MEMBER_UID,
        "//nas/abandonouter",
        "abandonouter",
        outer_fs,
        Some(StdArc::clone(&gate)),
    );
    let outer_share = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        outer.offer,
        &private_attach("abandonouter", None),
    ));
    for each in [
        (
            *b"scenario-key-ab3",
            "abandonkept",
            "/Storage/abandonouter/empty",
            true,
        ),
        (
            *b"scenario-key-ab4",
            "abandonfull",
            "/Storage/abandonouter/full",
            false,
        ),
    ] {
        abandoned_while_attaching(facility, each, &gate, (&arrived, &arrivals));
    }
    VOLUME_SERVICE
        .detach(&detach_of(outer_share.volume_id), &member())
        .expect("detach");
    outer.join();
}

/// A process has at most `OFFERS_PER_PROCESS` offers waiting for it: a
/// server cannot hold the kernel's endpoints and windows without limit for a
/// process that never attaches, and an attach frees its offer's place.
fn offers_waiting_for_one_process_are_bounded_scenario(facility: &'static TestFacility) {
    use tairix_abi::netattach::{FsserveCtl, OFFERS_PER_PROCESS};
    const WAITER: ProcId = ProcId::from_raw([0xB7; 16]);
    let server = NEXT_DRIVER.fetch_add(1, Ordering::Relaxed);
    let made = |at: usize, source| {
        let mut key = *b"scenario-key-ow0";
        key[15] = b'a' + u8::try_from(at).expect("a small index");
        Made {
            key,
            for_uid: MEMBER_UID,
            for_process: WAITER,
            source,
            label: "waiting",
            server: Some(server),
        }
    };
    let mut waiting: Vec<NetServer> = (0..OFFERS_PER_PROCESS)
        .map(|at| NetServer::try_offer(facility, &made(at, "//nas/waiting"), share_fs(), None))
        .collect::<Result<_, _>>()
        .expect("offers up to the bound are made");
    let past = made(OFFERS_PER_PROCESS, "//nas/past");
    assert_eq!(
        NetServer::try_offer(facility, &past, share_fs(), None).err(),
        Some(Errno::LimitExceeded)
    );
    // The bound is each server's: one cannot fill another's room.
    let mut elsewhere = made(OFFERS_PER_PROCESS + 1, "//other/share");
    elsewhere.server = None;
    let mut other =
        NetServer::try_offer(facility, &elsewhere, share_fs(), None).expect("another server's");
    VOLUME_SERVICE
        .offer_ctl(other.owner, other.offer, FsserveCtl::Abandon)
        .expect("abandoned");
    other.join();
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        WAITER,
        waiting[0].offer,
        &private_attach("waiting", None),
    ));
    let mut later =
        NetServer::try_offer(facility, &past, share_fs(), None).expect("an attach frees a place");
    for server in waiting.iter().skip(1).chain(core::iter::once(&later)) {
        VOLUME_SERVICE
            .offer_ctl(server.owner, server.offer, FsserveCtl::Abandon)
            .expect("abandoned");
    }
    VOLUME_SERVICE
        .detach(&detach_of(reply.volume_id), &member())
        .expect("detach");
    for server in &mut waiting {
        server.join();
    }
    later.join();
}

/// A name taken is told apart by type, not by a cause's spelling: whether the
/// name asked for is taken or every name the policy gives is, the refusal is
/// the one a caller answers in band; any other refusal passes through whole.
#[test]
fn every_name_taken_is_told_apart_from_any_other_refusal() {
    use crate::volume_service::{show_named, Naming, Refused};
    use tairix_fsprobe::name::NameBase;
    let naming = |asked| Naming {
        asked,
        base: NameBase::served(b"photos", b"//nas/photos"),
        identity: [7; 16],
    };
    let mut tried = 0;
    assert_eq!(
        show_named(naming(None), |_| {
            tried += 1;
            Ok(false)
        }),
        Err(Refused::NameInUse)
    );
    assert!(tried > 1, "every name the policy gives was tried");
    assert_eq!(
        show_named(naming(Some("photos")), |_| Ok(false)),
        Err(Refused::NameInUse)
    );
    assert_eq!(
        show_named(naming(None), |_| Err(("mount_refused", Errno::Busy))),
        Err(Refused::Because("mount_refused", Errno::Busy))
    );
    assert_eq!(
        Refused::NameInUse.parts(),
        ("name_in_use", Errno::AlreadyExists)
    );
}

/// A process's end retires every offer still waiting for it: none is left
/// for an attach no one can make.
///
/// Regression: only the server's own abandon retired an offer, so one whose
/// server never sent it stayed held after its process ended.
fn offers_waiting_for_a_process_go_with_it_scenario(facility: &'static TestFacility) {
    const GONE: ProcId = ProcId::from_raw([0xB8; 16]);
    let made = Made {
        key: *b"scenario-key-gn0",
        for_uid: MEMBER_UID,
        for_process: GONE,
        source: "//nas/gone",
        label: "gone",
        server: None,
    };
    let mut server = NetServer::try_offer(facility, &made, share_fs(), None).expect("offered");
    VOLUME_SERVICE.process_ended(GONE);
    assert_eq!(
        VOLUME_SERVICE
            .attach_offered(&member(), GONE, server.offer, &private_attach("gone", None))
            .err(),
        Some(Errno::NotFound),
        "retired with its process"
    );
    server.join();
}

/// One attach an abandon arrives during, as
/// [`an_offer_abandoned_during_its_attach_scenario`] runs it: the attach of
/// `name` at `target`, held at its bind by `gate`, takes the offer where
/// `taken` says it does.
fn abandoned_while_attaching(
    facility: &'static TestFacility,
    (key, name, target, taken): ([u8; 16], &'static str, &'static str, bool),
    gate: &StdArc<Gate>,
    (arrived, arrivals): (&mpsc::Sender<Arrived>, &mpsc::Receiver<Arrived>),
) {
    use tairix_abi::netattach::{FsserveCtl, NetworkAttachReply};
    let source = std::format!("//nas/{name}");
    let mut server = NetServer::offer(facility, key, MEMBER_UID, &source, share_fs());
    gate.shut();
    let offer = server.offer;
    let returned = arrived.clone();
    let attaching = HostBoot::current().spawn(move || {
        let answer = VOLUME_SERVICE.attach_offered(
            &member(),
            ASKER,
            offer,
            &private_attach(name, Some(target)),
        );
        let _ = returned.send(Arrived::Returned(answer));
    });
    assert!(
        matches!(arrivals.recv(), Ok(Arrived::Call)),
        "the attach holds the offer at its bind"
    );
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(server.owner, offer, FsserveCtl::Abandon),
        Err(Errno::Busy),
        "an offer an attach holds is not taken from under it"
    );
    gate.open();
    let Ok(Arrived::Returned(answer)) = arrivals.recv() else {
        std::panic!("the attach returned");
    };
    attaching.join();
    if taken {
        let reply = network_attached(answer);
        let mut buf = [0u8; 32];
        assert!(
            read_as(
                MEMBER_UID,
                &std::format!("/Storage/{name}/hello.txt"),
                0,
                &mut buf
            )
            .is_ok(),
            "the attach took it"
        );
        assert!(audited(NETWORK_VOLUME_RETIRED, &source).is_empty());
        VOLUME_SERVICE
            .detach(&detach_of(reply.volume_id), &member())
            .expect("detach");
    } else {
        assert_eq!(
            answer,
            Ok(NetworkAttachReply::TargetRefused(Errno::NotEmpty))
        );
        assert_eq!(
            audited(NETWORK_VOLUME_RETIRED, &source),
            vec![Some(String::from("abandoned"))],
            "retired as the attach let it go untaken"
        );
        assert_eq!(
            VOLUME_SERVICE.attach_offered(&member(), ASKER, offer, &unnamed_attach()),
            Err(Errno::NotFound)
        );
    }
    server.join();
}

/// A target that cannot be bound leaves the offer to be attached again, and
/// shows nothing meanwhile.
fn a_target_that_cannot_be_bound_leaves_the_offer_scenario(facility: &'static TestFacility) {
    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-3rd",
        MEMBER_UID,
        "//nas/three",
        share_fs(),
    );
    assert_eq!(
        VOLUME_SERVICE.attach_offered(
            &member(),
            ASKER,
            server.offer,
            &private_attach("third", Some("/Users/member/nas"))
        ),
        Ok(tairix_abi::netattach::NetworkAttachReply::TargetRefused(
            Errno::NotFound
        ))
    );
    assert!(FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .iter()
        .all(|record| record.source_bytes() != b"//nas/three"));
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &private_attach("third", None),
    ));
    VOLUME_SERVICE
        .detach(&detach_of(reply.volume_id), &member())
        .expect("detach");
    server.join();
}

fn a_network_volume_is_presented_as_its_principal_may_ask_scenario(
    facility: &'static TestFacility,
) {
    use tairix_abi::netattach::{NetworkAttach, Presentation};
    let holder = Principal {
        uid: MEMBER_UID,
        gid: STORAGE_GID,
        caps: &MountAuthority,
        at_seat: false,
    };
    let stat = |uid| {
        FS_SERVICE
            .stat(
                uid,
                &NoCaps,
                root("/Storage/shown/hello.txt"),
                FinalLink::Follow,
            )
            .map(|stat| (stat.mode & 0o7777, stat.uid, stat.gid))
    };
    let explicit = Presentation::Explicit {
        uid: OUTSIDER_UID,
        gid: OUTSIDER_UID,
        dir_mode: 0o750,
        file_mode: 0o640,
    };
    // Each presentation is reached by the principal it admits, and refused to
    // the one it does not.
    for (presentation, admitted, refused, shown) in [
        (
            Presentation::Shared,
            MEMBER_UID,
            OUTSIDER_UID,
            (0o660, 0, STORAGE_GID),
        ),
        (
            explicit,
            OUTSIDER_UID,
            MEMBER_UID,
            (0o640, OUTSIDER_UID, OUTSIDER_UID),
        ),
    ] {
        let mut server = NetServer::offer(
            facility,
            *b"scenario-key-pre",
            MEMBER_UID,
            "//nas/pres",
            share_fs(),
        );
        let asked = NetworkAttach {
            name: Some("shown"),
            presentation,
            read_only: true,
            target: None,
        };
        assert_eq!(
            VOLUME_SERVICE.attach_offered(&member(), ASKER, server.offer, &asked),
            Err(Errno::PermissionDenied),
            "only the mount authority shows a volume to others"
        );
        let reply =
            network_attached(VOLUME_SERVICE.attach_offered(&holder, ASKER, server.offer, &asked));
        assert_eq!(stat(admitted), Ok(shown));
        assert_eq!(stat(refused), Err(Errno::PermissionDenied));
        assert_eq!(
            write_as(admitted, "/Storage/shown/hello.txt", 0, b"x"),
            Err(Errno::ReadOnly),
            "narrowed to read-only"
        );
        VOLUME_SERVICE
            .detach(
                &VolumeDetachRequest {
                    volume_id: reply.volume_id,
                    mode: DetachMode::Plain,
                },
                &holder,
            )
            .expect("detach");
        server.join();
    }
    assert!(audited(NETWORK_ATTACH_REFUSED, "shown")
        .iter()
        .all(|cause| cause.as_deref() == Some("presentation_refused")));
}

fn a_network_volume_leaves_with_its_server_scenario(facility: &'static TestFacility) {
    // An offer no one attached goes with its server.
    let unattached = NetServer::offer(
        facility,
        *b"scenario-key-off",
        MEMBER_UID,
        "//nas/off",
        share_fs(),
    );
    let offer = unattached.offer;
    unattached.exit();
    assert_eq!(
        VOLUME_SERVICE.attach_offered(&member(), ASKER, offer, &private_attach("off", None)),
        Err(Errno::NotFound)
    );

    // An attached one holding nothing unpublished leaves the namespace.
    let server = NetServer::offer(
        facility,
        *b"scenario-key-ext",
        MEMBER_UID,
        "//nas/exit",
        share_fs(),
    );
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &private_attach("exit", None),
    ));
    server.exit();
    assert!(FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .iter()
        .all(|record| record.source_bytes() != b"//nas/exit"));
    assert_eq!(VOLUME_FOREST.resolve(&reply.volume_id), None);
    assert_eq!(
        audited(NETWORK_VOLUME_RETIRED, "exit"),
        vec![Some(String::from("server_lost"))]
    );

    // And one its server withdraws.
    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-wdr",
        MEMBER_UID,
        "//nas/wdr",
        share_fs(),
    );
    network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &private_attach("withdrawn", None),
    ));
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(
            server.owner,
            server.offer,
            tairix_abi::netattach::FsserveCtl::Withdraw
        ),
        Ok(())
    );
    server.join();
    assert!(FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .iter()
        .all(|record| record.source_bytes() != b"//nas/wdr"));
    assert_eq!(
        audited(NETWORK_VOLUME_RETIRED, "withdrawn"),
        vec![Some(String::from("withdrawn"))]
    );
}

fn a_lost_network_volume_waits_for_its_owner_scenario(facility: &'static TestFacility) {
    let key = *b"scenario-key-lst";
    let server = NetServer::offer(facility, key, MEMBER_UID, "//nas/lost", share_fs());
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &private_attach("lost", None),
    ));
    // The server now holds a commit it has not made, and says so in its next
    // reply.
    server
        .host
        .writeback_due(DriverHandle::from_raw(1).expect("a handle"), Some(1));
    let mut buf = [0u8; 32];
    read_as(MEMBER_UID, "/Storage/lost/hello.txt", 0, &mut buf).expect("reads");
    let (owner, offer) = (server.owner, server.offer);
    server.exit();
    let record = mount_record(b"//nas/lost");
    assert_eq!(record.availability(), MountAvailability::UnavailableLost);
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(owner, offer, tairix_abi::netattach::FsserveCtl::Abandon),
        Err(Errno::Busy),
        "a lost volume is its owner's to detach, never its server's to abandon"
    );
    assert_eq!(
        record.owner(),
        Some(MEMBER_UID),
        "still its owner's to detach"
    );
    assert_eq!(
        read_as(MEMBER_UID, "/Storage/lost/hello.txt", 0, &mut buf),
        Err(Errno::DeviceFault)
    );
    let detach = |mode| VolumeDetachRequest {
        volume_id: reply.volume_id,
        mode,
    };
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(DetachMode::Plain), &member()),
        Err(Errno::DeviceFault),
        "the loss is acknowledged by a forced detach alone"
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach(DetachMode::Lost), &member()),
        Ok(())
    );
    assert!(FS_SERVICE
        .mount_snapshot()
        .expect("snapshot")
        .iter()
        .all(|record| record.source_bytes() != b"//nas/lost"));
    // Its identity is free again.
    let mut again = NetServer::offer(facility, key, MEMBER_UID, "//nas/lost", share_fs());
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        again.offer,
        &private_attach("lost", None),
    ));
    // Healthy now, so taking the lost is a plain detach: it revokes nothing.
    let held =
        Descriptor::open(MEMBER_UID, "/Storage/lost/hello.txt", OpenFlags::READ).expect("opens");
    let lost = VolumeDetachRequest {
        volume_id: reply.volume_id,
        mode: DetachMode::Lost,
    };
    assert_eq!(VOLUME_SERVICE.detach(&lost, &member()), Err(Errno::Busy));
    assert!(
        held.read(0, &mut buf).is_ok(),
        "the descriptor was not revoked"
    );
    drop(held);
    VOLUME_SERVICE.detach(&lost, &member()).expect("detach");
    again.join();
}

/// The mount table reads a network volume as its server says its connection
/// stands — what it said before the attach included — so no listing calls a
/// share its server cannot reach available.
fn a_network_volume_reads_as_its_connection_stands_scenario(facility: &'static TestFacility) {
    use tairix_abi::netattach::{FsserveCtl, Standing};
    let mut server = NetServer::offer(
        facility,
        *b"scenario-key-std",
        MEMBER_UID,
        "//nas/standing",
        share_fs(),
    );
    let report = |standing: Standing| {
        VOLUME_SERVICE.offer_ctl(server.owner, server.offer, FsserveCtl::Standing(standing))
    };
    assert_eq!(report(Standing::Reconnecting), Ok(()));
    let reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        server.offer,
        &private_attach("standing", None),
    ));
    let availability = || mount_record(b"//nas/standing").availability();
    assert_eq!(
        availability(),
        MountAvailability::Recovering,
        "what the server said before the attach holds once it is attached"
    );
    for (standing, shown) in [
        (Standing::Unreachable, MountAvailability::Unreachable),
        (Standing::Reconnected, MountAvailability::Available),
        (Standing::Reconnecting, MountAvailability::Recovering),
        (Standing::Reconnected, MountAvailability::Available),
    ] {
        assert_eq!(report(standing), Ok(()));
        assert_eq!(availability(), shown, "{standing:?}");
    }
    assert_eq!(
        VOLUME_SERVICE.offer_ctl(
            server.owner + 1,
            server.offer,
            FsserveCtl::Standing(Standing::Unreachable)
        ),
        Err(Errno::NotFound),
        "only its own server speaks for its connection"
    );
    assert_eq!(availability(), MountAvailability::Available);
    VOLUME_SERVICE
        .detach(&detach_of(reply.volume_id), &member())
        .expect("detach");
    server.join();
}

/// A volume attached over a directory of another holds that one up until its
/// server leaves, and then leaves the namespace with it, never shown over a
/// directory no projection shows.
fn a_bind_within_a_network_volume_leaves_with_it_scenario(facility: &'static TestFacility) {
    let mut outer_fs = share_fs();
    let root = outer_fs.root();
    let nest = outer_fs
        .create(
            root,
            b"nest",
            NodeKind::Directory,
            &NodeSecurity::new(0o755, 0, 0),
        )
        .expect("a directory");
    outer_fs.forget_ownership(nest);
    let outer = NetServer::offer(
        facility,
        *b"scenario-key-out",
        MEMBER_UID,
        "//nas/outer",
        outer_fs,
    );
    let outer_reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        outer.offer,
        &private_attach("outer", None),
    ));
    let mut inner = NetServer::offer(
        facility,
        *b"scenario-key-inn",
        MEMBER_UID,
        "//nas/inner",
        share_fs(),
    );
    let inner_reply = network_attached(VOLUME_SERVICE.attach_offered(
        &member(),
        ASKER,
        inner.offer,
        &private_attach("inner", Some("/Storage/outer/nest")),
    ));
    let mut buf = [0u8; 32];
    let n = read_as(MEMBER_UID, "/Storage/outer/nest/hello.txt", 0, &mut buf)
        .expect("reached through the bind");
    assert_eq!(&buf[..n], b"network payload");
    let bound = |target: &[u8]| {
        FS_SERVICE
            .view_snapshot()
            .expect("snapshot")
            .iter()
            .filter(|record| record.target_bytes() == target)
            .map(|record| (record.volume_id(), record.binder()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bound(b"/Storage/outer/nest"),
        vec![(inner_reply.volume_id, Some(MEMBER_UID))]
    );
    assert_eq!(
        VOLUME_SERVICE.detach(&detach_of(outer_reply.volume_id), &member()),
        Err(Errno::NotEmpty),
        "a bind stands within it"
    );
    assert_eq!(
        read_as(MEMBER_UID, "/Storage/outer/hello.txt", 0, &mut buf).map(drop),
        Ok(()),
        "a refused detach leaves the volume served"
    );

    outer.exit();
    assert_eq!(
        audited(NETWORK_VOLUME_RETIRED, "outer"),
        vec![Some(String::from("server_lost"))]
    );
    assert!(bound(b"/Storage/outer/nest").is_empty());
    assert_eq!(
        read_as(MEMBER_UID, "/Storage/outer/nest/hello.txt", 0, &mut buf),
        Err(Errno::NotFound)
    );
    let n = read_as(MEMBER_UID, "/Storage/inner/hello.txt", 0, &mut buf)
        .expect("the bound volume stays attached");
    assert_eq!(&buf[..n], b"network payload");
    VOLUME_SERVICE
        .detach(&detach_of(inner_reply.volume_id), &member())
        .expect("detach");
    inner.join();
}

/// A plain detach of `volume_id`.
fn detach_of(volume_id: [u8; 16]) -> VolumeDetachRequest {
    VolumeDetachRequest {
        volume_id,
        mode: DetachMode::Plain,
    }
}
