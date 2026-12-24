//! The side of HostFS that holds the files: the session's roots, each a
//! directory held open, served through `lib/fscopy`'s tree seam, so every
//! name is reached from a held directory and nothing resolves outside its
//! root; and `Transfer`, the files delivered to the session (`transfer`).
//!
//! - **Names.** A RISC OS leaf crosses to TAIRiX's spelling through
//!   `lib/fsmeta`'s one conversion. A lookup ignores case and keeps it, as
//!   `FileCore`'s do: an exact match wins, and two names that differ only in
//!   case, with neither exact, are refused as ambiguous. A host name RISC OS
//!   could not hold is left out of a listing.
//! - **Metadata.** An object's load and execution words and attributes are
//!   its volume's `acorn.*` attributes where the volume keeps them, its
//!   decoded type and stamp standing over the words as the desktop reads
//!   them; else a `,xxx` suffix gives its type, and else the canonical
//!   filetype of what its name says it holds, or Data; the stamp is its
//!   modification time as a RISC OS clock reading it stamps it, to the
//!   centisecond, or unset beyond 1900 to 2248. A read of them the host
//!   refuses refuses the request
//!   rather than guess. Written where the volume keeps them, every key the
//!   object carries so none contradicts another, else as the suffix and the
//!   time; an untyped stamp nothing can keep is refused, never dropped, and
//!   refused before a save empties the file it would have replaced.
//! - **Attributes.** A file is opened to read only where its attributes let
//!   it be read, and to write only where they let it be written; a locked
//!   object is neither saved over, deleted nor renamed.
//! - **Open files.** One may be deleted, renamed or saved over, as RISC OS
//!   5's HostFS lets it. Its stamp is read and written through the file
//!   itself, a suffix renamed in only while the path it was opened by still
//!   finds it; a refused close leaves it open.

mod transfer;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_abi::time::Time64;
use tairix_abi::{
    Errno, FileId, FileKind, FileStat, NodeExpect, RenameFlags, StampChange, TimesChange,
    UnlinkFlags,
};
use tairix_browse::{canonical_filetype, document_filetype, media_for_name};
use tairix_fscopy::tree::{unlink_node, Creation, Dir, FileAccess, Node, WriteAt};
use tairix_fscopy::{Source, Target};
use tairix_fsmeta::preset::acorn::fileswitch::{
    LOCKED, OWNER_READ, OWNER_WRITE, PUBLIC_READ, PUBLIC_WRITE,
};
use tairix_fsmeta::preset::acorn::{self, Filetype, LoadExec};

use super::protocol::{
    Kind, Object, Refusal, Reply, Request, Version, ENTRIES_MOST, NAME_MOST, ROOTS_MOST,
};
use transfer::Transfer;

/// The most entries of one directory the server reads, the bound a name is
/// looked up within ([`acorn::LISTING_MOST`]): a containment bound on what one
/// listing costs, no RISC OS directory holding more.
pub const ENTRIES_BOUND: usize = acorn::LISTING_MOST;

/// The most files the session may hold open at once, FileSwitch's own bound.
const FILES: usize = crate::fileswitch::open::HANDLES as usize;

/// What a file and a directory HostFS makes are born with, less the umask.
const FILE_MODE: u32 = 0o666;
const DIR_MODE: u32 = 0o777;

/// A root as the server is given it: the directory, the name of its folder,
/// and whether the session may write to it.
pub struct Given<D> {
    /// The directory, held.
    pub dir: D,
    /// Its folder's name, as TAIRiX spells it.
    pub name: String,
    /// Whether it may be written.
    pub writable: bool,
}

/// A root the server holds: its directory, its disc's name, whether the
/// session may write to it, the node it is, for one handed over again, and,
/// for a folder handed over, its leaf in the disc's root, which holds it
/// alone so its whole name ends in its own as RISC OS would have it.
struct Held<D> {
    dir: D,
    disc: Vec<u8>,
    writable: bool,
    node: Option<FileId>,
    folder: Option<Vec<u8>>,
}

/// Where a request's path lies on a held root's disc.
#[derive(Clone, Copy)]
enum Within<'p> {
    /// The root of a handed folder's disc, which holds the folder alone.
    Disc,
    /// Beside the folder in its disc's root, where nothing is or may be put;
    /// `deeper` where the path goes on through what is not there.
    Beside { deeper: bool },
    /// Beneath the held directory, the empty path the directory itself.
    Held(&'p [u8]),
}

impl<D> Held<D> {
    /// Where `path` lies on this root's disc.
    fn within<'p>(&self, path: &'p [u8]) -> Within<'p> {
        let Some(folder) = &self.folder else {
            return Within::Held(path);
        };
        if path.is_empty() {
            return Within::Disc;
        }
        let (first, rest) = match path.iter().position(|&b| b == b'.') {
            Some(dot) => (&path[..dot], Some(&path[dot + 1..])),
            None => (path, None),
        };
        if !tairix_obey::name::is_wild(first) && acorn::names_match(first, folder) {
            Within::Held(rest.unwrap_or_default())
        } else {
            Within::Beside {
                deeper: rest.is_some(),
            }
        }
    }
}

/// A folder handed over, as its session names it: its disc, and its leaf in
/// that disc's root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Placed {
    /// The disc's name.
    pub disc: Vec<u8>,
    /// The folder's leaf in the disc's root.
    pub leaf: Vec<u8>,
}

/// A root a request names: one the server holds, or `Transfer`.
enum Reached<'a, D> {
    Held(&'a Held<D>),
    Transfer,
}

/// Where an open file's bytes are: a file the server opened, or a delivered
/// one, by its number on `Transfer`.
enum Body<F> {
    Own(Owned<F>),
    Delivered(usize),
}

/// A file the server opened on one of the session's roots: the file, the
/// node it is, the path it was opened by, and the name that path found it
/// under, which types it once no name of it is known.
struct Owned<F> {
    file: F,
    node: FileId,
    root: u32,
    path: Vec<u8>,
    leaf: String,
}

/// A file the session holds open.
struct Open<F> {
    body: Body<F>,
    writable: bool,
}

/// Where the name an open file was found under lies now.
enum Named<'a, D> {
    /// Its path still finds it, in this directory, whose root may be written.
    Changeable(&'a D),
    /// Its path still finds it, in a root handed over again read-only.
    Protected,
    /// Its name has gone, or holds another node.
    Lost,
}

/// The last directory listed, its entries in the order a listing gives them,
/// kept while the directory is unchanged so a listing read a page at a time
/// is read once.
struct Listed {
    root: u32,
    path: Vec<u8>,
    stamp: (Time64, u64),
    entries: Vec<(Vec<u8>, Object)>,
}

/// The server of a session's roots.
///
/// A root is numbered by its place, `Transfer` holding the place after the
/// roots the session started with, so a root added later takes the next and
/// no number a request already names moves.
pub struct Server<D: Dir> {
    roots: Vec<Held<D>>,
    /// The number `Transfer` holds.
    transfer_at: usize,
    own: bool,
    transfer: Transfer<D::File>,
    transfer_disc: Vec<u8>,
    seed: [u8; 16],
    files: Vec<Option<Open<D::File>>>,
    epoch: u32,
    listed: Option<Listed>,
    read: Vec<u8>,
}

/// Roots and files being added to a server, all let go again on drop unless
/// committed ([`Server::adding`]), and a write grant a root held before was
/// handed over again with given back.
pub struct Adding<'a, D: Dir> {
    server: &'a mut Server<D>,
    roots: usize,
    deliveries: usize,
    /// Each root held before that was handed over again writable, by its
    /// place, and the directory its read-only grant held.
    widened: Vec<(usize, D)>,
}

/// Why a root could not be held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unrooted {
    /// The session holds [`ROOTS_MOST`] discs, `Transfer` among them.
    Full,
    /// There was no memory for another.
    NoMemory,
    /// The folder's name has no RISC OS spelling.
    Unnamed,
}

