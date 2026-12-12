//! What this crate's tests drive its roles against: a filesystem held in
//! memory, standing for the folders delegated to a file worker.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use tairix_abi::driver::filesystem::NodeTimes;
use tairix_abi::fs::{FileId, FileStat};
use tairix_abi::time::Time64;
use tairix_abi::{Errno, FileKind, LeaseBreakRecord, LeaseLevel, LeaseStatus, ProcId};

use crate::files::{Became, Drained, Fs, How, Listed, Seen, Want};

/// The volume every node lies on.
pub const VOLUME: [u8; 16] = [7; 16];
/// The folder delegated.
pub const ROOT: u64 = 1;

/// The volume's allocation unit, in bytes.
const UNIT: u32 = 4096;
/// The units the volume leaves the caller.
const AVAILABLE_UNITS: u64 = 400;
/// The longest any file grows: the room the volume leaves the caller.
pub const ROOM: u64 = AVAILABLE_UNITS * UNIT as u64;

#[derive(Clone, Debug)]
pub struct MemNode {
    kind: FileKind,
    data: Vec<u8>,
    children: BTreeMap<String, u64>,
    parent: u64,
    times: NodeTimes,
    nlink: u32,
    attrs: BTreeMap<Vec<u8>, Vec<u8>>,
}

/// A node held open: its id, its descriptor, and where a listing of it
/// stands.
pub struct MemRef {
    id: u64,
    desc: u32,
    position: AtomicUsize,
}

/// A filesystem held in memory: a handle, so every session's worker reaches
/// one tree.
#[derive(Clone)]
pub struct MemoryFs {
    inner: Rc<Tree>,
}

/// The tree a [`MemoryFs`] reaches, and the kernel's leases on it: the worker's
/// own, and another process's it is told to stand in for.
pub struct Tree {
    nodes: RefCell<BTreeMap<u64, MemNode>>,
    next: RefCell<u64>,
    denied_writes: RefCell<Vec<Vec<u8>>>,
    attributes: bool,
    next_desc: RefCell<u32>,
    /// Another process's lease on each node.
    foreign: RefCell<BTreeMap<u64, LeaseLevel>>,
    /// The worker's own leases, by descriptor: the node and the level held.
    held: RefCell<BTreeMap<u32, (u64, LeaseLevel)>>,
    /// The worker's breaks pending, by descriptor: the level each asks for.
    breaking: RefCell<BTreeMap<u32, LeaseLevel>>,
    /// What a lease taken now is refused with.
    lease_refusal: RefCell<Option<Errno>>,
    /// Nodes another process holds open, which the worker's leases on them
    /// cannot cache past.
    opened_elsewhere: RefCell<BTreeMap<u64, LeaseLevel>>,
    /// Each armed watch, by descriptor.
    watches: RefCell<BTreeMap<u32, ArmedWatch>>,
}

/// A watch armed on a folder: what it holds undrained, and whether the folder
/// went.
struct ArmedWatch {
    folder: u64,
    held: Vec<Seen>,
    gone: bool,
}

impl core::ops::Deref for MemoryFs {
    type Target = Tree;

    fn deref(&self) -> &Tree {
        &self.inner
    }
}

fn times(secs: i64) -> NodeTimes {
    NodeTimes {
        created: Time64::from_secs(secs),
        modified: Time64::from_secs(secs + 1),
        accessed: Time64::from_secs(secs + 2),
        changed: Time64::from_secs(secs + 3),
    }
}

/// Lengthen `data` with zeros to `end` bytes, refusing a file longer than the
/// room the volume leaves the caller as a full volume refuses it.
fn lengthen(data: &mut Vec<u8>, end: u64) -> Result<(), Errno> {
    if end > ROOM {
        return Err(Errno::NoSpace);
    }
    let end = usize::try_from(end).map_err(|_| Errno::NoSpace)?;
    if tairix_util::fallible::grow_to(data, end, 0) {
        Ok(())
    } else {
        Err(Errno::OutOfMemory)
    }
}

