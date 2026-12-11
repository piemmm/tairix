//! The file worker's filesystem: the kernel's, every path reached through a
//! folder delegated to the worker and authorised as its grantor's account.
//! Every open that reads or writes, every unlink and every rename is made
//! non-blocking: a lease in the way is refused at once, its break begun, so
//! the worker never waits on one.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::fs::{
    Access as Want3, AtFlags, DirChange, DirChangeBatch, DirEntries, DirWatchStatus, FileId,
    FileStat, LinkFlags, NodeExpect, OpenFlags, RenameFlags, StampChange, TimesChange, UnlinkFlags,
};
use tairix_abi::time::Time64;
use tairix_abi::{Errno, FileKind, LeaseBreakRecord, LeaseLevel, ProcId, ReaddirFrom, SeekRegion};
use tairix_rt::{Dir, File};

use crate::files::{Became, Drained, Fs, How, Listed, Seen, Want};

/// The mode a file is made with, less the worker's umask.
const FILE_MODE: u32 = 0o666;

/// The mode a directory is made with, less the worker's umask.
const DIRECTORY_MODE: u32 = 0o777;

/// The bytes one listing batch is read into.
const LISTING_BATCH: usize = 16 << 10;

/// The bytes one drain of a folder's watch is read into: room for every name
/// a journal's share holds in one or two drains.
const WATCH_BATCH: usize = 16 << 10;

/// The break records first asked for; a listing that fills them is asked
/// again with twice the room, since a break is reported once and must not be
/// missed.
const BREAKS_FIRST: usize = 64;

/// An open file or directory.
pub enum Node {
    /// A file, or a directory held for its metadata alone.
    File(File),
    /// A directory, to list or to reach names through.
    Dir(Dir),
}

impl Node {
    fn file(&self) -> &File {
        match self {
            Self::File(file) => file,
            Self::Dir(dir) => dir.as_file(),
        }
    }

    fn dir(&self) -> Result<&Dir, Errno> {
        match self {
            Self::Dir(dir) => Ok(dir),
            Self::File(_) => Err(Errno::NotADirectory),
        }
    }
}

/// The kernel's filesystem, through the worker's delegated folders.
#[derive(Debug, Default)]
pub struct RtFs;

fn errno(ret: i64) -> Errno {
    Errno::from_syscall(ret)
}

/// A path the kernel resolves beneath a folder: `.` for the folder itself.
fn at(path: &[u8]) -> &[u8] {
    if path.is_empty() {
        b"."
    } else {
        path
    }
}

impl Fs for RtFs {
    type Node = Node;

    fn redeem(&self, grantor: ProcId, handle: u64) -> Result<Node, Errno> {
        Dir::from_delegation_by(handle, grantor)
            .map(Node::Dir)
            .map_err(errno)
    }

    fn open(&self, root: &Node, path: &[u8], how: How) -> Result<Node, Errno> {
        let root = root.dir()?;
        let path = at(path);
        let file = |flags: OpenFlags| {
            root.open_file(path, flags.union(OpenFlags::NONBLOCK))
                .map(Node::File)
                .map_err(errno)
        };
        match how {
            How::Probe => root.resolve(path, true).map(Node::File).map_err(errno),
            How::Read => file(OpenFlags::READ),
            How::Write => file(OpenFlags::WRITE),
            How::ReadWrite => file(OpenFlags::READ.union(OpenFlags::WRITE)),
            How::Directory => root.enter(path).map(Node::Dir).map_err(errno),
            How::CreateFile => root
                .create_file(
                    path,
                    OpenFlags::READ
                        .union(OpenFlags::WRITE)
                        .union(OpenFlags::EXCLUSIVE),
                    FILE_MODE,
                )
                .map(Node::File)
                .map_err(errno),
            How::CreateDirectory => root
                .make_dir(path, DIRECTORY_MODE)
                .map(Node::Dir)
                .map_err(errno),
        }
    }

    fn stat(&self, node: &Node) -> Result<FileStat, Errno> {
        node.file().stat().map_err(errno)
    }

    fn read(&self, node: &Node, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        node.file().read_at(offset, buf).map_err(errno)
    }

    fn write(&self, node: &Node, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        node.file().write_at(offset, data).map_err(errno)
    }

    fn truncate(&self, node: &Node, size: u64) -> Result<(), Errno> {
        node.file().truncate(size).map_err(errno)
    }

    fn sync(&self, node: &Node) -> Result<(), Errno> {
        node.file().sync().map_err(errno)
    }

    fn set_times(
        &self,
        node: &Node,
        accessed: Option<Time64>,
        modified: Option<Time64>,
    ) -> Result<(), Errno> {
        let stamp = |time: Option<Time64>| time.map_or(StampChange::Keep, StampChange::At);
        let change = TimesChange {
            accessed: stamp(accessed),
            modified: stamp(modified),
            nearest: true,
        };
        node.file().set_times(&change).map(|_| ()).map_err(errno)
    }

    fn volume(&self, node: &Node) -> Result<(u32, u64, u64, u64), Errno> {
        let stats = node.file().volume_stats().map_err(errno)?;
        Ok((
            stats.block_size,
            stats.total_blocks,
            stats.free_blocks,
            stats.avail_blocks,
        ))
    }

    fn list(&self, dir: &Node, restart: bool, out: &mut Vec<Listed>) -> Result<(), Errno> {
        let dir = dir.dir()?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(LISTING_BATCH)
            .map_err(|_| Errno::OutOfMemory)?;
        buf.resize(LISTING_BATCH, 0);
        let from = if restart {
            ReaddirFrom::Start
        } else {
            ReaddirFrom::Next
        };
        let len = tairix_rt::fs_readdir(dir.fd(), &mut buf, from).map_err(errno)?;
        for entry in DirEntries::new(&buf[..len]) {
            let entry = entry?;
            // A name SMB cannot carry is not listed: no client could name it.
            let Ok(name) = core::str::from_utf8(entry.name) else {
                continue;
            };
            if !tairix_smb::file::name::is_name(name) {
                continue;
            }
            out.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
            out.push(Listed {
                name: String::from(name),
                kind: entry.kind,
            });
        }
        Ok(())
    }

