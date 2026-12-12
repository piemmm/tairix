//! A share held in memory, answering the engine's file operations as a
//! session's file program answers them, and the rest of a test system: the
//! kernel's verifier for one account, the front's share decisions, and
//! randomness drawn from a counter. Test support, never in a TAIRiX build.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::Time64;

use tairix_crypto::ct_eq;
use tairix_crypto::ntlm::ntlm_hmac;
use tairix_util::fallible::grow_to;

use super::leases::Leases;
use super::op::{
    At, Change, Copied, Entry, FileAnswer, FileOp, FileResult, Handle, List, Listing, LockRange,
    Metadata, Noticed, Open, OpenOptions, Opened, Shape, Volume,
};
use super::streams::{Locked, StreamTable};
use super::{
    Answer, Environment, Request, Server, ShareListing, SignIn, Token, TreeAccess, Verified,
};
use crate::file::create::{Access, CreateAction, DiskId, Disposition};
use crate::file::lease::{LeaseBreak, LeaseKey, LeaseState};
use crate::file::pattern::matches;
use crate::file::FileAttributes;
use crate::ntlm::NtlmCredential;
use crate::status::NtStatus;
use crate::wire::from_utf16le;
use crate::SmbError;

/// The one account the test system verifies.
pub const USER: &str = "alice";
/// Its password.
pub const PASSWORD: &str = "correct horse battery staple";
/// Its uid.
pub const UID: u32 = 1001;
/// The share the account reaches read-write.
pub const SHARE: &str = "Family Photos";
/// The share it reaches read-only.
pub const READ_ONLY_SHARE: &str = "readonly";

/// The rights that change an object, none of which a read-only tree's open
/// may be asked for.
const CHANGING: u32 = 0x0001_0156;

/// The share's allocation unit, in bytes.
const UNIT: u32 = 4096;

/// The units the share leaves the account.
const AVAILABLE_UNITS: u64 = 1 << 12;

/// The longest any file grows: the room the share leaves the account.
pub const ROOM: u64 = AVAILABLE_UNITS * UNIT as u64;

/// The time every test system states.
#[must_use]
pub fn now() -> Time64 {
    Time64::from_secs(1_790_000_000)
}

/// Randomness drawn from a counter: every draw differs, and a run repeats.
#[derive(Debug)]
pub struct CountingEnv(pub u64);

impl Environment for CountingEnv {
    fn random(&mut self, out: &mut [u8]) -> Result<(), SmbError> {
        for byte in out {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *byte = self.0.to_le_bytes()[7];
        }
        Ok(())
    }

    fn now(&self) -> Time64 {
        now()
    }
}