impl MemoryFs {
    /// An empty tree; `attributes` says whether it keeps attributes.
    pub fn new(attributes: bool) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(ROOT, Self::fresh(FileKind::Directory, ROOT));
        Self {
            inner: Rc::new(Tree {
                nodes: RefCell::new(nodes),
                next: RefCell::new(ROOT + 1),
                denied_writes: RefCell::new(Vec::new()),
                attributes,
                next_desc: RefCell::new(2),
                foreign: RefCell::new(BTreeMap::new()),
                held: RefCell::new(BTreeMap::new()),
                breaking: RefCell::new(BTreeMap::new()),
                lease_refusal: RefCell::new(None),
                opened_elsewhere: RefCell::new(BTreeMap::new()),
                watches: RefCell::new(BTreeMap::new()),
            }),
        }
    }

    /// Refuse writes to `path`, as a file the account may only read is.
    pub fn deny_writes(&self, path: &[u8]) {
        self.denied_writes.borrow_mut().push(path.to_vec());
    }

    /// Stand for another process holding a lease of `level` on `path`: an
    /// open, unlink or rename it leaves no room for is refused `WouldBlock`.
    pub fn foreign_lease(&self, path: &str, level: LeaseLevel) {
        let id = self.walk(ROOT, path.as_bytes()).expect("a node");
        self.foreign.borrow_mut().insert(id, level);
    }

    /// Stand for another process holding `path` open, so the worker's leases
    /// on it cache no more than `room`.
    pub fn open_elsewhere(&self, path: &str, room: LeaseLevel) {
        let id = self.walk(ROOT, path.as_bytes()).expect("a node");
        self.opened_elsewhere.borrow_mut().insert(id, room);
    }

    /// Refuse every lease taken from now on with `refusal`, or none.
    pub fn refuse_leases(&self, refusal: Option<Errno>) {
        *self.lease_refusal.borrow_mut() = refusal;
    }

    /// Stand for the kernel breaking the worker's lease on `path` to `to`,
    /// as another process's open would.
    pub fn break_lease(&self, path: &str, to: LeaseLevel) {
        let id = self.walk(ROOT, path.as_bytes()).expect("a node");
        let held: Vec<u32> = self
            .held
            .borrow()
            .iter()
            .filter(|(_, (node, level))| *node == id && !to.contains(*level))
            .map(|(desc, _)| *desc)
            .collect();
        for desc in held {
            self.breaking.borrow_mut().insert(desc, to);
        }
    }

    /// Stand for the kernel lowering the worker's lease on `path` to `to`
    /// itself, its break run out and an acknowledgement still owed.
    pub fn force_lease(&self, path: &str, to: LeaseLevel) {
        let id = self.walk(ROOT, path.as_bytes()).expect("a node");
        let held: Vec<u32> = self
            .held
            .borrow()
            .iter()
            .filter(|(_, (node, _))| *node == id)
            .map(|(desc, _)| *desc)
            .collect();
        for desc in held {
            self.held.borrow_mut().insert(desc, (id, to));
            self.breaking.borrow_mut().insert(desc, to);
        }
    }

    /// Stand for the kernel recording `name` in the folder `dir`: every watch
    /// armed on it reports it.
    pub fn notice(&self, dir: &str, name: &str, became: Became, folder: Option<bool>) {
        let id = self.walk(ROOT, dir.as_bytes()).expect("a folder");
        for armed in self.watches.borrow_mut().values_mut() {
            if armed.folder == id {
                armed.held.push(Seen {
                    name: String::from(name),
                    became,
                    folder,
                });
            }
        }
    }

    /// Stand for the folder `dir` going: every watch on it is spent.
    pub fn folder_gone(&self, dir: &str) {
        let id = self.walk(ROOT, dir.as_bytes()).expect("a folder");
        for armed in self.watches.borrow_mut().values_mut() {
            if armed.folder == id {
                armed.gone = true;
            }
        }
    }

    /// The level the worker's leases on `path` hold, the highest of them.
    pub fn leased(&self, path: &str) -> LeaseLevel {
        let id = self.walk(ROOT, path.as_bytes()).expect("a node");
        self.held
            .borrow()
            .values()
            .filter(|(node, _)| *node == id)
            .map(|(_, level)| *level)
            .max_by_key(|level| level.bits())
            .unwrap_or(LeaseLevel::NONE)
    }

    fn held_back(&self, id: u64, room: LeaseLevel) -> bool {
        self.foreign
            .borrow()
            .get(&id)
            .is_some_and(|level| !room.contains(*level))
    }

    fn desc(&self) -> u32 {
        let mut next = self.next_desc.borrow_mut();
        *next += 1;
        *next
    }

    fn fresh(kind: FileKind, parent: u64) -> MemNode {
        MemNode {
            kind,
            data: Vec::new(),
            children: BTreeMap::new(),
            parent,
            times: times(100),
            nlink: 1,
            attrs: BTreeMap::new(),
        }
    }

    /// The node `path` names from `from`, refusing a climb out of `root`.
    /// The node `path` names from `from`.
    pub fn walk(&self, from: u64, path: &[u8]) -> Result<u64, Errno> {
        let nodes = self.nodes.borrow();
        let mut at = from;
        if path.is_empty() {
            return Ok(at);
        }
        for name in core::str::from_utf8(path)
            .map_err(|_| Errno::OutOfRange)?
            .split('/')
        {
            let node = nodes.get(&at).ok_or(Errno::NotFound)?;
            if node.kind != FileKind::Directory {
                return Err(Errno::NotADirectory);
            }
            at = match name {
                ".." if at == ROOT => return Err(Errno::PermissionDenied),
                ".." => node.parent,
                name => *node.children.get(name).ok_or(Errno::NotFound)?,
            };
        }
        Ok(at)
    }

    /// The directory `path` lies in and its last name.
    fn split<'p>(&self, from: u64, path: &'p [u8]) -> Result<(u64, &'p str), Errno> {
        let text = core::str::from_utf8(path).map_err(|_| Errno::OutOfRange)?;
        let (dir, name) = text.rsplit_once('/').unwrap_or(("", text));
        Ok((self.walk(from, dir.as_bytes())?, name))
    }

    /// Put a node at `path` holding `data`.
    pub fn put(&self, path: &str, kind: FileKind, data: &[u8]) -> u64 {
        let (dir, name) = self.split(ROOT, path.as_bytes()).expect("its directory");
        let id = {
            let mut next = self.next.borrow_mut();
            *next += 1;
            *next
        };
        let mut nodes = self.nodes.borrow_mut();
        let mut node = Self::fresh(kind, dir);
        node.data = data.to_vec();
        nodes.insert(id, node);
        nodes
            .get_mut(&dir)
            .expect("a directory")
            .children
            .insert(String::from(name), id);
        id
    }

    /// The names in the directory `id`.
    pub fn names(&self, id: u64) -> Vec<String> {
        self.nodes
            .borrow()
            .get(&id)
            .map(|node| node.children.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The bytes of the file at `path`.
    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        let id = self.walk(ROOT, path.as_bytes()).ok()?;
        self.nodes.borrow().get(&id).map(|node| node.data.clone())
    }
}

