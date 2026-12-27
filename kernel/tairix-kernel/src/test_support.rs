//! Shared host-test fixtures for the boot-path filesystem readers and the
//! mounted-volume paths above them.
//!
//! [`NullSink`] discards every audit event, for a test that asserts on what
//! the code did rather than what it logged.
//!
//! [`RamBlock`] is the `Vec`-backed 512-byte-block device every host test
//! that needs a real on-disk image formats over — the runtime volume
//! attach/detach scenarios and the write-back flusher alike — so there is one
//! definition rather than a copy per test module.
//!
//! [`MockRootFs`] is a minimal in-memory root-volume filesystem driver
//! serving a directory tree plus file contents — exactly the
//! [`FilesystemRead`] + [`FilesystemSecurity`] surface the kernel's
//! root-backed VFS delegation walks ([`tairix_kernel_core::DriverImageReader`],
//! [`tairix_kernel_core::enumerate_driver_store`]). Both the
//! [`crate::system_files`] service tests and the
//! [`crate::driver_autoload`] composition tests delegate through it, so it is
//! defined once here rather than copy-pasted into each module.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use alloc::sync::Arc;

use tairix_abi::blkio::{BlkMedium, BlkTransport};
use tairix_abi::driver::block::{Block, BlockGeometry};
use tairix_abi::driver::filesystem::{
    DirEntry, DirVisit, FilesystemRead, FilesystemSecurity, NodeId, NodeInfo, NodeKind,
    NodeSecurity, NodeTimes, Unpinned,
};
use tairix_abi::driver::DriverError;
use tairix_sync::SpinLock;

/// An audit sink that discards every event.
pub(crate) struct NullSink;

impl tairix_log::Sink for NullSink {
    fn write_event(&self, _event: &tairix_log::Event<'_>) {}
}

/// An audit sink that keeps the id of every event, in order.
#[derive(Default)]
pub(crate) struct IdSink(SpinLock<alloc::vec::Vec<u32>>);

impl IdSink {
    /// The ids recorded so far.
    pub(crate) fn ids(&self) -> alloc::vec::Vec<u32> {
        self.0.lock().clone()
    }
}

impl tairix_log::Sink for IdSink {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        self.0.lock().push(event.id.0);
    }
}

/// A frame allocator over a few leaked pages, for a test context whose frames
/// nothing draws on.
pub(crate) fn scratch_frames() -> tairix_kernel_mem::FrameAllocator {
    use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, PhysAddr, RegionKind, PAGE_SIZE};

    #[repr(C, align(4096))]
    struct Region([u8; PAGE_SIZE * 4]);
    let region: &'static Region =
        tairix_kernel_core::forever(alloc::boxed::Box::new(Region([0; PAGE_SIZE * 4])));
    let mut map = BootMemoryMap::new();
    map.push(MemoryRegion {
        start: PhysAddr::new(core::ptr::from_ref(region) as u64),
        length: (PAGE_SIZE * 4) as u64,
        kind: RegionKind::Usable,
    });
    tairix_kernel_mem::FrameAllocator::new(&map).expect("one-region allocator")
}

/// The [`InitSpawnCtx`](tairix_kernel_core::InitSpawnCtx) methods a test's
/// context shares with every other that boots nothing: frames from its
/// `frames` field, a discarding audit, a fresh TLB set, and no process ever
/// admitted.
macro_rules! inert_spawn_ctx {
    () => {
        fn frames(&self) -> &tairix_kernel_mem::FrameAllocator {
            &self.frames
        }

        fn audit(&self) -> &(dyn tairix_log::Sink + Sync) {
            &$crate::test_support::NullSink
        }

        fn space_tlb(&self) -> Result<tairix_kernel_mem::SpaceTlb, tairix_kernel_mem::AllocError> {
            tairix_kernel_core::new_space_tlb(None)
        }

        unsafe fn admit_init(
            &self,
            _caps: tairix_caps::CapabilitySet,
            _space: alloc::boxed::Box<dyn tairix_kernel_mem::UserAddressSpace + Send + Sync>,
            _physmap: alloc::boxed::Box<dyn tairix_kernel_mem::PhysMap + Send + Sync>,
            _stack_span: tairix_kernel_core::StackSpan,
            _stack: alloc::boxed::Box<dyn tairix_kernel_core::KernelStack + Send>,
            _pre_resume: tairix_kernel_core::ProcessResume,
            _live: alloc::sync::Arc<tairix_kernel_core::ProcessSpace>,
            _entry: tairix_kernel_core::UserThreadEntry,
        ) {
            unreachable!("a test context admits no process")
        }
    };
}
pub(crate) use inert_spawn_ctx;