/// The parts of the system the engine asks: the front's challenges, the
/// kernel's verifier, the front's share decisions, and a session's file
/// program over a [`MemoryShare`]. It holds the engine to its read-only trees:
/// an operation asked on one that would change anything panics the test. As
/// the front does, it verifies a sign-in only against a challenge it issued
/// and not yet verified.
#[derive(Debug)]
pub struct System {
    /// The share every disk tree serves.
    pub share: MemoryShare,
    /// The sessions the engine said ended.
    pub closed_sessions: Vec<u64>,
    /// The trees the engine said ended.
    pub closed_trees: Vec<u32>,
    /// The locks waiting, by token.
    pub waiting: Vec<u64>,
    /// Each session a new one replaced: the new, then the replaced.
    pub replaced: Vec<(u64, u64)>,
    /// The challenges issued and not yet verified against.
    pub challenges: Vec<[u8; 8]>,
    read_only: Vec<(u64, u32)>,
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl System {
    /// A system whose share is empty.
    #[must_use]
    pub fn new() -> Self {
        Self {
            share: MemoryShare::new(now()),
            closed_sessions: Vec::new(),
            closed_trees: Vec::new(),
            waiting: Vec::new(),
            replaced: Vec::new(),
            challenges: Vec::new(),
            read_only: Vec::new(),
        }
    }

    /// The front's challenge check, then the kernel's verification of a
    /// sign-in by the one account.
    ///
    /// # Errors
    ///
    /// `STATUS_LOGON_FAILURE` for a challenge not issued or already verified
    /// against, any other account, or a proof that does not verify.
    pub fn verify(&mut self, sign_in: &SignIn) -> Result<Verified, NtStatus> {
        let issued = self
            .challenges
            .iter()
            .position(|challenge| *challenge == sign_in.server_challenge)
            .ok_or(NtStatus::LOGON_FAILURE)?;
        self.challenges.swap_remove(issued);
        verify_proof(sign_in)
    }
}

/// The kernel's verification of a sign-in by the one account [`USER`], with
/// its password [`PASSWORD`], against the challenge it names.
///
/// # Errors
///
/// `STATUS_LOGON_FAILURE` for any other account or a proof that does not
/// verify.
pub fn verify_proof(sign_in: &SignIn) -> Result<Verified, NtStatus> {
    let user = from_utf16le(&sign_in.user).map_err(|_| NtStatus::LOGON_FAILURE)?;
    let domain = from_utf16le(&sign_in.domain).map_err(|_| NtStatus::LOGON_FAILURE)?;
    if !user.eq_ignore_ascii_case(USER) {
        return Err(NtStatus::LOGON_FAILURE);
    }
    let credential =
        NtlmCredential::new(&user, &domain, PASSWORD).map_err(|_| NtStatus::LOGON_FAILURE)?;
    let key = credential.response_key();
    let proof = ntlm_hmac(key, &[&sign_in.server_challenge, &sign_in.blob]);
    if !ct_eq(&proof, &sign_in.proof) {
        return Err(NtStatus::LOGON_FAILURE);
    }
    Ok(Verified {
        uid: UID,
        session_base_key: ntlm_hmac(key, &[&sign_in.proof]),
        shares: Vec::from([ShareListing {
            name: String::from(SHARE),
            remark: String::from("Pictures"),
        }]),
    })
}

impl System {
    /// The front's decision on a tree connect.
    ///
    /// # Errors
    ///
    /// `STATUS_BAD_NETWORK_NAME` for a share it does not serve.
    pub fn connect(share: &str) -> Result<TreeAccess, NtStatus> {
        if tairix_unicode::eq_ignoring_case_bmp(share, SHARE) {
            Ok(TreeAccess::ReadWrite)
        } else if share == READ_ONLY_SHARE {
            Ok(TreeAccess::ReadOnly)
        } else {
            Err(NtStatus::BAD_NETWORK_NAME)
        }
    }

    /// Answer everything `server` has asked.
    ///
    /// # Errors
    ///
    /// Whatever ended the connection.
    ///
    /// # Panics
    ///
    /// When the engine asks a change of a read-only tree.
    pub fn serve(
        &mut self,
        server: &mut Server,
        env: &mut dyn Environment,
    ) -> Result<(), SmbError> {
        loop {
            let mut asked = false;
            while let Some(request) = server.next_request() {
                asked = true;
                for (token, answer) in self.respond(request, env)? {
                    server.answer(token, answer, env)?;
                }
            }
            // What a test settled meanwhile — a watch's changes, a held open —
            // whose answers may ask more of the share.
            let settled = self.share.settled();
            if settled.is_empty() && !asked {
                return Ok(());
            }
            for (token, result) in settled {
                self.waiting.retain(|&waiting| waiting != token);
                server.answer(token, Answer::File(result), env)?;
            }
        }
    }