impl Fs for MemoryFs {
    type Node = MemRef;

    fn redeem(&self, _grantor: ProcId, handle: u64) -> Result<MemRef, Errno> {
        match handle {
            1 => Ok(MemRef {
                id: ROOT,
                desc: self.desc(),
                position: AtomicUsize::new(0),
            }),
            _ => Err(Errno::NotFound),
        }
    }

    fn open(&self, root: &MemRef, path: &[u8], how: How) -> Result<MemRef, Errno> {
        let id = match how {
            How::CreateFile | How::CreateDirectory => {
                let (dir, name) = self.split(root.id, path)?;
                if self
                    .denied_writes
                    .borrow()
                    .iter()
                    .any(|denied| denied.as_slice() == path)
                {
                    return Err(Errno::PermissionDenied);
                }
                if self.nodes.borrow()[&dir].children.contains_key(name) {
                    return Err(Errno::AlreadyExists);
                }
                let kind = if how == How::CreateFile {
                    FileKind::Regular
                } else {
                    FileKind::Directory
                };
                let full = core::str::from_utf8(path).map_err(|_| Errno::OutOfRange)?;
                self.put(full, kind, b"")
            }
            _ => {
                let id = self.walk(root.id, path)?;
                let kind = self.nodes.borrow()[&id].kind;
                match (how, kind) {
                    (How::Directory, FileKind::Regular) => return Err(Errno::NotADirectory),
                    (How::Read | How::Write | How::ReadWrite, FileKind::Directory) => {
                        return Err(Errno::IsADirectory);
                    }
                    _ => {}
                }
                let leaves = match how {
                    How::Read => Some(LeaseLevel::READ_HANDLE),
                    How::Write | How::ReadWrite => Some(LeaseLevel::NONE),
                    _ => None,
                };
                if leaves.is_some_and(|leaves| self.held_back(id, leaves)) {
                    return Err(Errno::WouldBlock);
                }
                id
            }
        };
        Ok(MemRef {
            id,
            desc: self.desc(),
            position: AtomicUsize::new(0),
        })
    }