impl<D: Dir> Adding<'_, D> {
    /// The folder `root` held as a disc of its own, numbered after every
    /// root already held, its disc named for it and its root holding it: the
    /// disc of the root already held where `node` is one, so a folder handed
    /// over again is the disc it was, held with the access its new grant
    /// gives. Answers where it was placed.
    ///
    /// # Errors
    ///
    /// [`Unrooted::Full`] past [`ROOTS_MOST`] discs, [`Unrooted::Unnamed`]
    /// for a folder RISC OS could not name, and [`Unrooted::NoMemory`] with
    /// no memory for another.
    pub fn add_root(&mut self, root: Given<D>, node: FileId) -> Result<Placed, Unrooted> {
        let server = &mut *self.server;
        if let Some(at) = server.roots.iter().position(|held| held.node == Some(node)) {
            let placed = server
                .roots
                .get(at)
                .and_then(|held| {
                    Some(Placed {
                        disc: tairix_util::fallible::copied(&held.disc)?,
                        leaf: tairix_util::fallible::copied(held.folder.as_deref()?)?,
                    })
                })
                .ok_or(Unrooted::NoMemory)?;
            self.regrant(at, root)?;
            return Ok(placed);
        }
        if server.roots.len() + 1 >= ROOTS_MOST {
            return Err(Unrooted::Full);
        }
        let leaf = acorn::listed_as(&root.name).ok_or(Unrooted::Unnamed)?;
        let leaf = tairix_util::fallible::copied(leaf.as_bytes()).ok_or(Unrooted::NoMemory)?;
        let disc = unique_disc(
            &root.name,
            &taken(&server.roots, Some(&server.transfer_disc)),
        );
        let placed = Placed {
            disc: tairix_util::fallible::copied(&disc).ok_or(Unrooted::NoMemory)?,
            leaf: tairix_util::fallible::copied(&leaf).ok_or(Unrooted::NoMemory)?,
        };
        server
            .roots
            .try_reserve(1)
            .map_err(|_| Unrooted::NoMemory)?;
        server.roots.push(Held {
            dir: root.dir,
            disc,
            writable: root.writable,
            node: Some(node),
            folder: Some(leaf),
        });
        Ok(placed)
    }

    /// The root at `at`, handed over again as `root`, held with the access
    /// that grant gives: a write grant given back should what adds it be let
    /// go, a read-only one taken whatever becomes of that, so no write grant
    /// outlives a read-only one.
    fn regrant(&mut self, at: usize, root: Given<D>) -> Result<(), Unrooted> {
        let held_before = at < self.roots;
        let Some(held) = self.server.roots.get_mut(at) else {
            return Ok(());
        };
        if held.writable == root.writable {
            return Ok(());
        }
        if root.writable && held_before {
            self.widened
                .try_reserve(1)
                .map_err(|_| Unrooted::NoMemory)?;
            let narrow = core::mem::replace(&mut held.dir, root.dir);
            held.writable = true;
            self.widened.push((at, narrow));
        } else {
            held.dir = root.dir;
            held.writable = root.writable;
        }
        Ok(())
    }

    /// `file`, delivered to the session by a drop or an open as `name`, put
    /// on `Transfer` in a directory of its own, writable where `writable`:
    /// its whole name, as RISC OS spells it, appended to `whole`.
    ///
    /// # Errors
    ///
    /// [`Refusal::BadName`] where `name` crosses to no RISC OS leaf, and
    /// [`Refusal::Failed`] where there is no room for another delivery.
    pub fn deliver(
        &mut self,
        name: &str,
        file: D::File,
        writable: bool,
        whole: &mut Vec<u8>,
    ) -> Result<(), Refusal> {
        let server = &mut *self.server;
        let start = whole.len();
        whole
            .try_reserve_exact(
                super::NAME.len()
                    + server.transfer_disc.len()
                    + transfer::PATH_MOST
                    + b"::.$.".len(),
            )
            .map_err(|_| Refusal::Failed)?;
        whole.extend_from_slice(super::NAME.as_bytes());
        whole.extend_from_slice(b"::");
        whole.extend_from_slice(&server.transfer_disc);
        whole.extend_from_slice(b".$.");
        server
            .transfer
            .deliver(name, file, writable, whole)
            .inspect_err(|_| whole.truncate(start))
    }

    /// What was added kept.
    pub fn commit(mut self) {
        self.roots = self.server.roots.len();
        self.deliveries = self.server.transfer.delivered();
        self.widened.clear();
    }
}

impl<D: Dir> Drop for Adding<'_, D> {
    fn drop(&mut self) {
        self.server.roots.truncate(self.roots);
        self.server.transfer.truncate(self.deliveries);
        for (at, narrow) in self.widened.drain(..) {
            if let Some(held) = self.server.roots.get_mut(at) {
                held.dir = narrow;
                held.writable = false;
            }
        }
    }
}

impl<D: Dir> Server<D> {
    /// The server of `own`, the session's own disc, then `given`, each
    /// root's disc named for its folder, and of `Transfer` after them, each
    /// name made unique; its read-cache seed `seed`, and its handles carrying
    /// `epoch` so one of an earlier session reaches none of this one's files.
    #[must_use]
    pub fn new(own: Option<Given<D>>, given: Vec<Given<D>>, seed: [u8; 16], epoch: u32) -> Self {
        let has_own = own.is_some();
        let mut roots: Vec<Held<D>> = Vec::new();
        for root in own.into_iter().chain(given).take(ROOTS_MOST - 1) {
            let disc = unique_disc(&root.name, &taken(&roots, None));
            roots.push(Held {
                dir: root.dir,
                disc,
                writable: root.writable,
                node: None,
                folder: None,
            });
        }
        let transfer_disc = unique_disc(transfer::DISC, &taken(&roots, None));
        Self {
            transfer_at: roots.len(),
            roots,
            own: has_own,
            transfer: Transfer::new(),
            transfer_disc,
            seed,
            files: Vec::new(),
            epoch: epoch << 8,
            listed: None,
            read: Vec::new(),
        }
    }