    /// The answers `request` comes to, its own first and then those of the
    /// locks it let stop waiting.
    ///
    /// # Errors
    ///
    /// A challenge `env` could not draw.
    ///
    /// # Panics
    ///
    /// When the engine asks a change of a read-only tree.
    pub fn respond(
        &mut self,
        request: Request,
        env: &mut dyn Environment,
    ) -> Result<Vec<(Token, Answer)>, SmbError> {
        let mut answers = Vec::new();
        match request {
            Request::Challenge { token } => {
                let mut challenge = [0u8; 8];
                env.random(&mut challenge)?;
                self.challenges.push(challenge);
                answers.push((token, Answer::Challenge(challenge)));
            }
            Request::Verify { token, sign_in, .. } => {
                answers.push((token, Answer::Verified(self.verify(&sign_in))));
            }
            Request::Connect {
                token,
                session,
                share,
                tree,
            } => {
                let connected = Self::connect(&share);
                if connected == Ok(TreeAccess::ReadOnly) {
                    self.read_only.push((session, tree));
                }
                answers.push((token, Answer::Connected(connected)));
            }
            Request::File {
                token,
                session,
                tree,
                op,
            } => {
                if self.read_only.contains(&(session, tree)) {
                    assert!(!changes(&op), "a read-only tree was asked {op:?}");
                }
                match self.share.answer(token, op) {
                    Some(result) => answers.push((token, Answer::File(result))),
                    None => self.waiting.push(token),
                }
            }
            Request::Cancel { token } => self.share.cancel(token),
            Request::TreeClosed { tree, .. } => self.closed_trees.push(tree),
            Request::SessionClosed { session } => {
                self.closed_sessions.push(session);
                self.share.close_all();
            }
            Request::Replaces {
                session, previous, ..
            } => self.replaced.push((session, previous)),
        }
        for (token, result) in self.share.settled() {
            self.waiting.retain(|&waiting| waiting != token);
            answers.push((token, Answer::File(result)));
        }
        Ok(answers)
    }
}

/// Whether `op` would change anything on its tree.
fn changes(op: &FileOp) -> bool {
    match op {
        FileOp::Open(open) => {
            open.access.bits() & CHANGING != 0
                || !matches!(open.disposition, Disposition::Open)
                || open.options.contains(OpenOptions::DELETE_ON_CLOSE)
        }
        FileOp::Write { .. }
        | FileOp::Flush { .. }
        | FileOp::Set { .. }
        | FileOp::SetSparse { .. }
        | FileOp::Zero { .. }
        | FileOp::Copy { .. } => true,
        FileOp::Close { .. }
        | FileOp::Read { .. }
        | FileOp::List(_)
        | FileOp::Stat { .. }
        | FileOp::StatVolume { .. }
        | FileOp::Lock { .. }
        | FileOp::Unlock { .. }
        | FileOp::Allocated { .. }
        | FileOp::LeaseAck { .. }
        | FileOp::Notify { .. } => false,
    }
}

/// The rights an open asking for the most is given.
const ALL_RIGHTS: u32 = 0x0013_01ff;

/// The volume every node lies on.
const VOLUME: u64 = 0x7a1e;

#[derive(Clone, Debug)]
struct Node {
    directory: bool,
    data: Vec<u8>,
    written: Time64,
    attributes: FileAttributes,
    id: u64,
    delete_pending: bool,
}

#[derive(Clone, Debug)]
struct Held {
    path: String,
    delete_on_close: bool,
    cursor: usize,
    listed_any: bool,
    lease: Option<LeaseKey>,
}

/// The share: its opens share modes and locks through the one table
/// `smbd`'s front keeps. Every lease asked is granted whole; a test breaks
/// one with [`MemoryShare::break_lease`].
#[derive(Debug)]
pub struct MemoryShare {
    nodes: BTreeMap<String, Node>,
    opens: BTreeMap<Handle, Held>,
    streams: StreamTable<u64>,
    next_id: u64,
    now: Time64,
    leases: Leases<u64>,
    /// The watches waiting, by token: the directory open each watches.
    watches: BTreeMap<u64, Handle>,
    /// Watches and held opens answered since, by token.
    answered: Vec<(u64, FileResult)>,
    /// Opens held unanswered while [`MemoryShare::hold_opens`] says so.
    held_opens: Vec<(u64, Open)>,
    holding: bool,
}

impl MemoryShare {
    /// An empty share, every time it states being `now`.
    #[must_use]
    pub fn new(now: Time64) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            String::new(),
            Node {
                directory: true,
                data: Vec::new(),
                written: now,
                attributes: FileAttributes::DIRECTORY,
                id: 1,
                delete_pending: false,
            },
        );
        Self {
            nodes,
            opens: BTreeMap::new(),
            streams: StreamTable::new(tairix_hash::HashSeed::from_words(0x5348, 0x4152)),
            next_id: 1,
            now,
            leases: Leases::new(),
            watches: BTreeMap::new(),
            answered: Vec::new(),
            held_opens: Vec::new(),
            holding: false,
        }
    }

    /// Hold every open asked from now on unanswered, as a program waiting
    /// out a lease break does, until `holding` is cleared: then each held is
    /// made and answered.
    pub fn hold_opens(&mut self, holding: bool) {
        self.holding = holding;
        if !holding {
            for (token, open) in core::mem::take(&mut self.held_opens) {
                let result = self.open(&open);
                self.answered.push((token, result));
            }
        }
    }

    /// The tokens of the opens held.
    #[must_use]
    pub fn held_tokens(&self) -> Vec<u64> {
        self.held_opens.iter().map(|(token, _)| *token).collect()
    }

    /// Begin breaking the lease `key` to `to`: the notice the server sends.
    ///
    /// # Panics
    ///
    /// For a lease the share never granted.
    pub fn break_lease(&mut self, key: LeaseKey, to: LeaseState) -> LeaseBreak {
        self.leases
            .break_to(&key, to, tairix_abi::time::Duration64::ZERO)
            .expect("a lease holding more than the break leaves")
    }

    /// Report `changes` to the watch on the directory open `handle`, if one
    /// waits.
    pub fn changed(&mut self, handle: Handle, changes: Vec<Noticed>) {
        if let Some(token) = self
            .watches
            .iter()
            .find_map(|(token, watched)| (*watched == handle).then_some(*token))
        {
            self.watches.remove(&token);
            self.answered
                .push((token, Ok(FileAnswer::Changes(changes))));
        }
    }

    /// The bytes of the file at `path`, `\`-separated.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.nodes
            .get(path)
            .filter(|node| !node.directory)
            .map(|node| node.data.as_slice())
    }

    /// Put a file at `path` holding `data`.
    pub fn put(&mut self, path: &str, data: &[u8]) {
        let node = self.node(false);
        self.nodes.insert(
            String::from(path),
            Node {
                data: data.to_vec(),
                ..node
            },
        );
    }

    /// Put an empty directory at `path`.
    pub fn put_directory(&mut self, path: &str) {
        let node = self.node(true);
        self.nodes.insert(String::from(path), node);
    }

    /// How many opens are held.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.opens.len()
    }

    /// The handles of the opens held, in order.
    #[must_use]
    pub fn open_handles(&self) -> Vec<Handle> {
        self.opens.keys().copied().collect()
    }

    /// Answer `op`, asked under `token`; `None` for a lock, a watch or a held
    /// open that waits.
    pub fn answer(&mut self, token: u64, op: FileOp) -> Option<FileResult> {
        Some(match op {
            FileOp::Open(open) if self.holding => {
                self.held_opens.push((token, open));
                return None;
            }
            FileOp::Open(open) => self.open(&open),
            FileOp::LeaseAck { key, state } => self.lease_ack(key, state),
            FileOp::Notify { handle, .. } => {
                if !self.opens.contains_key(&handle) {
                    return Some(Err(NtStatus::FILE_CLOSED));
                }
                self.watches.insert(token, handle);
                return None;
            }
            FileOp::Close { handle, metadata } => self.close(handle, metadata),
            FileOp::Read {
                handle,
                offset,
                length,
            } => self.read(handle, offset, length),
            FileOp::Write { handle, at, data } => self.write(handle, at, &data),
            FileOp::Flush { .. } | FileOp::SetSparse { .. } | FileOp::Zero { .. } => {
                Ok(FileAnswer::Done)
            }
            FileOp::List(list) => self.list(&list),
            FileOp::Stat { handle } => self
                .held_node(handle)
                .map(|(path, node)| FileAnswer::Metadata(self.metadata(path, node))),
            FileOp::StatVolume { .. } => Ok(FileAnswer::Volume(self.volume())),
            FileOp::Set { handle, change } => self.set(handle, change),
            FileOp::Lock {
                handle,
                ranges,
                wait,
            } => return self.lock(token, handle, &ranges, wait),
            FileOp::Unlock { handle, ranges } => self.unlock(handle, &ranges),
            FileOp::Allocated { handle, .. } => self
                .held_node(handle)
                .map(|(_, node)| FileAnswer::Ranges(Vec::from([(0, node.data.len() as u64)]))),
            FileOp::Copy {
                source,
                target,
                chunks,
            } => self.copy(source, target, &chunks),
        })
    }

    /// Cancel the lock or watch waiting under `token`;
    /// [`settled`](Self::settled) answers it.
    pub fn cancel(&mut self, token: u64) {
        if self.watches.remove(&token).is_some() {
            self.answered.push((token, Err(NtStatus::CANCELLED)));
        }
        self.streams.cancel(token);
    }

    /// The locks and watches that stopped waiting since, and the held opens
    /// made, by their tokens.
    pub fn settled(&mut self) -> Vec<(u64, FileResult)> {
        let mut settled: Vec<(u64, FileResult)> = self
            .streams
            .take_settled()
            .into_iter()
            .map(|settled| (settled.id, settled.result.map(|()| FileAnswer::Done)))
            .collect();
        settled.append(&mut self.answered);
        settled
    }

    fn lease_ack(&mut self, key: LeaseKey, state: LeaseState) -> FileResult {
        let acked = self
            .leases
            .ack(&key, state, tairix_abi::time::Duration64::ZERO)?;
        Ok(FileAnswer::LeaseAcked(acked.state))
    }

    /// Every open of the tree's session is gone.
    pub fn close_all(&mut self) {
        let handles: Vec<Handle> = self.opens.keys().copied().collect();
        for handle in handles {
            let _ = self.close(handle, false);
        }
    }

    fn node(&mut self, directory: bool) -> Node {
        self.next_id += 1;
        Node {
            directory,
            data: Vec::new(),
            written: self.now,
            attributes: if directory {
                FileAttributes::DIRECTORY
            } else {
                FileAttributes::ARCHIVE
            },
            id: self.next_id,
            delete_pending: false,
        }
    }

    fn metadata(&self, _path: &str, node: &Node) -> Metadata {
        Metadata {
            created: self.now,
            accessed: self.now,
            written: node.written,
            changed: node.written,
            size: node.data.len() as u64,
            allocation: (node.data.len() as u64).next_multiple_of(4096),
            attributes: node.attributes,
            file_id: node.id,
            volume: VOLUME,
            links: 1,
            delete_pending: node.delete_pending,
            owner: 1001,
            group: 100,
            mode: if node.directory { 0o755 } else { 0o644 },
        }
    }

    fn volume(&self) -> Volume {
        Volume {
            label: String::from("memory"),
            serial: 0x1234_5678,
            created: self.now,
            filesystem: String::from("ARXFS"),
            unit: UNIT,
            sector: 512,
            total_units: 1 << 14,
            free_units: 1 << 13,
            available_units: AVAILABLE_UNITS,
            max_name: 255,
            case_sensitive: true,
            sparse: true,
            read_only: false,
        }
    }

    fn held_node(&self, handle: Handle) -> Result<(&str, &Node), NtStatus> {
        let held = self.opens.get(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        let node = self.nodes.get(&held.path).ok_or(NtStatus::FILE_CLOSED)?;
        Ok((&held.path, node))
    }

    fn open(&mut self, open: &Open) -> FileResult {
        let path = String::from(open.path.as_str());
        let parent = path.rsplit_once('\\').map_or("", |(parent, _)| parent);
        if !self.nodes.get(parent).is_some_and(|node| node.directory) {
            return Err(NtStatus::OBJECT_PATH_NOT_FOUND);
        }
        let exists = self.nodes.contains_key(&path);
        let action = match (open.disposition, exists) {
            (Disposition::Open | Disposition::Overwrite, false) => {
                return Err(NtStatus::OBJECT_NAME_NOT_FOUND);
            }
            (Disposition::Create, true) => return Err(NtStatus::OBJECT_NAME_COLLISION),
            (Disposition::Open | Disposition::OpenIf, true) => CreateAction::Opened,
            (Disposition::Overwrite | Disposition::OverwriteIf, true) => CreateAction::Overwritten,
            (Disposition::Supersede, true) => CreateAction::Superseded,
            (_, false) => CreateAction::Created,
        };
        if action == CreateAction::Created {
            let node = self.node(open.shape == Shape::Directory);
            self.nodes.insert(path.clone(), node);
        }
        let node = self
            .nodes
            .get_mut(&path)
            .ok_or(NtStatus::OBJECT_NAME_NOT_FOUND)?;
        match (open.shape, node.directory) {
            (Shape::Directory, false) => return Err(NtStatus::NOT_A_DIRECTORY),
            (Shape::File, true) => return Err(NtStatus::FILE_IS_A_DIRECTORY),
            _ => {}
        }
        let granted = if open.options.contains(OpenOptions::MAXIMUM_ALLOWED) {
            Access::from_bits(open.access.bits() | ALL_RIGHTS)
        } else {
            open.access
        };
        let id = node.id;
        if let Some(ask) = open.lease.as_ref() {
            self.leases.begin(ask, id)?;
        }
        // Sharing is decided before anything the open does to the file.
        if let Err(status) =
            self.streams
                .admit(id, open.handle, granted, open.share, node.directory)
        {
            if let Some(ask) = open.lease.as_ref() {
                self.leases.abandon(&ask.key);
            }
            return Err(status);
        }
        let node = self
            .nodes
            .get_mut(&path)
            .ok_or(NtStatus::OBJECT_NAME_NOT_FOUND)?;
        if matches!(action, CreateAction::Overwritten | CreateAction::Superseded) {
            node.data.clear();
        }
        let node = node.clone();
        let metadata = self.metadata(&path, &node);
        self.opens.insert(
            open.handle,
            Held {
                path,
                delete_on_close: open.options.contains(OpenOptions::DELETE_ON_CLOSE),
                cursor: 0,
                listed_any: false,
                lease: open.lease.as_ref().map(|ask| ask.key),
            },
        );
        // Every lease asked is granted whole.
        let lease = match open.lease.as_ref() {
            Some(ask) => Some(self.leases.opened(&ask.key, ask.state, ask.state)?),
            None => None,
        };
        Ok(FileAnswer::Opened(Opened {
            action,
            metadata,
            granted,
            maximal_access: open
                .options
                .contains(OpenOptions::MAXIMAL_ACCESS)
                .then_some(Access::from_bits(ALL_RIGHTS)),
            disk_id: open
                .options
                .contains(OpenOptions::DISK_ID)
                .then_some(DiskId {
                    file: node.id,
                    volume: VOLUME,
                }),
            lease,
        }))
    }

    fn close(&mut self, handle: Handle, want: bool) -> FileResult {
        let held = self.opens.remove(&handle).ok_or(NtStatus::FILE_CLOSED)?;
        self.streams.release(handle);
        if let Some(key) = held.lease {
            self.leases.closed(&key);
        }
        let watches: Vec<u64> = self
            .watches
            .iter()
            .filter_map(|(token, watched)| (*watched == handle).then_some(*token))
            .collect();
        for token in watches {
            self.watches.remove(&token);
            self.answered.push((token, Err(NtStatus::NOTIFY_CLEANUP)));
        }
        let node = self.nodes.get(&held.path).cloned();
        let metadata = node.as_ref().map(|node| self.metadata(&held.path, node));
        let doomed = held.delete_on_close || node.is_some_and(|node| node.delete_pending);
        let still_open = self.opens.values().any(|other| other.path == held.path);
        if doomed && !still_open {
            self.nodes.remove(&held.path);
        }
        Ok(FileAnswer::Closed(metadata.filter(|_| want)))
    }

    fn read(&self, handle: Handle, offset: u64, length: u32) -> FileResult {
        let (_, node) = self.held_node(handle)?;
        self.streams.check_read(handle, offset, u64::from(length))?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(node.data.len());
        let end = start.saturating_add(length as usize).min(node.data.len());
        Ok(FileAnswer::Data(node.data[start..end].to_vec()))
    }

    fn write(&mut self, handle: Handle, at: At, data: &[u8]) -> FileResult {
        let path = self
            .opens
            .get(&handle)
            .ok_or(NtStatus::FILE_CLOSED)?
            .path
            .clone();
        match at {
            At::Offset(offset) => self
                .streams
                .check_write(handle, offset, data.len() as u64)?,
            At::End => self.streams.check_append(handle)?,
        }
        let now = self.now;
        let node = self.nodes.get_mut(&path).ok_or(NtStatus::FILE_CLOSED)?;
        let start = match at {
            At::Offset(offset) => usize::try_from(offset).map_err(|_| NtStatus::DISK_FULL)?,
            At::End => node.data.len(),
        };
        let end = start.checked_add(data.len()).ok_or(NtStatus::DISK_FULL)?;
        lengthen(&mut node.data, end as u64)?;
        node.data[start..end].copy_from_slice(data);
        node.written = now;
        Ok(FileAnswer::Written(
            u32::try_from(data.len()).unwrap_or(u32::MAX),
        ))
    }

    fn list(&mut self, list: &List) -> FileResult {
        let held = self
            .opens
            .get(&list.handle)
            .ok_or(NtStatus::FILE_CLOSED)?
            .clone();
        let prefix = if held.path.is_empty() {
            String::new()
        } else {
            let mut prefix = held.path.clone();
            prefix.push('\\');
            prefix
        };
        let children: Vec<(String, Node)> = self
            .nodes
            .iter()
            .filter_map(|(path, node)| {
                let name = path.strip_prefix(prefix.as_str())?;
                (!path.is_empty() && !name.is_empty() && !name.contains('\\'))
                    .then(|| (String::from(name), node.clone()))
            })
            .filter(|(name, _)| matches(&list.pattern, name))
            .collect();
        let mut cursor = if list.restart { 0 } else { held.cursor };
        let mut listed_any = held.listed_any && !list.restart;
        let mut entries = Vec::new();
        let mut used = 0;
        while let Some((name, node)) = children.get(cursor) {
            let len = list.class.entry_len(name);
            if used + len > list.max_bytes {
                if entries.is_empty() {
                    return Err(NtStatus::INFO_LENGTH_MISMATCH);
                }
                break;
            }
            used += len;
            let mut path = prefix.clone();
            path.push_str(name);
            entries.push(Entry {
                name: name.clone(),
                metadata: self.metadata(&path, node),
            });
            cursor += 1;
            if list.single {
                break;
            }
        }
        let no_match = entries.is_empty() && !listed_any;
        listed_any |= !entries.is_empty();
        if let Some(held) = self.opens.get_mut(&list.handle) {
            held.cursor = cursor;
            held.listed_any = listed_any;
        }
        Ok(FileAnswer::Listing(Listing { entries, no_match }))
    }

    fn set(&mut self, handle: Handle, change: Change) -> FileResult {
        let path = self
            .opens
            .get(&handle)
            .ok_or(NtStatus::FILE_CLOSED)?
            .path
            .clone();
        match change {
            Change::Basic {
                written,
                attributes,
                ..
            } => {
                let node = self.nodes.get_mut(&path).ok_or(NtStatus::FILE_CLOSED)?;
                if let Some(written) = written {
                    node.written = written;
                }
                if let Some(attributes) = attributes {
                    let directory = if node.directory {
                        FileAttributes::DIRECTORY
                    } else {
                        FileAttributes::NONE
                    };
                    node.attributes = attributes.with(directory);
                }
            }
            Change::Rename { to, replace } => {
                let to = String::from(to.as_str());
                if self.nodes.contains_key(&to) && !replace {
                    return Err(NtStatus::OBJECT_NAME_COLLISION);
                }
                let node = self.nodes.remove(&path).ok_or(NtStatus::FILE_CLOSED)?;
                self.nodes.insert(to.clone(), node);
                for held in self.opens.values_mut().filter(|held| held.path == path) {
                    held.path.clone_from(&to);
                }
            }
            Change::Link { .. } => return Err(NtStatus::NOT_SUPPORTED),
            Change::Disposition(delete) => {
                let node = self.nodes.get_mut(&path).ok_or(NtStatus::FILE_CLOSED)?;
                node.delete_pending = delete;
                self.streams.set_delete_pending(handle, delete);
            }
            Change::EndOfFile(size) => {
                let node = self.nodes.get_mut(&path).ok_or(NtStatus::FILE_CLOSED)?;
                lengthen(&mut node.data, size)?;
                node.data
                    .truncate(usize::try_from(size).map_err(|_| NtStatus::DISK_FULL)?);
            }
            Change::Allocation(_) => {}
        }
        Ok(FileAnswer::Done)
    }

    fn lock(
        &mut self,
        token: u64,
        handle: Handle,
        ranges: &[LockRange],
        wait: bool,
    ) -> Option<FileResult> {
        if !self.opens.contains_key(&handle) {
            return Some(Err(NtStatus::FILE_CLOSED));
        }
        match self.streams.lock(handle, ranges, wait.then_some(token)) {
            Ok(Locked::Granted) => Some(Ok(FileAnswer::Done)),
            Ok(Locked::Waiting) => None,
            Err(status) => Some(Err(status)),
        }
    }

    fn unlock(&mut self, handle: Handle, ranges: &[(u64, u64)]) -> FileResult {
        if !self.opens.contains_key(&handle) {
            return Err(NtStatus::FILE_CLOSED);
        }
        self.streams
            .unlock(handle, ranges)
            .map(|()| FileAnswer::Done)
    }

    fn copy(&mut self, source: Handle, target: Handle, chunks: &[super::op::Chunk]) -> FileResult {
        let source_data = self.held_node(source)?.1.data.clone();
        let target_path = self
            .opens
            .get(&target)
            .ok_or(NtStatus::FILE_CLOSED)?
            .path
            .clone();
        let node = self
            .nodes
            .get_mut(&target_path)
            .ok_or(NtStatus::FILE_CLOSED)?;
        let mut total = 0u64;
        let offset = |at: u64| usize::try_from(at).map_err(|_| NtStatus::INVALID_PARAMETER);
        for chunk in chunks {
            let start = offset(chunk.source)?;
            let bytes = start
                .checked_add(chunk.length as usize)
                .and_then(|end| source_data.get(start..end))
                .ok_or(NtStatus::INVALID_PARAMETER)?;
            let at = offset(chunk.target)?;
            let end = at.checked_add(bytes.len()).ok_or(NtStatus::DISK_FULL)?;
            lengthen(&mut node.data, end as u64)?;
            node.data[at..end].copy_from_slice(bytes);
            total += u64::from(chunk.length);
        }
        Ok(FileAnswer::Copied(Copied {
            chunks: u32::try_from(chunks.len()).unwrap_or(u32::MAX),
            partial: 0,
            total,
        }))
    }
}

/// Lengthen `data` with zeros to `end` bytes, refusing a file longer than the
/// room the share leaves the account as a full volume refuses it.
fn lengthen(data: &mut Vec<u8>, end: u64) -> Result<(), NtStatus> {
    if end > ROOM {
        return Err(NtStatus::DISK_FULL);
    }
    let end = usize::try_from(end).map_err(|_| NtStatus::DISK_FULL)?;
    if grow_to(data, end, 0) {
        Ok(())
    } else {
        Err(NtStatus::INSUFFICIENT_RESOURCES)
    }
}