    fn stat(&self, node: &MemRef) -> Result<FileStat, Errno> {
        let nodes = self.nodes.borrow();
        let held = nodes.get(&node.id).ok_or(Errno::Stale)?;
        Ok(FileStat {
            kind: held.kind,
            acl: false,
            nlink: held.nlink,
            size: held.data.len() as u64,
            allocated: (held.data.len() as u64).next_multiple_of(4096),
            mode: 0o640,
            uid: 1001,
            gid: 100,
            id: FileId {
                volume: VOLUME,
                node: node.id,
            },
            times: held.times,
            content_gen: 0,
        })
    }

    fn read(&self, node: &MemRef, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let nodes = self.nodes.borrow();
        let data = &nodes.get(&node.id).ok_or(Errno::Stale)?.data;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let end = (start + buf.len()).min(data.len());
        buf[..end - start].copy_from_slice(&data[start..end]);
        Ok(end - start)
    }

    fn write(&self, node: &MemRef, offset: u64, bytes: &[u8]) -> Result<usize, Errno> {
        let mut nodes = self.nodes.borrow_mut();
        let data = &mut nodes.get_mut(&node.id).ok_or(Errno::Stale)?.data;
        let start = usize::try_from(offset).map_err(|_| Errno::NoSpace)?;
        let end = start.checked_add(bytes.len()).ok_or(Errno::NoSpace)?;
        lengthen(data, end as u64)?;
        data[start..end].copy_from_slice(bytes);
        Ok(bytes.len())
    }

    fn truncate(&self, node: &MemRef, size: u64) -> Result<(), Errno> {
        let mut nodes = self.nodes.borrow_mut();
        let data = &mut nodes.get_mut(&node.id).ok_or(Errno::Stale)?.data;
        lengthen(data, size)?;
        data.truncate(usize::try_from(size).map_err(|_| Errno::NoSpace)?);
        Ok(())
    }

    fn sync(&self, _node: &MemRef) -> Result<(), Errno> {
        Ok(())
    }

    fn set_times(
        &self,
        node: &MemRef,
        accessed: Option<Time64>,
        modified: Option<Time64>,
    ) -> Result<(), Errno> {
        let mut nodes = self.nodes.borrow_mut();
        let held = nodes.get_mut(&node.id).ok_or(Errno::Stale)?;
        if let Some(accessed) = accessed {
            held.times.accessed = accessed;
        }
        if let Some(modified) = modified {
            held.times.modified = modified;
        }
        Ok(())
    }

    fn volume(&self, _node: &MemRef) -> Result<(u32, u64, u64, u64), Errno> {
        Ok((UNIT, 1000, 500, AVAILABLE_UNITS))
    }

