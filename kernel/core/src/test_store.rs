//! An in-memory root volume for host tests of the boot-time readers: an
//! arbitrary directory tree with per-node records, counting its lookups.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::{
    DirEntry, DirVisit, FilesystemRead, FilesystemSecurity, NodeId, NodeInfo, NodeKind,
    NodeSecurity, NodeTimes, Unpinned,
};
use tairix_abi::driver::DriverError;

pub(crate) const ROOT_ID: u64 = 1;

/// One node in the mock root volume's tree.
pub(crate) struct MockNode {
    kind: NodeKind,
    /// Child `(name, node-id)` pairs, in stable enumeration order.
    children: Vec<(String, u64)>,
    /// File contents (empty for directories); also the reported size
    /// unless [`MockNode::reported_size`] overrides it.
    content: Vec<u8>,
    /// An explicit `stat` size overriding `content.len()` (models a
    /// short-read driver whose stated size exceeds its readable bytes).
    reported_size: Option<u64>,
    /// The record the driver reports for the node.
    security: NodeSecurity,
}

impl MockNode {
    fn dir() -> Self {
        Self {
            kind: NodeKind::Directory,
            children: Vec::new(),
            content: Vec::new(),
            reported_size: None,
            // Searchable + readable by the uid-0 boot identity.
            security: NodeSecurity::new(0o755, 0, 0),
        }
    }

    fn file() -> Self {
        Self {
            kind: NodeKind::RegularFile,
            children: Vec::new(),
            content: Vec::new(),
            reported_size: None,
            security: NodeSecurity::new(0o644, 0, 0),
        }
    }
}

/// A mock root-volume driver presenting an arbitrary directory tree,
/// mirroring the structural surface arxfs reports for the
/// mkimage-authored root.
pub(crate) struct MockStore {
    nodes: BTreeMap<u64, MockNode>,
    next: u64,
    /// Every name lookup the driver has answered, so a test can count walks.
    pub(crate) lookups: usize,
}

impl MockStore {
    /// A store with the four top-level dirs absent except `/System`
    /// — only the root exists until [`Self::add`] builds paths.
    pub(crate) fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(ROOT_ID, MockNode::dir());
        Self {
            nodes,
            next: ROOT_ID + 1,
            lookups: 0,
        }
    }

    fn alloc(&mut self, node: MockNode) -> u64 {
        let id = self.next;
        self.next += 1;
        self.nodes.insert(id, node);
        id
    }

    /// Resolve `name` under `dir`, returning the child id if present.
    fn child(&self, dir: u64, name: &str) -> Option<u64> {
        self.nodes
            .get(&dir)?
            .children
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, id)| *id)
    }

    /// Ensure a directory chain exists, returning the deepest dir's id.
    fn ensure_dirs(&mut self, components: &[&str]) -> u64 {
        let mut cur = ROOT_ID;
        for &comp in components {
            cur = if let Some(id) = self.child(cur, comp) {
                id
            } else {
                let id = self.alloc(MockNode::dir());
                self.nodes
                    .get_mut(&cur)
                    .expect("parent exists")
                    .children
                    .push((comp.to_string(), id));
                id
            };
        }
        cur
    }

    /// Add a regular file at an absolute path, creating intermediate dirs.
    pub(crate) fn add_file(&mut self, path: &str) {
        self.add_file_with(path, &[]);
    }

    /// Add a regular file with `content` at an absolute path, returning its
    /// node id so a test can adjust its security record or size.
    pub(crate) fn add_file_with(&mut self, path: &str, content: &[u8]) -> u64 {
        let comps: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let (name, dirs) = comps.split_last().expect("non-empty path");
        let parent = self.ensure_dirs(dirs);
        let mut node = MockNode::file();
        node.content = content.to_vec();
        let id = self.alloc(node);
        self.nodes
            .get_mut(&parent)
            .expect("parent exists")
            .children
            .push(((*name).to_string(), id));
        id
    }

    /// Overwrite the size a node reports without changing its bytes — used
    /// to model a driver whose `stat` size and `read` byte count disagree
    /// (a short read).
    pub(crate) fn set_reported_size(&mut self, id: u64, size: u64) {
        self.nodes.get_mut(&id).expect("node exists").reported_size = Some(size);
    }

    /// Add a directory at an absolute path (creating intermediates),
    /// returning its id so a test can adjust its security record.
    pub(crate) fn add_dir(&mut self, path: &str) -> u64 {
        let comps: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        self.ensure_dirs(&comps)
    }

    pub(crate) fn set_security(&mut self, id: u64, security: NodeSecurity) {
        self.nodes.get_mut(&id).expect("node exists").security = security;
    }

    /// Add a symbolic link naming `target` at an absolute path.
    pub(crate) fn add_symlink(&mut self, path: &str, target: &str) {
        let id = self.add_file_with(path, target.as_bytes());
        self.nodes.get_mut(&id).expect("node exists").kind = NodeKind::Symlink;
    }
}

impl FilesystemRead for MockStore {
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
            size: n.reported_size.unwrap_or(n.content.len() as u64),
            allocated: n.content.len() as u64,
            times: NodeTimes::default(),
            content_gen: 0,
        })
    }

    fn lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        self.lookups += 1;
        let name = core::str::from_utf8(name).map_err(|_| DriverError::NotFound)?;
        match self.child(dir.raw(), name) {
            Some(id) => Ok(NodeId::from_raw(id)),
            None => Err(DriverError::NotFound),
        }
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
            .find(|(_, n)| n.children.iter().any(|&(_, child)| child == dir.raw()))
            .map(|(&id, _)| NodeId::from_raw(id))
            .ok_or(DriverError::NotFound)
    }

    fn read_link(&mut self, link: NodeId, out: &mut [u8]) -> Result<usize, DriverError> {
        let n = self.nodes.get(&link.raw()).ok_or(DriverError::NotFound)?;
        if n.kind != NodeKind::Symlink {
            return Err(DriverError::Unsupported);
        }
        let target = out
            .get_mut(..n.content.len())
            .ok_or(DriverError::BufferTooSmall)?;
        target.copy_from_slice(&n.content);
        Ok(n.content.len())
    }

    fn read_at(&mut self, file: NodeId, offset: u64, buf: &mut [u8]) -> Result<usize, DriverError> {
        // The enumeration never reads file bytes (the
        // load gate does), but `DriverImageReader::read_image` does, so the
        // mock serves the node's content from `offset`.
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

impl FilesystemSecurity for MockStore {
    fn security(&mut self, node: NodeId) -> Result<NodeSecurity, DriverError> {
        self.nodes
            .get(&node.raw())
            .map(|n| n.security)
            .ok_or(DriverError::NotFound)
    }

    fn set_security(&mut self, _node: NodeId, _security: NodeSecurity) -> Result<(), DriverError> {
        // The driver store is a read path; a security write is refused.
        Err(DriverError::Unsupported)
    }
}