/// A register mapper that maps nothing, for a test that reaches no device
/// register through it.
pub(crate) struct NoRegisters;

impl tairix_abi::driver::MmioMapper for NoRegisters {
    fn map_window(
        &self,
        _phys_base: u64,
        _len: usize,
    ) -> Result<tairix_abi::driver::RegisterWindow, tairix_abi::driver::MmioMapError> {
        Err(tairix_abi::driver::MmioMapError::InvalidRegion)
    }
}

/// A device's registers at `base`: each window mapped lies over its own part
/// of them, every request is recorded, and what a window writes reads back
/// through [`RegisterFile::word`].
pub(crate) struct RegisterFile {
    base: u64,
    words: alloc::boxed::Box<[core::cell::Cell<u32>]>,
    asked: core::cell::RefCell<Vec<(u64, usize)>>,
}

impl RegisterFile {
    /// `len` bytes of registers at `base`, every word holding `fill`.
    pub(crate) fn new(base: u64, len: usize, fill: u32) -> Self {
        Self {
            base,
            words: alloc::vec![core::cell::Cell::new(fill); len.div_ceil(4)].into_boxed_slice(),
            asked: core::cell::RefCell::new(Vec::new()),
        }
    }

    /// Every window asked of the file, as `(base, len)`.
    pub(crate) fn asked(&self) -> Vec<(u64, usize)> {
        self.asked.borrow().clone()
    }

    /// The word at byte `offset`.
    pub(crate) fn word(&self, offset: usize) -> u32 {
        self.words[offset / 4].get()
    }

    /// Make the word at byte `offset` read `value`.
    pub(crate) fn set(&self, offset: usize, value: u32) {
        self.words[offset / 4].set(value);
    }
}

impl tairix_abi::driver::MmioMapper for RegisterFile {
    fn map_window(
        &self,
        phys_base: u64,
        len: usize,
    ) -> Result<tairix_abi::driver::RegisterWindow, tairix_abi::driver::MmioMapError> {
        self.asked.borrow_mut().push((phys_base, len));
        let words = phys_base
            .checked_sub(self.base)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| offset.is_multiple_of(4))
            .and_then(|offset| self.words.get(offset / 4..))
            .filter(|words| len <= core::mem::size_of_val(*words))
            .ok_or(tairix_abi::driver::MmioMapError::InvalidRegion)?;
        // SAFETY: `words` hold at least `len` bytes of the file, 4-byte
        // aligned as a `u32` is; they are cells, so the window may write them
        // through the file's shared borrow, and the file outlives every window
        // its test maps.
        Ok(unsafe {
            tairix_abi::driver::RegisterWindow::from_mapping(
                phys_base,
                core::ptr::NonNull::from(words).cast(),
                len,
            )
        })
    }
}

/// Block size every [`RamBlock`] fixture serves.
pub const BLOCK_SIZE: usize = 512;

/// [`BLOCK_SIZE`] as the geometry reply's field type.
pub const BLOCK_SIZE_U32: u32 = 512;

/// A `Vec`-backed 512-byte-block device.
///
/// It declares the removable medium: the scenarios that use it attach a
/// stick, and the write-back window a mounted volume takes is a property of
/// that class, so a test that reports one can only have learned it here.
pub struct RamBlock {
    /// The image bytes, so a test can seed or inspect them directly.
    pub data: Vec<u8>,
}

impl RamBlock {
    /// A zeroed device of `sectors` [`BLOCK_SIZE`]-byte blocks.
    #[must_use]
    pub fn new(sectors: u64) -> Self {
        Self {
            data: alloc::vec![0u8; usize::try_from(sectors).expect("fits") * BLOCK_SIZE],
        }
    }
}

/// A handle onto one shared [`RamBlock`], so a test can read the image back
/// while a live driver still holds the device.
///
/// Pure forwarding over the one device definition: the point is the shared
/// ownership, not a second block backing.
pub struct SharedRamBlock(Arc<SpinLock<RamBlock>>);