    fn list(&self, dir: &MemRef, restart: bool, out: &mut Vec<Listed>) -> Result<(), Errno> {
        if restart {
            dir.position.store(0, Ordering::Relaxed);
        }
        let nodes = self.nodes.borrow();
        let held = nodes.get(&dir.id).ok_or(Errno::Stale)?;
        let at = dir.position.load(Ordering::Relaxed);
        // Two names a batch, so a listing is read in more than one.
        for (name, id) in held.children.iter().skip(at).take(2) {
            out.push(Listed {
                name: name.clone(),
                kind: nodes[id].kind,
            });
        }
        dir.position.store(at + out.len(), Ordering::Relaxed);
        Ok(())
    }

    fn unlink(
        &self,
        root: &MemRef,
        path: &[u8],
        directory: bool,
        expect: FileId,
    ) -> Result<(), Errno> {
        let id = self.walk(root.id, path)?;
        if id != expect.node {
            return Err(Errno::Stale);
        }
        if self.held_back(id, LeaseLevel::READ_WRITE) {
            return Err(Errno::WouldBlock);
        }
        let (dir, name) = self.split(root.id, path)?;
        let mut nodes = self.nodes.borrow_mut();
        let node = nodes.get(&id).ok_or(Errno::Stale)?;
        match (directory, node.kind) {
            (true, FileKind::Regular) => return Err(Errno::NotADirectory),
            (false, FileKind::Directory) => return Err(Errno::IsADirectory),
            (true, _) if !node.children.is_empty() => return Err(Errno::NotEmpty),
            _ => {}
        }
        nodes
            .get_mut(&dir)
            .ok_or(Errno::Stale)?
            .children
            .remove(name);
        Ok(())
    }

    fn rename(&self, root: &MemRef, from: &[u8], to: &[u8], replace: bool) -> Result<(), Errno> {
        let id = self.walk(root.id, from)?;
        let replaced = self.walk(root.id, to).ok().filter(|_| replace);
        if self.held_back(id, LeaseLevel::READ_WRITE)
            || replaced.is_some_and(|replaced| self.held_back(replaced, LeaseLevel::READ_WRITE))
        {
            return Err(Errno::WouldBlock);
        }
        let (from_dir, from_name) = self.split(root.id, from)?;
        let (to_dir, to_name) = self.split(root.id, to)?;
        let mut nodes = self.nodes.borrow_mut();
        if nodes[&to_dir].children.contains_key(to_name) && !replace {
            return Err(Errno::AlreadyExists);
        }
        nodes
            .get_mut(&from_dir)
            .ok_or(Errno::Stale)?
            .children
            .remove(from_name);
        nodes
            .get_mut(&to_dir)
            .ok_or(Errno::Stale)?
            .children
            .insert(String::from(to_name), id);
        nodes.get_mut(&id).ok_or(Errno::Stale)?.parent = to_dir;
        Ok(())
    }

    fn link(&self, root: &MemRef, existing: &[u8], new: &[u8]) -> Result<(), Errno> {
        let id = self.walk(root.id, existing)?;
        let (dir, name) = self.split(root.id, new)?;
        let mut nodes = self.nodes.borrow_mut();
        if nodes[&dir].children.contains_key(name) {
            return Err(Errno::AlreadyExists);
        }
        nodes
            .get_mut(&dir)
            .ok_or(Errno::Stale)?
            .children
            .insert(String::from(name), id);
        nodes.get_mut(&id).ok_or(Errno::Stale)?.nlink += 1;
        Ok(())
    }

    fn may(&self, _root: &MemRef, path: &[u8], want: Want) -> bool {
        want == Want::Read
            || !self
                .denied_writes
                .borrow()
                .iter()
                .any(|denied| denied.as_slice() == path)
    }

    fn region(&self, node: &MemRef, offset: u64, data: bool) -> Result<Option<u64>, Errno> {
        let nodes = self.nodes.borrow();
        let bytes = &nodes.get(&node.id).ok_or(Errno::Stale)?.data;
        let size = bytes.len() as u64;
        if offset >= size {
            return Ok(None);
        }
        // A run of zero bytes is a hole.
        let at = usize::try_from(offset).unwrap_or(usize::MAX);
        let found = bytes[at..].iter().position(|&byte| (byte != 0) == data);
        Ok(Some(found.map_or(size, |found| offset + found as u64)))
    }