    fn unlink(
        &self,
        root: &Node,
        path: &[u8],
        directory: bool,
        expect: FileId,
    ) -> Result<(), Errno> {
        let flags = if directory {
            UnlinkFlags::DIRECTORY.union(UnlinkFlags::EXPECT_NODE)
        } else {
            UnlinkFlags::EXPECT_NODE
        }
        .union(UnlinkFlags::NONBLOCK);
        root.dir()?
            .unlink(path, flags, Some(&NodeExpect::of_node(expect)))
            .map_err(errno)
    }

    fn rename(&self, root: &Node, from: &[u8], to: &[u8], replace: bool) -> Result<(), Errno> {
        let root = root.dir()?;
        let flags = if replace {
            RenameFlags::NONBLOCK
        } else {
            RenameFlags::NO_REPLACE.union(RenameFlags::NONBLOCK)
        };
        root.rename(from, root, to, flags, None).map_err(errno)
    }

    fn link(&self, root: &Node, existing: &[u8], new: &[u8]) -> Result<(), Errno> {
        let root = root.dir()?;
        root.link(existing, root, new, LinkFlags::empty())
            .map_err(errno)
    }

    fn may(&self, root: &Node, path: &[u8], want: Want) -> bool {
        let Ok(root) = root.dir() else {
            return false;
        };
        let want = match want {
            Want::Read => Want3::READ,
            Want::Write => Want3::WRITE,
        };
        root.access(at(path), want, AtFlags::empty()).is_ok()
    }

    fn region(&self, node: &Node, offset: u64, data: bool) -> Result<Option<u64>, Errno> {
        let region = if data {
            SeekRegion::Data
        } else {
            SeekRegion::Hole
        };
        node.file().seek_region(offset, region).map_err(errno)
    }

    fn punch(&self, node: &Node, offset: u64, length: u64) -> Result<(), Errno> {
        node.file().punch(offset, length).map_err(errno)
    }

    fn attr(&self, node: &Node, key: &[u8], buf: &mut [u8]) -> Result<Option<usize>, Errno> {
        match node.file().attr_value(key) {
            Ok(value) => {
                let len = value.len().min(buf.len());
                buf[..len].copy_from_slice(&value[..len]);
                Ok(Some(value.len()))
            }
            Err(ret) if matches!(errno(ret), Errno::NoData | Errno::NotSupported) => Ok(None),
            Err(ret) => Err(errno(ret)),
        }
    }

    fn set_attr(&self, node: &Node, key: &[u8], value: &[u8]) -> Result<(), Errno> {
        node.file().attr_set(key, value).map_err(errno)
    }

    fn descriptor(&self, node: &Node) -> u32 {
        node.file().fd()
    }

    fn lease(&self, node: &Node, level: LeaseLevel) -> Result<(), Errno> {
        tairix_rt::fs_lease(node.file().fd(), level).map_err(errno)
    }

    fn watch(&self, dir: &Node, latency_ns: u64) -> Result<(), Errno> {
        tairix_rt::fs_watch(dir.dir()?.fd(), latency_ns).map_err(errno)
    }

    fn drain_watch(&self, dir: &Node, out: &mut Vec<Seen>) -> Result<Drained, Errno> {
        let fd = dir.dir()?.fd();
        let mut buf = Vec::new();
        buf.try_reserve_exact(WATCH_BATCH)
            .map_err(|_| Errno::OutOfMemory)?;
        buf.resize(WATCH_BATCH, 0);
        loop {
            let len = tairix_rt::fs_watch_read(fd, &mut buf).map_err(errno)?;
            let batch = DirChangeBatch::decode(buf.get(..len).ok_or(Errno::OutOfRange)?)?;
            match batch.status {
                DirWatchStatus::Gone => return Ok(Drained::Gone),
                DirWatchStatus::Rescan => return Ok(Drained::Rescan),
                DirWatchStatus::Changes => {}
            }
            for change in batch.changes() {
                // A name SMB cannot carry is not reported: no client could
                // name it.
                let Ok(name) = core::str::from_utf8(change.name()) else {
                    continue;
                };
                if !tairix_smb::file::name::is_name(name) {
                    continue;
                }
                let (became, folder) = match change {
                    DirChange::Arrived(entry) => {
                        (Became::Arrived, Some(entry.kind == FileKind::Directory))
                    }
                    DirChange::Present(entry) => {
                        (Became::Changed, Some(entry.kind == FileKind::Directory))
                    }
                    DirChange::Absent(_) => (Became::Gone, None),
                };
                out.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
                out.push(Seen {
                    name: String::from(name),
                    became,
                    folder,
                });
            }
            if !batch.more {
                return Ok(Drained::Changes);
            }
        }
    }

    fn lease_breaks(&self, out: &mut Vec<LeaseBreakRecord>) -> Result<(), Errno> {
        let mut room = BREAKS_FIRST;
        loop {
            out.clear();
            out.try_reserve_exact(room)
                .map_err(|_| Errno::OutOfMemory)?;
            out.resize(room, LeaseBreakRecord::default());
            let listed = tairix_rt::fs_lease_breaks(out).map_err(errno)?;
            if listed < room {
                out.truncate(listed);
                return Ok(());
            }
            room = room.checked_mul(2).ok_or(Errno::OutOfMemory)?;
        }
    }
}
