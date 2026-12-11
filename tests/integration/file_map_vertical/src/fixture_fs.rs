//! The read-only filesystem double the vertical's programs open the fixture
//! file through.

use alloc::string::String;
use alloc::sync::Arc;

use tairix_abi::driver::filesystem::{DirVisit, MountFlags, NodeId, NodeKind};
use tairix_abi::{
    CapabilityQuery, DirEntry, Errno, FileKind, FileStat, NodeExpect, OpenFlags, RealpathMode,
    RenameFlags, SeekRegion, UnlinkFlags,
};
use tairix_kernel_core::fs::{
    Acting, At, CreateMode, FinalLink, Listing, LookedUp, MountTable, NameGate, NodeHandle,
    NodeRef, Opened, Path, VfsError, VolumeNodes,
};
use tairix_kernel_core::FilesystemService;
use tairix_test_file_map_wire::{CONTENT, FILE_LEN, FILE_PATH};

/// A read-only filesystem serving exactly the one fixture file, under the
/// caller-blind seam the production handlers consume. Each open pins the file
/// in a volume of its own. Everything else fails closed: a mutation is
/// `ReadOnly`, as on a read-only mount, an unknown path `NotFound`, and a
/// surface the vertical never exercises `NotImplemented`.
pub(crate) struct FixtureFs;

impl FilesystemService for FixtureFs {
    fn open(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        at: At<'_>,
        flags: OpenFlags,
        _mode: CreateMode,
    ) -> Result<Opened, Errno> {
        if at.path != FILE_PATH {
            return Err(Errno::NotFound);
        }
        if flags.is_write() {
            return Err(Errno::ReadOnly);
        }
        let volume = Arc::new(VolumeNodes::new(1));
        let slot = volume.admit().map_err(|_| Errno::OutOfMemory)?;
        Ok(Opened::Node {
            node: NodeRef::new(slot, NodeId::from_raw(1), NodeKind::RegularFile)
                .map_err(VfsError::to_errno)?,
            projection: Arc::clone(
                MountTable::new(MountFlags::READ_ONLY)
                    .map_err(VfsError::to_errno)?
                    .resolve(&Path::root()),
            ),
            kind: NodeKind::RegularFile,
            opened_as: Arc::new(String::from(FILE_PATH)),
            at_floor: false,
        })
    }

    fn read_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Errno> {
        let len = FILE_LEN;
        if offset >= len {
            return Ok(0);
        }
        let available = usize::try_from(len - offset).map_err(|_| Errno::OutOfRange)?;
        let n = buf.len().min(available);
        let start = usize::try_from(offset).map_err(|_| Errno::OutOfRange)?;
        buf[..n].copy_from_slice(&CONTENT[start..start + n]);
        Ok(n)
    }

    fn write_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _offset: u64,
        _append: bool,
        _data: &[u8],
    ) -> Result<usize, Errno> {
        Err(Errno::ReadOnly)
    }

    fn readdir_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _at: &mut Listing,
        _each: &mut dyn FnMut(&DirEntry<'_>) -> DirVisit,
    ) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn lookup_entries_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _names: &[&[u8]],
    ) -> Result<LookedUp, Errno> {
        Err(Errno::NotImplemented)
    }

    fn stat_node(&self, _node: &NodeHandle, _who: &Acting<'_>) -> Result<FileStat, Errno> {
        Ok(fixture_stat())
    }

    fn seek_region_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _offset: u64,
        _region: SeekRegion,
    ) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn punch_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _offset: u64,
        _len: u64,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn sync_node(&self, _node: &NodeHandle, _who: &Acting<'_>) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn symlink(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _target: &str,
        _at: At<'_>,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn link(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _existing: At<'_>,
        _new: At<'_>,
        _existing_link: FinalLink,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn readlink(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _at: At<'_>,
    ) -> Result<String, Errno> {
        Err(Errno::NotImplemented)
    }

    fn realpath(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _at: At<'_>,
        _mode: RealpathMode,
    ) -> Result<String, Errno> {
        Err(Errno::NotImplemented)
    }

    fn stat(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        at: At<'_>,
        _final_link: FinalLink,
    ) -> Result<FileStat, Errno> {
        if at.path != FILE_PATH {
            return Err(Errno::NotFound);
        }
        Ok(fixture_stat())
    }

    fn truncate_node(
        &self,
        _node: &NodeHandle,
        _who: &Acting<'_>,
        _size: u64,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn sync_all(&self, _uid: u32, _caps: &dyn CapabilityQuery) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn mkdir(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _at: At<'_>,
        _mode: CreateMode,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn unlink(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _at: At<'_>,
        _flags: UnlinkFlags,
        _expect: Option<&NodeExpect>,
        _gate: NameGate<'_>,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn rename(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _from: At<'_>,
        _to: At<'_>,
        _flags: RenameFlags,
        _expect: Option<&NodeExpect>,
        _gate: NameGate<'_>,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }

    fn set_mode(
        &self,
        _uid: u32,
        _caps: &dyn CapabilityQuery,
        _at: At<'_>,
        _mode: u32,
        _final_link: FinalLink,
    ) -> Result<(), Errno> {
        Err(Errno::ReadOnly)
    }
}

/// What the fixture file reports: a world-readable regular file of its
/// length.
fn fixture_stat() -> FileStat {
    let len = FILE_LEN;
    FileStat {
        kind: FileKind::Regular,
        acl: false,
        nlink: 1,
        size: len,
        allocated: len,
        mode: 0o444,
        uid: 0,
        gid: 0,
        id: tairix_abi::FileId::NONE,
        times: tairix_abi::NodeTimes::default(),
        content_gen: tairix_abi::driver::filesystem::NodeInfo::NO_CONTENT_GEN,
    }
}