    fn punch(&self, node: &MemRef, offset: u64, length: u64) -> Result<(), Errno> {
        let mut nodes = self.nodes.borrow_mut();
        let data = &mut nodes.get_mut(&node.id).ok_or(Errno::Stale)?.data;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let end = usize::try_from(offset.saturating_add(length))
            .unwrap_or(usize::MAX)
            .min(data.len());
        data[start..end].fill(0);
        Ok(())
    }

    fn attr(&self, node: &MemRef, key: &[u8], buf: &mut [u8]) -> Result<Option<usize>, Errno> {
        let nodes = self.nodes.borrow();
        let Some(value) = nodes.get(&node.id).ok_or(Errno::Stale)?.attrs.get(key) else {
            return Ok(None);
        };
        let len = value.len().min(buf.len());
        buf[..len].copy_from_slice(&value[..len]);
        Ok(Some(value.len()))
    }

    fn set_attr(&self, node: &MemRef, key: &[u8], value: &[u8]) -> Result<(), Errno> {
        if !self.attributes {
            return Err(Errno::NotSupported);
        }
        let mut nodes = self.nodes.borrow_mut();
        nodes
            .get_mut(&node.id)
            .ok_or(Errno::Stale)?
            .attrs
            .insert(key.to_vec(), value.to_vec());
        Ok(())
    }

    fn descriptor(&self, node: &MemRef) -> u32 {
        node.desc
    }

    fn lease(&self, node: &MemRef, level: LeaseLevel) -> Result<(), Errno> {
        let breaking = self.breaking.borrow().get(&node.desc).copied();
        let raise = !self
            .held
            .borrow()
            .get(&node.desc)
            .is_some_and(|(_, held)| held.contains(level));
        if raise {
            if breaking.is_some() {
                return Err(Errno::Busy);
            }
            if let Some(refusal) = *self.lease_refusal.borrow() {
                return Err(refusal);
            }
            let room = self.opened_elsewhere.borrow().get(&node.id).copied();
            if room.is_some_and(|room| !room.contains(level)) {
                return Err(Errno::Busy);
            }
        }
        if breaking.is_some_and(|to| to.contains(level)) {
            self.breaking.borrow_mut().remove(&node.desc);
        }
        if level.is_none() {
            self.held.borrow_mut().remove(&node.desc);
        } else {
            self.held.borrow_mut().insert(node.desc, (node.id, level));
        }
        Ok(())
    }

    fn watch(&self, dir: &MemRef, _latency_ns: u64) -> Result<(), Errno> {
        if self.nodes.borrow().get(&dir.id).map(|node| node.kind) != Some(FileKind::Directory) {
            return Err(Errno::NotADirectory);
        }
        let mut watches = self.watches.borrow_mut();
        if watches.contains_key(&dir.desc) {
            return Err(Errno::AlreadyExists);
        }
        watches.insert(
            dir.desc,
            ArmedWatch {
                folder: dir.id,
                held: Vec::new(),
                gone: false,
            },
        );
        Ok(())
    }

    fn drain_watch(&self, dir: &MemRef, out: &mut Vec<Seen>) -> Result<Drained, Errno> {
        let mut watches = self.watches.borrow_mut();
        let armed = watches.get_mut(&dir.desc).ok_or(Errno::NotFound)?;
        if armed.gone {
            return Ok(Drained::Gone);
        }
        out.append(&mut armed.held);
        Ok(Drained::Changes)
    }

    fn lease_breaks(&self, out: &mut Vec<LeaseBreakRecord>) -> Result<(), Errno> {
        out.clear();
        let held = self.held.borrow();
        for (desc, to) in self.breaking.borrow().iter() {
            let level = held.get(desc).map_or(LeaseLevel::NONE, |(_, level)| *level);
            out.push(LeaseBreakRecord {
                fd: *desc,
                status: LeaseStatus {
                    held: level,
                    breaking_to: Some(*to),
                },
            });
        }
        Ok(())
    }
}