    /// Roots and files added through the guard answered, each let go again
    /// unless [`Adding::commit`] is reached, so a launch that cannot be
    /// completed leaves the session holding nothing new. The guard borrows
    /// the server, so no request names what it adds before the commit.
    pub fn adding(&mut self) -> Adding<'_, D> {
        Adding {
            roots: self.roots.len(),
            deliveries: self.transfer.delivered(),
            widened: Vec::new(),
            server: self,
        }
    }

    /// The reply to the request `request` holds, appended to `out`; a request
    /// that does not decode is refused, and so is a reveal.
    pub fn serve(&mut self, request: &[u8], out: &mut Vec<u8>) {
        let _ = self.serve_revealing(request, out, &mut |_| Err(Refusal::Failed));
    }

    /// As [`Self::serve`], a directory a reveal names handed to `reveal`,
    /// which asks the desktop to show it: whether the request
    /// [`writes`](Request::writes).
    pub fn serve_revealing(
        &mut self,
        request: &[u8],
        out: &mut Vec<u8>,
        reveal: &mut dyn FnMut(&D) -> Result<(), Refusal>,
    ) -> bool {
        let request = Request::decode(request);
        let writes = request.as_ref().is_some_and(Request::writes);
        let reply = match request {
            Some(Request::Reveal { root, path }) => self
                .revealed(root, path, reveal)
                .map(|()| Answer::Reply(Reply::Done)),
            Some(request) => self.answer(&request),
            None => Err(Refusal::Failed),
        };
        match reply {
            Ok(Answer::Roots) => match self.discs() {
                Some(discs) => Reply::Roots {
                    seed: self.seed,
                    own: self.own,
                    discs,
                }
                .encode(out),
                None => Reply::Refused(Refusal::Failed).encode(out),
            },
            Ok(Answer::Reply(reply)) => reply.encode(out),
            Ok(Answer::Read) => Reply::Bytes(&self.read).encode(out),
            Err(refusal) => Reply::Refused(refusal).encode(out),
        }
        writes
    }

    /// Every disc's name, `Transfer`'s last; none where there is no room.
    fn discs(&self) -> Option<Vec<Vec<u8>>> {
        let mut discs = Vec::new();
        discs.try_reserve_exact(self.roots.len() + 1).ok()?;
        let (before, after) = self.roots.split_at(self.transfer_at);
        for disc in before
            .iter()
            .map(|held| held.disc.as_slice())
            .chain([self.transfer_disc.as_slice()])
            .chain(after.iter().map(|held| held.disc.as_slice()))
        {
            discs.push(tairix_util::fallible::copied(disc)?);
        }
        Some(discs)
    }

    fn answer(&mut self, request: &Request<'_>) -> Result<Answer, Refusal> {
        let reply = match *request {
            Request::Roots => return Ok(Answer::Roots),
            Request::Read { root, path } => {
                Reply::Object(nothing_missing(self.read_object(root, path))?)
            }
            Request::List {
                root,
                path,
                offset,
                count,
            } => self.list(root, path, offset, count)?,
            Request::Open { root, path, update } => self.open(root, path, update)?,
            Request::ReadBytes {
                handle,
                offset,
                length,
            } => {
                self.read_bytes(handle, offset, length)?;
                return Ok(Answer::Read);
            }
            Request::WriteBytes {
                handle,
                offset,
                bytes,
            } => {
                let wrote = self
                    .writable(handle)?
                    .write_at(u64::from(offset), bytes)
                    .map_err(refusal)?;
                Reply::Wrote(u32::try_from(wrote).unwrap_or(u32::MAX))
            }
            Request::SetExtent { handle, extent } => {
                self.writable(handle)?
                    .set_len(u64::from(extent))
                    .map_err(refusal)?;
                Reply::Done
            }
            Request::Sync { handle } => {
                self.held(handle)?.0.sync().map_err(refusal)?;
                Reply::Done
            }
            Request::ReadOpen { handle } => Reply::Object(self.read_open(handle)?),
            Request::Close { handle, stamp } => self.close(handle, stamp)?,
            Request::Create {
                root,
                path,
                load,
                exec,
                length,
            } => self.create(root, path, load, exec, length)?,
            Request::CreateDir {
                root,
                path,
                load,
                exec,
            } => self.create_dir(root, path, load, exec)?,
            Request::WriteInfo {
                root,
                path,
                load,
                exec,
                attributes,
            } => self.write_info(root, path, load, exec, attributes)?,
            Request::Delete { root, path } => {
                Reply::Object(nothing_missing(self.delete(root, path))?)
            }
            Request::Rename { root, from, to } => self.rename(root, from, to)?,
            // Answered with the reveal's own work, in [`Self::serve_revealing`].
            Request::Reveal { .. } => return Err(Refusal::Failed),
            Request::Space { root } => match self.root(root)? {
                Reached::Transfer => Reply::Space { free: 0, total: 0 },
                Reached::Held(held) => {
                    let stats = held.dir.volume_stats().map_err(refusal)?;
                    let block = u64::from(stats.block_size);
                    Reply::Space {
                        free: stats.free_blocks.saturating_mul(block),
                        total: stats.total_blocks.saturating_mul(block),
                    }
                }
            },
        };
        Ok(Answer::Reply(reply))
    }

    fn root(&self, root: u32) -> Result<Reached<'_, D>, Refusal> {
        let root = root as usize;
        let held = match root.cmp(&self.transfer_at) {
            core::cmp::Ordering::Less => self.roots.get(root),
            core::cmp::Ordering::Equal => return Ok(Reached::Transfer),
            core::cmp::Ordering::Greater => self.roots.get(root - 1),
        };
        held.map(Reached::Held).ok_or(Refusal::Unknown)
    }

    /// The root `root` names, the session allowed to write to it; none for
    /// `Transfer`, whose own rules decide.
    fn writable_root(&self, root: u32) -> Result<Option<&Held<D>>, Refusal> {
        match self.root(root)? {
            Reached::Transfer => Ok(None),
            Reached::Held(held) if held.writable => Ok(Some(held)),
            Reached::Held(_) => Err(Refusal::WriteProtected),
        }
    }

    /// The directory holding `path`'s last leaf, entered from `top` — none
    /// where it is `top` — and that leaf as RISC OS spells it; none for the
    /// root itself.
    fn parent(top: &D, path: &[u8]) -> Result<Option<Parent<D>>, Refusal> {
        if path.is_empty() {
            return Ok(None);
        }
        let mut leaves = path.split(|&b| b == b'.');
        let last = leaves.next_back().unwrap_or_default();
        let mut held: Option<D> = None;
        for leaf in leaves {
            let dir = held.as_ref().unwrap_or(top);
            let name = find(dir, leaf)?.ok_or(Refusal::NotFound)?;
            // A file is no directory to go through: what lies beyond it is
            // missing, as FileCore finds it.
            let entered = dir.enter(&name).map_err(|errno| match errno {
                Errno::NotADirectory => Refusal::NotFound,
                errno => refusal(errno),
            });
            held = Some(entered?);
        }
        Ok(Some((
            held,
            tairix_util::fallible::copied(last).ok_or(Refusal::Failed)?,
        )))
    }

    /// The directory `path` names beneath `root` handed to `reveal`: a file
    /// there is no directory, and `Transfer` is no folder of the desktop's.
    fn revealed(
        &self,
        root: u32,
        path: &[u8],
        reveal: &mut dyn FnMut(&D) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let Reached::Held(held) = self.root(root)? else {
            return Err(Refusal::Failed);
        };
        // A folder's disc's root is no folder of the desktop's; the folder
        // it holds is the nearest one.
        let path = match held.within(path) {
            Within::Disc => return reveal(&held.dir),
            Within::Beside { .. } => return Err(Refusal::NotFound),
            Within::Held(path) => path,
        };
        let Some((parent, leaf)) = Self::parent(&held.dir, path)? else {
            return reveal(&held.dir);
        };
        let dir = parent.as_ref().unwrap_or(&held.dir);
        let name = find(dir, &leaf)?.ok_or(Refusal::NotFound)?;
        let entered = dir.enter(&name).map_err(|errno| match errno {
            Errno::NotADirectory => Refusal::NotADirectory,
            errno => refusal(errno),
        })?;
        reveal(&entered)
    }

    /// The object `path` names beneath `root`.
    fn read_object(&self, root: u32, path: &[u8]) -> Result<Object, Refusal> {
        let held = match self.root(root)? {
            Reached::Transfer => return self.transfer.read(path),
            Reached::Held(held) => held,
        };
        let path = match held.within(path) {
            Within::Disc => return disc_root(&held.dir),
            Within::Beside { .. } => return Ok(Object::NOTHING),
            Within::Held(path) => path,
        };
        let top = &held.dir;
        let Some((held, leaf)) = Self::parent(top, path)? else {
            let stat = top.stat().map_err(refusal)?;
            return object(top, &stat, "");
        };
        let dir = held.as_ref().unwrap_or(top);
        let Some(name) = find(dir, &leaf)? else {
            return Ok(Object::NOTHING);
        };
        let node = dir.follow(&name, false).map_err(refusal)?;
        let stat = node.stat().map_err(refusal)?;
        if stat.kind == FileKind::Directory && is_link(dir, &name)? {
            return Ok(Object::NOTHING);
        }
        object(&node, &stat, &name)
    }

    fn list(
        &mut self,
        root: u32,
        path: &[u8],
        offset: u32,
        count: u32,
    ) -> Result<Reply<'static>, Refusal> {
        let top = match self.root(root)? {
            Reached::Transfer => return self.transfer.list(path, offset, count),
            Reached::Held(held) => held,
        };
        let path = match top.within(path) {
            Within::Disc => {
                let leaf = top.folder.as_deref().unwrap_or_default();
                let folder = [(
                    tairix_util::fallible::copied(leaf).ok_or(Refusal::Failed)?,
                    disc_root(&top.dir)?,
                )];
                return page(&folder, offset, count);
            }
            Within::Beside { .. } => return Err(Refusal::NotFound),
            Within::Held(path) => path,
        };
        let top = &top.dir;
        let held = match Self::parent(top, path)? {
            None => None,
            Some((held, leaf)) => {
                let dir = held.as_ref().unwrap_or(top);
                let name = find(dir, &leaf)?.ok_or(Refusal::NotFound)?;
                Some(dir.enter(&name).map_err(refusal)?)
            }
        };
        let dir = held.as_ref().unwrap_or(top);
        let stat = dir.stat().map_err(refusal)?;
        let stamp = (stat.times.modified, stat.content_gen);
        let kept = self.listed.as_ref().is_some_and(|listed| {
            listed.root == root && listed.path == path && listed.stamp == stamp
        });
        if !kept {
            let entries = listing(dir)?;
            self.listed = Some(Listed {
                root,
                path: tairix_util::fallible::copied(path).ok_or(Refusal::Failed)?,
                stamp,
                entries,
            });
        }
        let entries = self
            .listed
            .as_ref()
            .map_or(&[][..], |listed| &listed.entries[..]);
        page(entries, offset, count)
    }

    fn open(&mut self, root: u32, path: &[u8], update: bool) -> Result<Reply<'static>, Refusal> {
        let (body, extent, writable, version) = match self.root(root)? {
            Reached::Transfer => {
                let opened = self.transfer.open(path, update)?;
                (
                    Body::Delivered(opened.number),
                    opened.extent,
                    opened.writable,
                    opened.version,
                )
            }
            Reached::Held(held) => {
                if update && !held.writable {
                    return Err(Refusal::WriteProtected);
                }
                let within = match held.within(path) {
                    Within::Disc => return Err(Refusal::IsADirectory),
                    Within::Beside { .. } => return Err(Refusal::NotFound),
                    Within::Held(within) => within,
                };
                let (reached, leaf) =
                    Self::parent(&held.dir, within)?.ok_or(Refusal::IsADirectory)?;
                let dir = reached.as_ref().unwrap_or(&held.dir);
                let name = find(dir, &leaf)?.ok_or(Refusal::NotFound)?;
                let access = if update {
                    FileAccess::Both
                } else {
                    FileAccess::Read
                };
                let file = dir
                    .open_reached(&name, access, Creation::Existing, FILE_MODE)
                    .map_err(refusal)?;
                let stat = file.stat().map_err(refusal)?;
                let wanted = if update { OWNER_WRITE } else { OWNER_READ };
                if object(&file, &stat, &name)?.attributes & wanted == 0 {
                    return Err(Refusal::AccessViolation);
                }
                let extent = u32::try_from(stat.size).map_err(|_| Refusal::TooLarge)?;
                let owned = Owned {
                    file,
                    node: stat.id,
                    root,
                    path: tairix_util::fallible::copied(path).ok_or(Refusal::Failed)?,
                    leaf: name,
                };
                (Body::Own(owned), extent, update, version_of(&stat))
            }
        };
        let slot = match self.files.iter().position(Option::is_none) {
            Some(slot) => slot,
            None if self.files.len() < FILES && self.files.try_reserve(1).is_ok() => {
                self.files.push(None);
                self.files.len() - 1
            }
            None => return Err(Refusal::Failed),
        };
        self.files[slot] = Some(Open { body, writable });
        Ok(Reply::Opened {
            handle: self.epoch | u32::try_from(slot).unwrap_or(0),
            extent,
            writable,
            version,
        })
    }

    /// The slot `handle` names, refused where it is another server's.
    fn slot_of(&self, handle: u32) -> Result<usize, Refusal> {
        if handle & !0xFF == self.epoch {
            Ok((handle & 0xFF) as usize)
        } else {
            Err(Refusal::Unknown)
        }
    }

    /// The file the session holds open on `handle`, and its slot.
    fn open_on(&self, handle: u32) -> Result<(usize, &Open<D::File>), Refusal> {
        let slot = self.slot_of(handle)?;
        let open = self
            .files
            .get(slot)
            .and_then(Option::as_ref)
            .ok_or(Refusal::Unknown)?;
        Ok((slot, open))
    }

    /// The file on `handle`, and whether it was opened to write.
    fn held(&mut self, handle: u32) -> Result<(&mut D::File, bool), Refusal> {
        let slot = self.slot_of(handle)?;
        let Self {
            files, transfer, ..
        } = self;
        let open = files
            .get_mut(slot)
            .and_then(Option::as_mut)
            .ok_or(Refusal::Unknown)?;
        let writable = open.writable;
        let file = match &mut open.body {
            Body::Own(owned) => &mut owned.file,
            Body::Delivered(number) => transfer.file_mut(*number).ok_or(Refusal::Unknown)?,
        };
        Ok((file, writable))
    }

    /// `work` handed where the name `owned` has lies, and that name: the one
    /// the path it was opened by finds while it does, else the one it was
    /// opened under.
    fn named<T>(
        &self,
        owned: &Owned<D::File>,
        work: impl FnOnce(Named<'_, D>, &str) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let found = match self.root(owned.root)? {
            Reached::Held(held) => Self::still_named(held, owned)?.map(|found| (held, found)),
            Reached::Transfer => None,
        };
        match &found {
            Some((held, (parent, name))) if held.writable => work(
                Named::Changeable(parent.as_ref().unwrap_or(&held.dir)),
                name,
            ),
            Some((_, (_, name))) => work(Named::Protected, name),
            None => work(Named::Lost, &owned.leaf),
        }
    }

    /// The directory beneath `held` holding `owned` — none where it is the
    /// root's own — and its name there, while the path it was opened by
    /// still finds it.
    fn still_named(
        held: &Held<D>,
        owned: &Owned<D::File>,
    ) -> Result<Option<(Option<D>, String)>, Refusal> {
        let Within::Held(path) = held.within(&owned.path) else {
            return Ok(None);
        };
        let (parent, leaf) = match Self::parent(&held.dir, path) {
            Ok(Some(found)) => found,
            Ok(None) | Err(Refusal::NotFound) => return Ok(None),
            Err(refusal) => return Err(refusal),
        };
        let dir = parent.as_ref().unwrap_or(&held.dir);
        let Some(name) = find(dir, &leaf)? else {
            return Ok(None);
        };
        let node = match dir.open_node(&name) {
            Ok(node) => node.stat().map_err(refusal)?.id,
            Err(Errno::NotFound) => return Ok(None),
            Err(errno) => return Err(refusal(errno)),
        };
        Ok((node == owned.node).then_some((parent, name)))
    }

    /// What the file on `handle` is: the open file itself, typed by the name
    /// its path finds it under while it does, else by the one it was opened
    /// under.
    fn read_open(&self, handle: u32) -> Result<Object, Refusal> {
        let owned = match &self.open_on(handle)?.1.body {
            Body::Delivered(number) => return self.transfer.read_delivered(*number),
            Body::Own(owned) => owned,
        };
        let stat = owned.file.stat().map_err(refusal)?;
        self.named(owned, |_, leaf| object(&owned.file, &stat, leaf))
    }

    /// `open` restamped `load` and `exec` as it closes: the file itself, as
    /// RISC OS 5's HostFS restamps a file renamed or deleted while open, and a
    /// type its name must give written there only while its path still finds
    /// it and its root may be written. The open keeps the access it was opened
    /// with; a read-only grant since protects only its folder's names.
    fn restamp(&self, open: &Open<D::File>, load: u32, exec: u32) -> Result<(), Refusal> {
        let owned = match &open.body {
            Body::Delivered(number) => return self.transfer.restamp(*number, load, exec),
            Body::Own(owned) => owned,
        };
        let stat = owned.file.stat().map_err(refusal)?;
        self.named(owned, |named, leaf| {
            let attributes = object(&owned.file, &stat, leaf)?.attributes;
            let fixed = match named {
                Named::Changeable(_) => None,
                Named::Protected => Some((leaf, Refusal::WriteProtected)),
                Named::Lost => Some((leaf, Refusal::Unrepresentable)),
            };
            let stamping = keep_first(&owned.file, load, exec, attributes, fixed)?;
            stamping.finish(&owned.file)?;
            match named {
                Named::Changeable(dir) => {
                    retype(dir, leaf, &stamping, Some(&NodeExpect::of_node(owned.node)))
                }
                Named::Protected | Named::Lost => Ok(()),
            }
        })
    }

    /// The file on `handle`, refused where it was not opened to write.
    fn writable(&mut self, handle: u32) -> Result<&mut D::File, Refusal> {
        match self.held(handle)? {
            (file, true) => Ok(file),
            (_, false) => Err(Refusal::AccessViolation),
        }
    }

    fn read_bytes(&mut self, handle: u32, offset: u32, length: u32) -> Result<(), Refusal> {
        let length = length as usize;
        let mut read = core::mem::take(&mut self.read);
        read.clear();
        let filled = Self::fill(self.held(handle), &mut read, offset, length);
        self.read = read;
        filled
    }

    /// `length` bytes of `held` from `offset` into `read`, fewer at the file's
    /// end.
    fn fill(
        held: Result<(&mut D::File, bool), Refusal>,
        read: &mut Vec<u8>,
        offset: u32,
        length: usize,
    ) -> Result<(), Refusal> {
        let (file, _) = held?;
        read.try_reserve(length).map_err(|_| Refusal::Failed)?;
        read.resize(length, 0);
        let mut got = 0;
        while got < length {
            match file.read_at(u64::from(offset) + got as u64, &mut read[got..]) {
                Ok(0) => break,
                Ok(count) => got += count,
                Err(errno) => return Err(refusal(errno)),
            }
        }
        read.truncate(got);
        Ok(())
    }

    /// The file on `handle` closed, restamped first where it was opened to
    /// write; a refused stamp leaves it open, so the close can be asked again.
    fn close(&mut self, handle: u32, stamp: Option<(u32, u32)>) -> Result<Reply<'static>, Refusal> {
        let (slot, open) = self.open_on(handle)?;
        if let Some((load, exec)) = stamp.filter(|_| open.writable) {
            self.restamp(open, load, exec)?;
        }
        self.files[slot] = None;
        Ok(Reply::Done)
    }

    fn create(
        &mut self,
        root: u32,
        path: &[u8],
        load: u32,
        exec: u32,
        length: u32,
    ) -> Result<Reply<'static>, Refusal> {
        let Some(root) = self.writable_root(root)? else {
            return self.transfer.create(path, load, exec, length);
        };
        let path = match root.within(path) {
            Within::Disc => return Err(Refusal::IsADirectory),
            Within::Beside { deeper } => return Err(beside(deeper)),
            Within::Held(path) => path,
        };
        let top = &root.dir;
        let (held, leaf) = Self::parent(top, path)?.ok_or(Refusal::IsADirectory)?;
        let dir = held.as_ref().unwrap_or(top);
        if let Some(name) = find(dir, &leaf)? {
            save_over(dir, &name, load, exec, length)?;
        } else {
            save_new(dir, &crossed(&leaf)?, load, exec, length)?;
        }
        self.listed = None;
        Ok(Reply::Done)
    }

    fn create_dir(
        &mut self,
        root: u32,
        path: &[u8],
        load: u32,
        exec: u32,
    ) -> Result<Reply<'static>, Refusal> {
        let Some(root) = self.writable_root(root)? else {
            return match self.transfer.read(path)?.kind {
                Kind::Nothing => Err(Refusal::WriteProtected),
                _ => Err(Refusal::Exists),
            };
        };
        let path = match root.within(path) {
            Within::Disc => return Err(Refusal::Exists),
            Within::Beside { deeper } => return Err(beside(deeper)),
            Within::Held(path) => path,
        };
        let top = &root.dir;
        let (held, leaf) = Self::parent(top, path)?.ok_or(Refusal::Exists)?;
        let dir = held.as_ref().unwrap_or(top);
        if find(dir, &leaf)?.is_some() {
            return Err(Refusal::Exists);
        }
        let name = crossed(&leaf)?;
        dir.make_dir(&name, DIR_MODE).map_err(refusal)?;
        keep(dir, &name, load, exec, DEFAULT_ATTRIBUTES)?;
        self.listed = None;
        Ok(Reply::Done)
    }

    fn write_info(
        &mut self,
        root: u32,
        path: &[u8],
        load: u32,
        exec: u32,
        attributes: u8,
    ) -> Result<Reply<'static>, Refusal> {
        let Some(root) = self.writable_root(root)? else {
            return self.transfer.write_info(path, load, exec, attributes);
        };
        let path = match root.within(path) {
            Within::Disc => return Err(Refusal::AccessViolation),
            Within::Beside { .. } => return Err(Refusal::NotFound),
            Within::Held(path) => path,
        };
        let top = &root.dir;
        let (held, leaf) = Self::parent(top, path)?.ok_or(Refusal::AccessViolation)?;
        let dir = held.as_ref().unwrap_or(top);
        let name = find(dir, &leaf)?.ok_or(Refusal::NotFound)?;
        keep(dir, &name, load, exec, attributes)?;
        self.listed = None;
        Ok(Reply::Done)
    }

    fn delete(&mut self, root: u32, path: &[u8]) -> Result<Object, Refusal> {
        let Some(root) = self.writable_root(root)? else {
            return self.transfer.delete(path);
        };
        let path = match root.within(path) {
            Within::Disc => return Err(Refusal::AccessViolation),
            Within::Beside { .. } => return Ok(Object::NOTHING),
            Within::Held(path) => path,
        };
        let top = &root.dir;
        let (held, leaf) = Self::parent(top, path)?.ok_or(Refusal::AccessViolation)?;
        let dir = held.as_ref().unwrap_or(top);
        let Some(name) = find(dir, &leaf)? else {
            return Ok(Object::NOTHING);
        };
        let node = dir.open_node(&name).map_err(refusal)?;
        let stat = node.stat().map_err(refusal)?;
        let gone = object(&node, &stat, &name)?;
        if gone.attributes & LOCKED != 0 {
            return Err(Refusal::Locked);
        }
        let flags = if stat.kind == FileKind::Directory {
            UnlinkFlags::DIRECTORY
        } else {
            UnlinkFlags::EXPECT_NODE
        };
        let expect = NodeExpect::of_node(stat.id);
        dir.unlink(
            &name,
            flags,
            (stat.kind != FileKind::Directory).then_some(&expect),
        )
        .map_err(refusal)?;
        self.listed = None;
        Ok(gone)
    }

    fn rename(&mut self, root: u32, from: &[u8], to: &[u8]) -> Result<Reply<'static>, Refusal> {
        let Some(root) = self.writable_root(root)? else {
            return match self.transfer.read(from)?.kind {
                Kind::Nothing => Err(Refusal::NotFound),
                _ => Err(Refusal::WriteProtected),
            };
        };
        let from = match root.within(from) {
            Within::Disc | Within::Held(b"") => return Err(Refusal::AccessViolation),
            Within::Beside { .. } => return Err(Refusal::NotFound),
            Within::Held(from) => from,
        };
        let to = match root.within(to) {
            Within::Disc => return Err(Refusal::Exists),
            Within::Beside { deeper } => return Err(beside(deeper)),
            Within::Held(to) => to,
        };
        let top = &root.dir;
        let (from_held, from_leaf) = Self::parent(top, from)?.ok_or(Refusal::AccessViolation)?;
        let (to_held, to_leaf) = Self::parent(top, to)?.ok_or(Refusal::Exists)?;
        let from_dir = from_held.as_ref().unwrap_or(top);
        let to_dir = to_held.as_ref().unwrap_or(top);
        let from_name = find(from_dir, &from_leaf)?.ok_or(Refusal::NotFound)?;
        let node = from_dir.open_node(&from_name).map_err(refusal)?;
        let stat = node.stat().map_err(refusal)?;
        if object(&node, &stat, &from_name)?.attributes & LOCKED != 0 {
            return Err(Refusal::Locked);
        }
        drop(node);
        let suffix = suffix_of(&from_name);
        let to_name = match find(to_dir, &to_leaf)? {
            Some(taken) if !same_entry(from_dir, &from_name, to_dir, &taken) => {
                return Err(Refusal::Exists)
            }
            _ => {
                let mut name = crossed(&to_leaf)?;
                name.push_str(suffix);
                name
            }
        };
        from_dir
            .rename(
                &from_name,
                to_dir,
                &to_name,
                RenameFlags::NO_REPLACE.union(RenameFlags::EXPECT_NODE),
                Some(&NodeExpect::of_node(stat.id)),
            )
            .map_err(refusal)?;
        self.listed = None;
        Ok(Reply::Done)
    }
}