impl SharedRamBlock {
    /// A zeroed device of `sectors` blocks, and a second handle on the same
    /// image for the test to read.
    #[must_use]
    pub fn new(sectors: u64) -> (Self, Arc<SpinLock<RamBlock>>) {
        let shared = Arc::new(SpinLock::new(RamBlock::new(sectors)));
        (Self(Arc::clone(&shared)), shared)
    }
}

impl Block for SharedRamBlock {
    fn medium(&self) -> Option<BlkMedium> {
        self.0.lock().medium()
    }

    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        self.0.lock().geometry()
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        self.0.lock().read_blocks(lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        self.0.lock().write_blocks(lba, buf)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        self.0.lock().flush()
    }
}

impl Block for RamBlock {
    fn medium(&self) -> Option<BlkMedium> {
        Some(BlkMedium::of_transport(BlkTransport::Usb))
    }

    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(BlockGeometry {
            block_size: BLOCK_SIZE_U32,
            block_count: (self.data.len() / BLOCK_SIZE) as u64,
        })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let start = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)? * BLOCK_SIZE;
        let end = start
            .checked_add(buf.len())
            .filter(|&end| {
                end <= self.data.len() && !buf.is_empty() && buf.len().is_multiple_of(BLOCK_SIZE)
            })
            .ok_or(DriverError::LengthOutOfRange)?;
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        let start = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)? * BLOCK_SIZE;
        let end = start
            .checked_add(buf.len())
            .filter(|&end| {
                end <= self.data.len() && !buf.is_empty() && buf.len().is_multiple_of(BLOCK_SIZE)
            })
            .ok_or(DriverError::LengthOutOfRange)?;
        self.data[start..end].copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

/// Fixed node id of the mock volume's root directory.
const ROOT_ID: u64 = 1;

/// One node of the in-memory tree: a directory (with named children) or a
/// regular file (with byte contents), plus its security record.
struct Node {
    kind: NodeKind,
    children: Vec<(String, u64)>,
    content: Vec<u8>,
    security: NodeSecurity,
}

/// A minimal in-memory root-volume filesystem driver for host tests.
///
/// Build one with [`MockRootFs::new`], populate it with
/// [`MockRootFs::add_file`] (intermediate directories are created on
/// demand), then hand `&mut fs` to any reader that consumes a
/// [`FilesystemRead`] + [`FilesystemSecurity`] root volume.
pub struct MockRootFs {
    nodes: BTreeMap<u64, Node>,
    next: u64,
}

impl MockRootFs {
    /// A fresh volume holding only an empty, world-searchable root
    /// directory (`0o755`, uid/gid 0).
    pub fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            ROOT_ID,
            Node {
                kind: NodeKind::Directory,
                children: Vec::new(),
                content: Vec::new(),
                security: NodeSecurity::new(0o755, 0, 0),
            },
        );
        Self {
            nodes,
            next: ROOT_ID + 1,
        }
    }

    /// Look up the child node id of `name` directly under directory `dir`.
    fn child(&self, dir: u64, name: &str) -> Option<u64> {
        self.nodes
            .get(&dir)?
            .children
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, id)| *id)
    }

    /// Ensure every directory in `comps` exists under the root, creating
    /// the missing levels, and return the id of the deepest one.
    fn ensure_dirs(&mut self, comps: &[&str]) -> u64 {
        let mut cur = ROOT_ID;
        for &c in comps {
            cur = if let Some(id) = self.child(cur, c) {
                id
            } else {
                let id = self.next;
                self.next += 1;
                self.nodes.insert(
                    id,
                    Node {
                        kind: NodeKind::Directory,
                        children: Vec::new(),
                        content: Vec::new(),
                        security: NodeSecurity::new(0o755, 0, 0),
                    },
                );
                self.nodes
                    .get_mut(&cur)
                    .expect("parent")
                    .children
                    .push((c.to_string(), id));
                id
            };
        }
        cur
    }

    /// Add a regular file at the absolute `path` with `content`, creating
    /// intermediate directories (`0o644`, uid/gid 0).
    pub fn add_file(&mut self, path: &str, content: &[u8]) {
        let comps: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let (name, dirs) = comps.split_last().expect("non-empty path");
        let parent = self.ensure_dirs(dirs);
        let id = self.next;
        self.next += 1;
        self.nodes.insert(
            id,
            Node {
                kind: NodeKind::RegularFile,
                children: Vec::new(),
                content: content.to_vec(),
                security: NodeSecurity::new(0o644, 0, 0),
            },
        );
        self.nodes
            .get_mut(&parent)
            .expect("parent")
            .children
            .push(((*name).to_string(), id));
    }
}