/// The directory holding a path's last leaf, none where it is the root, and
/// that leaf.
type Parent<D> = (Option<D>, Vec<u8>);

/// Why nothing may be made beside a handed folder in its disc's root: the
/// root holds the folder alone, and a path through what is not there leads
/// nowhere.
const fn beside(deeper: bool) -> Refusal {
    if deeper {
        Refusal::NotFound
    } else {
        Refusal::WriteProtected
    }
}

/// What a handed folder's disc's root is: a directory stamped as the folder
/// is, which nothing may be written to.
fn disc_root<D: Dir>(dir: &D) -> Result<Object, Refusal> {
    let stat = dir.stat().map_err(refusal)?;
    let folder = object(dir, &stat, "")?;
    Ok(Object {
        attributes: folder.attributes & !(OWNER_WRITE | PUBLIC_WRITE),
        ..folder
    })
}

/// Where the next page of a listing of `total` entries starts after one from
/// `first` to `end`: none only where that page found nothing left, as RISC
/// OS 5.30's HostFS and FileCore end a listing.
pub(super) fn next_page(first: usize, end: usize, total: usize) -> u32 {
    if first >= total {
        u32::MAX
    } else {
        u32::try_from(end).unwrap_or(u32::MAX)
    }
}

/// The page of `entries` from `offset`, at most `count` of them and
/// [`ENTRIES_MOST`], and where the next page starts.
fn page(entries: &[(Vec<u8>, Object)], offset: u32, count: u32) -> Result<Reply<'static>, Refusal> {
    let first = (offset as usize).min(entries.len());
    let end = first
        .saturating_add(count.min(ENTRIES_MOST) as usize)
        .min(entries.len());
    let next = next_page(first, end, entries.len());
    let mut page = Vec::new();
    page.try_reserve_exact(end - first)
        .map_err(|_| Refusal::Failed)?;
    for (name, object) in &entries[first..end] {
        page.push((
            tairix_util::fallible::copied(name).ok_or(Refusal::Failed)?,
            *object,
        ));
    }
    Ok(Reply::Entries {
        next,
        entries: page,
    })
}

/// A save over the file `name` in `dir`: emptied to `length` once `load` and
/// `exec` are known to be keepable, its attributes kept; refused, untouched,
/// where they forbid it.
fn save_over<D: Dir>(
    dir: &D,
    name: &str,
    load: u32,
    exec: u32,
    length: u32,
) -> Result<(), Refusal> {
    let node = dir.open_node(name).map_err(refusal)?;
    let stat = node.stat().map_err(refusal)?;
    if stat.kind == FileKind::Directory {
        return Err(Refusal::IsADirectory);
    }
    let attributes = object(&node, &stat, name)?.attributes;
    if attributes & LOCKED != 0 {
        return Err(Refusal::Locked);
    }
    if attributes & OWNER_WRITE == 0 {
        return Err(Refusal::AccessViolation);
    }
    let stamping = keep_first(&node, load, exec, attributes, None)?;
    drop(node);
    let mut file = dir
        .open_reached(name, FileAccess::Write, Creation::Truncate, FILE_MODE)
        .map_err(refusal)?;
    file.set_len(u64::from(length)).map_err(refusal)?;
    drop(file);
    keep_rest(dir, name, &stamping)
}

/// A save as the new file `name` in `dir`, `length` bytes long; nothing made
/// where `load` and `exec` cannot be kept.
fn save_new<D: Dir>(dir: &D, name: &str, load: u32, exec: u32, length: u32) -> Result<(), Refusal> {
    let mut file = dir
        .open_reached(name, FileAccess::Write, Creation::New, FILE_MODE)
        .map_err(refusal)?;
    let made = file.stat().map_err(refusal)?.id;
    let sized = file.set_len(u64::from(length)).map_err(refusal);
    drop(file);
    let kept = sized.and_then(|()| keep(dir, name, load, exec, DEFAULT_ATTRIBUTES));
    if kept.is_err() {
        // The refusal is the answer; the file this save made goes with it.
        let _ = unlink_node(dir, name, made);
    }
    kept
}