impl FilesystemRead for MockRootFs {
    fn root(&self) -> NodeId {
        NodeId::from_raw(ROOT_ID)
    }

    fn name_matching(&self) -> tairix_abi::driver::filesystem::NameMatching {
        tairix_abi::driver::filesystem::NameMatching::Exact
    }

    fn node_identity(&self) -> tairix_abi::driver::filesystem::NodeIdentity {
        tairix_abi::driver::filesystem::NodeIdentity::Stable
    }

    fn node_info(&mut self, node: NodeId) -> Result<NodeInfo, DriverError> {
        let n = self.nodes.get(&node.raw()).ok_or(DriverError::NotFound)?;
        Ok(NodeInfo {
            kind: n.kind,
            nlink: 1,
            ino: node.raw(),
            size: n.content.len() as u64,
            allocated: n.content.len() as u64,
            times: NodeTimes::default(),
            content_gen: 0,
        })
    }

    fn lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        let name = core::str::from_utf8(name).map_err(|_| DriverError::NotFound)?;
        self.child(dir.raw(), name)
            .map(NodeId::from_raw)
            .ok_or(DriverError::NotFound)
    }

    fn parent(&mut self, dir: NodeId) -> Result<NodeId, DriverError> {
        let node = self.nodes.get(&dir.raw()).ok_or(DriverError::NotFound)?;
        if node.kind != NodeKind::Directory {
            return Err(DriverError::Unsupported);
        }
        if dir.raw() == ROOT_ID {
            return Ok(dir);
        }
        self.nodes
            .iter()
            .find(|(_, n)| n.children.iter().any(|(_, child)| *child == dir.raw()))
            .map(|(&id, _)| NodeId::from_raw(id))
            .ok_or(DriverError::NotFound)
    }

    fn read_at(&mut self, file: NodeId, offset: u64, buf: &mut [u8]) -> Result<usize, DriverError> {
        let n = self.nodes.get(&file.raw()).ok_or(DriverError::NotFound)?;
        let Ok(offset) = usize::try_from(offset) else {
            return Ok(0);
        };
        if offset >= n.content.len() {
            return Ok(0);
        }
        let avail = &n.content[offset..];
        let take = avail.len().min(buf.len());
        buf[..take].copy_from_slice(&avail[..take]);
        Ok(take)
    }

    fn read_dir(
        &mut self,
        dir: NodeId,
        cursor: u64,
        _after: &[u8],
        visit: &mut dyn FnMut(&DirEntry, &[u8]) -> DirVisit,
    ) -> Result<(), DriverError> {
        let children = self
            .nodes
            .get(&dir.raw())
            .ok_or(DriverError::NotFound)?
            .children
            .clone();
        let from = usize::try_from(cursor).unwrap_or(usize::MAX);
        for (at, (name, child_id)) in children.into_iter().enumerate().skip(from) {
            let entry = DirEntry {
                node: NodeId::from_raw(child_id),
                info: self.node_info(NodeId::from_raw(child_id))?,
                next_cursor: at as u64 + 1,
            };
            if visit(&entry, name.as_bytes()) == DirVisit::Stop {
                break;
            }
        }
        Ok(())
    }

    fn pin(&mut self, node: NodeId) -> Result<NodeId, DriverError> {
        self.node_info(node).map(|_| node)
    }

    fn unpin(&mut self, _pinned: NodeId) -> Result<Unpinned, DriverError> {
        Ok(Unpinned::Released)
    }

    fn release_pins(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

impl FilesystemSecurity for MockRootFs {
    fn security(&mut self, node: NodeId) -> Result<NodeSecurity, DriverError> {
        self.nodes
            .get(&node.raw())
            .map(|n| n.security)
            .ok_or(DriverError::NotFound)
    }

    fn set_security(&mut self, node: NodeId, security: NodeSecurity) -> Result<(), DriverError> {
        match self.nodes.get_mut(&node.raw()) {
            Some(stored) => {
                stored.security = security;
                Ok(())
            }
            None => Err(DriverError::NotFound),
        }
    }
}