/// What [`Server::answer`] answers with: a reply, or one built from the
/// server's own state as it is encoded.
enum Answer {
    Roots,
    Read,
    Reply(Reply<'static>),
}

/// Each mode bit and the attribute it is: the owner's and the public's read
/// and write.
const MODE_ATTRIBUTES: [(u32, u8); 4] = [
    (0o400, OWNER_READ),
    (0o200, OWNER_WRITE),
    (0o004, PUBLIC_READ),
    (0o002, PUBLIC_WRITE),
];

/// What a file HostFS makes is given: read and write for its owner, read for
/// others.
const DEFAULT_ATTRIBUTES: u8 = OWNER_READ | OWNER_WRITE | PUBLIC_READ;

/// Whether `a` in `a_dir` and `b` in `b_dir` are one entry: a rename that
/// changes only a name's case.
fn same_entry<D: Dir>(a_dir: &D, a: &str, b_dir: &D, b: &str) -> bool {
    let id = |dir: &D, name: &str| {
        dir.open_node(name)
            .and_then(|node| node.stat())
            .map(|stat| stat.id)
    };
    matches!((id(a_dir, a), id(b_dir, b)), (Ok(x), Ok(y)) if x == y)
}

/// What a read or a deletion answers where its path leads nowhere: nothing
/// there, as FileCore answers.
fn nothing_missing(answer: Result<Object, Refusal>) -> Result<Object, Refusal> {
    match answer {
        Err(Refusal::NotFound) => Ok(Object::NOTHING),
        answer => answer,
    }
}

/// The RISC OS leaf `leaf` as TAIRiX spells it, a new object's name: refused
/// where it holds a wildcard, as FileCore refuses one.
fn crossed(leaf: &[u8]) -> Result<String, Refusal> {
    if tairix_obey::name::is_wild(leaf) {
        return Err(Refusal::Wild);
    }
    let crossed = acorn::leaf_from_riscos(leaf).map_err(|_| Refusal::BadName)?;
    let text = core::str::from_utf8(crossed.as_bytes()).map_err(|_| Refusal::BadName)?;
    let mut name = String::new();
    name.try_reserve_exact(text.len() + SUFFIX)
        .map_err(|_| Refusal::Failed)?;
    name.push_str(text);
    Ok(name)
}

/// The length of a `,xxx` suffix.
const SUFFIX: usize = 4;

/// The `,xxx` suffix `name` ends with, empty for none.
fn suffix_of(name: &str) -> &str {
    if Filetype::split_suffix(name).is_some() {
        &name[name.len() - SUFFIX..]
    } else {
        ""
    }
}

/// The host name the RISC OS leaf `leaf` answers to in `dir`, as HostFS
/// finds every name ([`acorn::host_name_in`]): an exact match, else the one
/// name that matches ignoring case, its `,xxx` suffix aside; none where
/// nothing does. A wildcard, which FileSwitch hands on only where it matched
/// nothing, finds none, and so does a leaf that crosses to `.` or `..`,
/// which no directory holds as an entry.
///
/// # Errors
///
/// [`Refusal::BadName`] for a leaf that crosses into no TAIRiX name,
/// [`Refusal::Ambiguous`] where two names match alike, [`Refusal::Failed`]
/// where there is no memory to hold the name or the directory lists more than
/// [`ENTRIES_BOUND`], else the host's refusal of the lookup or of the listing.
pub fn find<D: Dir>(dir: &D, leaf: &[u8]) -> Result<Option<String>, Refusal> {
    if tairix_obey::name::is_wild(leaf) {
        return Ok(None);
    }
    match acorn::host_name_in(dir, leaf) {
        Ok(found) => Ok(found),
        Err(acorn::Unresolved::BadName(acorn::BadName::NoEntry)) => Ok(None),
        Err(acorn::Unresolved::BadName(_)) => Err(Refusal::BadName),
        Err(acorn::Unresolved::Ambiguous) => Err(Refusal::Ambiguous),
        Err(acorn::Unresolved::Refused(errno)) => Err(refusal(errno)),
    }
}

/// Whether `name` in `dir` is a link: one to a directory is never shown, as a
/// walk would go through it to what lies elsewhere or to the same files
/// twice; one to a file is shown as that file.
fn is_link<D: Dir>(dir: &D, name: &str) -> Result<bool, Refusal> {
    let node = dir.open_node(name).map_err(refusal)?;
    Ok(node.stat().map_err(refusal)?.kind == FileKind::Symlink)
}

/// Every entry of `dir` RISC OS can name, as a listing gives them: in the
/// order `FileCore` keeps a directory's names, each with what it is, a link
/// shown as [`is_link`] says.
fn listing<D: Dir>(dir: &D) -> Result<Vec<(Vec<u8>, Object)>, Refusal> {
    let mut entries = Vec::new();
    for entry in dir.entries(ENTRIES_BOUND).map_err(refusal)? {
        let Some(spelt) = acorn::listed_as(&entry.name) else {
            continue;
        };
        let Ok(node) = dir.follow(&entry.name, false) else {
            continue;
        };
        let Ok(stat) = node.stat() else {
            continue;
        };
        if entry.kind == tairix_fscopy::tree::Kind::Link && stat.kind == FileKind::Directory {
            continue;
        }
        let Ok(object) = object(&node, &stat, &entry.name) else {
            continue;
        };
        entries.try_reserve(1).map_err(|_| Refusal::Failed)?;
        entries.push((spelt.as_bytes().to_vec(), object));
    }
    entries.sort_by(|(a, _), (b, _)| acorn::name_order(a, b));
    Ok(entries)
}

/// The `acorn.*` key `key` as the tree seam takes one.
fn key(key: &'static [u8]) -> &'static str {
    core::str::from_utf8(key).unwrap_or_default()
}

/// What `node`, named `name` and statted `stat`, is to RISC OS.
fn object<N: Node>(node: &N, stat: &FileStat, name: &str) -> Result<Object, Refusal> {
    let kind = match stat.kind {
        FileKind::Directory => Kind::Directory,
        _ => Kind::File,
    };
    let length = match kind {
        Kind::File => u32::try_from(stat.size).map_err(|_| Refusal::TooLarge)?,
        _ => 0,
    };
    // A refused read is no answer: guessed in its place, the metadata a
    // later write keeps would replace what the volume holds.
    let kept = |name: &'static [u8]| match node.attr_value(key(name)) {
        Ok(value) => Ok(Some(value)),
        Err(Errno::NoData | Errno::NotSupported) => Ok(None),
        Err(errno) => Err(refusal(errno)),
    };
    // A value another program wrote malformed is no metadata at all.
    let word = |value: Option<Vec<u8>>| value.and_then(|value| acorn::addr_from_value(&value).ok());
    let words = (
        word(kept(acorn::LOADADDR_KEY)?),
        word(kept(acorn::EXECADDR_KEY)?),
    );
    let (load, exec) = if let (Some(load), Some(exec)) = words {
        (load, exec)
    } else {
        let filetype = match kind {
            Kind::Directory => Filetype::DATA.get(),
            _ => implied_type(name),
        };
        typed_stamp(filetype, stat.times.modified)?
    };
    // The decoded type and stamp, kept beside the words or instead of them,
    // are what the desktop reads, so they are what the file is.
    let mut riscos = acorn::Object {
        load,
        exec,
        attr: 0,
    };
    for decoded in [acorn::FILETYPE_KEY, acorn::DATESTAMP_KEY] {
        if let Some(value) = kept(decoded)? {
            let _ = riscos.set(decoded, &value, acorn::ATTR_BITS);
        }
    }
    let (load, exec) = (riscos.load, riscos.exec);
    let attributes = kept(acorn::ATTR_KEY)?
        .and_then(|value| acorn::attr_from_value(&value).ok())
        .map_or_else(|| attributes_of_mode(stat.mode), acorn::attr_to_fileswitch);
    Ok(Object {
        kind,
        load,
        exec,
        length,
        attributes,
    })
}

/// The type a file named `name` has with no RISC OS metadata: the one a
/// document of that name has, else Data.
fn implied_type(name: &str) -> u16 {
    document_filetype(name, None).map_or(Filetype::DATA.get(), Filetype::get)
}

/// The load and execution addresses of type `filetype` stamped as a RISC OS
/// clock reading `modified` stamps it: what RISC OS is shown of a time it
/// cannot hold to the nanosecond, never a refusal to show the object.
fn typed_stamp(filetype: u16, modified: Time64) -> Result<(u32, u32), Refusal> {
    acorn::encode_typed(
        Filetype::from_low_bits(filetype),
        acorn::stamp_centiseconds(modified),
    )
    .map_err(|_| Refusal::Unrepresentable)
}

/// The version of `stat`'s data its volume names, none where it names none.
fn version_of(stat: &FileStat) -> Option<Version> {
    (stat.content_gen != 0 && stat.id != FileId::default()).then_some(Version {
        volume: stat.id.volume,
        node: stat.id.node,
        generation: stat.content_gen,
    })
}

/// RISC OS's attributes for the mode bits `mode`.
fn attributes_of_mode(mode: u32) -> u8 {
    MODE_ATTRIBUTES
        .iter()
        .filter(|(bit, _)| mode & bit != 0)
        .fold(0, |bits, (_, attribute)| bits | attribute)
}

/// The mode bits `attributes` give, over `mode`'s others.
fn mode_of_attributes(mode: u32, attributes: u8) -> u32 {
    MODE_ATTRIBUTES
        .iter()
        .fold(mode, |mode, &(bit, attribute)| {
            if attributes & attribute != 0 {
                mode | bit
            } else {
                mode & !bit
            }
        })
}

/// What keeping a load and execution address and attributes on a node
/// leaves to do once its data has changed.
enum Stamping {
    /// Nothing: the volume keeps them whole, and has.
    Kept,
    /// Its modification time and mode bits, and the type its name must give.
    Stamp {
        filetype: Filetype,
        modified: Time64,
        attributes: u8,
    },
}

impl Stamping {
    /// The stamp written to `node`: the kind of node it is, none where
    /// nothing was left to write.
    fn finish<N: Node>(&self, node: &N) -> Result<Option<FileKind>, Refusal> {
        let Self::Stamp {
            modified,
            attributes,
            ..
        } = *self
        else {
            return Ok(None);
        };
        node.set_times(&TimesChange {
            accessed: StampChange::Keep,
            modified: StampChange::At(modified),
            nearest: true,
        })
        .map_err(refusal)?;
        let stat = node.stat().map_err(refusal)?;
        let mode = mode_of_attributes(stat.mode, attributes);
        if mode != stat.mode {
            node.set_mode(mode).map_err(refusal)?;
        }
        Ok(Some(stat.kind))
    }
}

/// The first of keeping `load`, `exec` and `attributes` on `node`, done
/// before its data changes so a refusal leaves it as it was: written as the
/// volume's `acorn.*` attributes where it keeps them, else checked to be
/// keepable as a stamp, and as a type its name gives where that name cannot
/// change: `fixed`, with the refusal a type it does not give meets.
fn keep_first<N: Node>(
    node: &N,
    load: u32,
    exec: u32,
    attributes: u8,
    fixed: Option<(&str, Refusal)>,
) -> Result<Stamping, Refusal> {
    let riscos = acorn::Object {
        load,
        exec,
        attr: acorn::attr_from_fileswitch(attributes),
    };
    match keep_object(node, &riscos) {
        Ok(()) => return Ok(Stamping::Kept),
        Err(Errno::NotSupported) => {}
        Err(errno) => return Err(refusal(errno)),
    }
    if attributes & LOCKED != 0 {
        return Err(Refusal::Unrepresentable);
    }
    let LoadExec::Typed {
        filetype,
        centiseconds,
    } = acorn::decode_load_exec(load, exec)
    else {
        return Err(Refusal::Unrepresentable);
    };
    let modified =
        acorn::centiseconds_to_time64(centiseconds).map_err(|_| Refusal::Unrepresentable)?;
    if let Some((_, refused)) = fixed.filter(|(name, _)| implied_type(name) != filetype.get()) {
        return Err(refused);
    }
    Ok(Stamping::Stamp {
        filetype,
        modified,
        attributes,
    })
}

/// `riscos` kept as `node`'s `acorn.*` attributes: every key the object
/// carries set and the rest removed, so none another reader takes contradicts
/// the words; [`Errno::NotSupported`] first where the volume keeps none.
fn keep_object<N: Node>(node: &N, riscos: &acorn::Object) -> Result<(), Errno> {
    let mut value = [0; acorn::ATTR_VALUE_MAX];
    for name in acorn::KEYS {
        match riscos.value(name, &mut value) {
            Ok(Some(length)) => node.attr_set(key(name), &value[..length])?,
            Ok(None) => match node.attr_remove(key(name)) {
                Ok(()) | Err(Errno::NoData) => {}
                Err(errno) => return Err(errno),
            },
            Err(_) => return Err(Errno::OutOfRange),
        }
    }
    Ok(())
}

/// The rest of keeping on `name` in `dir`: the stamp written, and the type
/// given by a `,xxx` suffix where the name does not give it.
fn keep_rest<D: Dir>(dir: &D, name: &str, stamping: &Stamping) -> Result<(), Refusal> {
    if matches!(stamping, Stamping::Kept) {
        return Ok(());
    }
    let kind = stamping.finish(&dir.open_node(name).map_err(refusal)?)?;
    if kind == Some(FileKind::Directory) {
        return Ok(());
    }
    retype(dir, name, stamping, None)
}

/// The type `stamping` gives written as a `,xxx` suffix on the file `name`
/// in `dir` where the name does not give it, the name renamed only while it
/// holds what `expect` describes.
fn retype<D: Dir>(
    dir: &D,
    name: &str,
    stamping: &Stamping,
    expect: Option<&NodeExpect>,
) -> Result<(), Refusal> {
    let Stamping::Stamp { filetype, .. } = *stamping else {
        return Ok(());
    };
    if implied_type(name) == filetype.get() {
        return Ok(());
    }
    let base = Filetype::strip_suffix(name);
    let mut renamed = String::new();
    renamed
        .try_reserve_exact(base.len() + SUFFIX)
        .map_err(|_| Refusal::Failed)?;
    renamed.push_str(base);
    if media_for_name(base)
        .and_then(canonical_filetype)
        .map(Filetype::get)
        != Some(filetype.get())
    {
        write!(renamed, "{}", filetype.suffix()).map_err(|_| Refusal::Failed)?;
    }
    let flags = match expect {
        Some(_) => RenameFlags::NO_REPLACE.union(RenameFlags::EXPECT_NODE),
        None => RenameFlags::NO_REPLACE,
    };
    dir.rename(name, dir, &renamed, flags, expect)
        .map_err(refusal)
}

/// `load`, `exec` and `attributes` kept on `name` in `dir`, whose data is not
/// changing.
fn keep<D: Dir>(dir: &D, name: &str, load: u32, exec: u32, attributes: u8) -> Result<(), Refusal> {
    let stamping = keep_first(
        &dir.open_node(name).map_err(refusal)?,
        load,
        exec,
        attributes,
        None,
    )?;
    keep_rest(dir, name, &stamping)
}

/// The name RISC OS reports for what the host refused.
fn refusal(errno: Errno) -> Refusal {
    match errno {
        Errno::NotFound | Errno::LinkLoop => Refusal::NotFound,
        Errno::PermissionDenied => Refusal::AccessViolation,
        Errno::NoSpace => Refusal::DiscFull,
        Errno::ReadOnly => Refusal::WriteProtected,
        Errno::NotEmpty => Refusal::NotEmpty,
        Errno::AlreadyExists => Refusal::Exists,
        Errno::IsADirectory => Refusal::IsADirectory,
        Errno::NotADirectory => Refusal::NotADirectory,
        Errno::LengthOutOfRange => Refusal::TooLarge,
        Errno::TimestampOutOfRange => Refusal::Unrepresentable,
        _ => Refusal::Failed,
    }
}

/// `name` as a disc's name: each character crossed as a leaf's are, each a
/// RISC OS name cannot hold `_`, as long as a leaf may be.
fn disc_name(name: &str) -> Vec<u8> {
    let mut disc = Vec::new();
    for ch in name.chars() {
        let byte = acorn::latin1_byte(ch)
            .map(acorn::crossed_name_byte)
            .filter(|&byte| acorn::is_name_byte(byte))
            .unwrap_or(b'_');
        if disc.len() == NAME_MOST {
            break;
        }
        disc.push(byte);
    }
    if disc.is_empty() {
        disc.push(b'_');
    }
    disc
}

/// The disc names a root may not take: those `roots` hold, `transfer`'s
/// where it is named, and the discs in the worker's own memory, so a root
/// added once the session runs never takes a name the worker's discs hold.
fn taken<'a, D>(
    roots: &'a [Held<D>],
    transfer: Option<&'a [u8]>,
) -> impl Iterator<Item = &'a [u8]> + Clone {
    roots
        .iter()
        .map(|held| held.disc.as_slice())
        .chain(transfer)
        .chain(super::MEMORY_DISCS.iter().map(|name| name.as_bytes()))
}

/// `name`'s disc name, made unique among `taken` ignoring case by a number
/// after it.
pub(crate) fn unique_disc<'a, I: Iterator<Item = &'a [u8]> + Clone>(
    name: &str,
    taken: &I,
) -> Vec<u8> {
    let base = disc_name(name);
    let clash = |candidate: &[u8]| {
        taken
            .clone()
            .any(|held| acorn::names_match(held, candidate))
    };
    if !clash(&base) {
        return base;
    }
    let mut text = [0; 20];
    for number in 2..=ROOTS_MOST + 1 {
        let digits = tairix_util::fmt::format_u64(number as u64, &mut text).as_bytes();
        let mut candidate = base.clone();
        candidate.truncate(NAME_MOST - digits.len());
        candidate.extend_from_slice(digits);
        if !clash(&candidate) {
            return candidate;
        }
    }
    base
}

#[cfg(test)]
mod tests;
