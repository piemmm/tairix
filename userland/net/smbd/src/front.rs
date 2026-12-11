//! The front's part in each connection (`plans/SHARING.md` §1): it carries
//! the client's bytes to the connection's protocol worker and back, answers
//! the worker's requests — challenges, sign-ins, tree connects, file
//! operations — and keeps the share modes and byte-range locks every session
//! of every connection shares.
//!
//! Each connection is one [`Connection`], run on a thread of its own over its
//! socket, its workers' pipes and its children; what connections share is the
//! [`Commons`], reached under one lock and never across a syscall. Nothing
//! here parses SMB: the front judges only its own typed frames and what the
//! kernel answers.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::ntlm::{NtlmVerified, NtlmVerifyRequest};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::{Errno, ProcId};
use tairix_collections::HashMap;
use tairix_hash::{BuildFastHash, BuildSipHash13, HashSeed};
use tairix_log::{Field, FieldValue, Level};
use tairix_shareconfig::SharesConfig;
use tairix_smb::file::create::{Access, ShareAccess};
use tairix_smb::server::op::{Change, FileAnswer, FileOp, FileResult, Handle};
use tairix_smb::server::streams::{Locked, OpenId, StreamTable, WaitId};
use tairix_smb::server::{Answer, Names, Request, ServerConfig, Token, TreeAccess, Verified};
use tairix_smb::status::NtStatus;
use zeroize::Zeroize;

use crate::events;
use crate::frames::{FileKey, FromFiles, FromOpener, FromProtocol, ToFiles, ToProtocol, SEED_LEN};
use crate::opener::narrower;
use crate::shares::{grant, visible, withdrawn, Account, Grant};

/// A connection's number, unique for the front's life.
pub type ConnKey = u64;

/// Challenges a connection may have outstanding: one for each session its
/// engine admits, which bounds them already, and no more.
const CHALLENGES_MAX: usize = tairix_smb::server::Limits::DEFAULT.sessions;

/// Sources the front remembers failed sign-ins from: a fixed bound on what a
/// stranger can make it keep, the oldest forgotten first.
pub const SOURCES_MAX: usize = 4096;

/// What one connection tells another.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Notice {
    /// A lock this connection waited on stopped waiting.
    Settled {
        /// The engine's token for it.
        token: Token,
        /// Granted, or why not.
        result: Result<(), NtStatus>,
    },
    /// A session here was replaced by one signed in on another connection.
    Expire {
        /// The session.
        session: u64,
    },
    /// The shares document changed.
    Shares,
    /// An open on connection `from` met a sharing violation on `file`: break
    /// the handle caching of `session`'s leases on it, then answer `ticket`.
    BreakHandles {
        /// The file.
        file: FileKey,
        /// The session here holding opens of it.
        session: u64,
        /// The connection asking.
        from: ConnKey,
        /// The asker's number for the asking.
        ticket: u64,
    },
    /// What a [`Notice::BreakHandles`] asked is done: `session` on `conn`
    /// holds no handle caching of the file any more.
    HandlesBroken {
        /// The asker's number for the asking.
        ticket: u64,
        /// The connection answering.
        conn: ConnKey,
        /// The session answering.
        session: u64,
    },
}

/// What a source of failed sign-ins has earned.
#[derive(Copy, Clone, Debug)]
struct Strikes {
    failures: u32,
    until: Duration64,
}

/// What every connection shares.
pub struct Commons {
    streams: StreamTable<FileKey>,
    /// Each admitted open's connection and session.
    owners: HashMap<OpenId, (ConnKey, u64), BuildFastHash>,
    /// Each lock waiting: its connection and the engine's token.
    waits: HashMap<WaitId, (ConnKey, Token), BuildFastHash>,
    /// Each signed-in session: its connection and account.
    sessions: HashMap<u64, (ConnKey, u32), BuildSipHash13>,
    /// Failed sign-ins by source address, a stranger's choice, so keyed.
    sources: HashMap<[u8; 16], Strikes, BuildSipHash13>,
    config: Arc<SharesConfig>,
    next_open: OpenId,
    next_wait: WaitId,
}

impl core::fmt::Debug for Commons {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Commons")
            .field("sessions", &self.sessions.len())
            .finish_non_exhaustive()
    }
}

impl Commons {
    /// Commons whose keyed maps hash under `seed`.
    #[must_use]
    pub fn new(seed: HashSeed) -> Self {
        Self {
            streams: StreamTable::new(seed),
            owners: HashMap::with_hasher(BuildFastHash::new()),
            waits: HashMap::with_hasher(BuildFastHash::new()),
            sessions: HashMap::with_hasher(BuildSipHash13::with_seed(seed)),
            sources: HashMap::with_hasher(BuildSipHash13::with_seed(seed)),
            config: Arc::new(SharesConfig::default()),
            next_open: 0,
            next_wait: 0,
        }
    }

    /// The shares document in force.
    #[must_use]
    pub fn config(&self) -> Arc<SharesConfig> {
        Arc::clone(&self.config)
    }

    /// Put `config` in force.
    pub fn set_config(&mut self, config: Arc<SharesConfig>) {
        self.config = config;
    }

    /// Admit a new open of `key` for `owner`, numbering it.
    fn admit(
        &mut self,
        key: FileKey,
        access: Access,
        share: ShareAccess,
        directory: bool,
        owner: (ConnKey, u64),
    ) -> Result<OpenId, NtStatus> {
        self.owners
            .try_reserve(1)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        let open = self.next_open;
        self.next_open += 1;
        self.streams.admit(key, open, access, share, directory)?;
        let _ = self.owners.try_insert(open, owner);
        Ok(open)
    }

    /// Release an admitted open.
    fn release(&mut self, open: OpenId) {
        self.streams.release(open);
        self.owners.remove(&open);
    }

    /// The connections and sessions holding opens of `key`, each once.
    fn holders(&self, key: &FileKey) -> Vec<(ConnKey, u64)> {
        let mut holders: Vec<(ConnKey, u64)> = Vec::new();
        for open in self.streams.opens_on(key) {
            if let Some(owner) = self.owners.get(&open) {
                if !holders.contains(owner) && holders.try_reserve(1).is_ok() {
                    holders.push(*owner);
                }
            }
        }
        holders
    }

    /// The waits that stopped waiting since, each with the connection told.
    fn settled(&mut self) -> Vec<(ConnKey, Notice)> {
        self.streams
            .take_settled()
            .into_iter()
            .filter_map(|settled| {
                let (conn, token) = self.waits.remove(&settled.id)?;
                Some((
                    conn,
                    Notice::Settled {
                        token,
                        result: settled.result,
                    },
                ))
            })
            .collect()
    }

    /// Whether `source` may try a sign-in at `now`.
    fn source_may_try(&self, source: &[u8; 16], now: Duration64) -> bool {
        self.sources
            .get(source)
            .is_none_or(|strikes| now >= strikes.until)
    }

    /// Count a failed sign-in from `source` at `now`.
    fn strike(&mut self, source: [u8; 16], now: Duration64) {
        if !self.sources.contains_key(&source) && self.sources.len() >= SOURCES_MAX {
            if let Some(oldest) = self
                .sources
                .iter()
                .min_by_key(|(_, strikes)| strikes.until)
                .map(|(source, _)| *source)
            {
                self.sources.remove(&oldest);
            }
        }
        let failures = self
            .sources
            .get(&source)
            .map_or(0, |strikes| strikes.failures);
        let failures = failures.saturating_add(1);
        let wait = tairix_users::cooldown_secs(failures);
        let until = now.saturating_add(Duration64::from_secs(
            i64::try_from(wait).unwrap_or(i64::MAX),
        ));
        let _ = self.sources.try_insert(source, Strikes { failures, until });
        if let Some(strikes) = self.sources.get_mut(&source) {
            *strikes = Strikes { failures, until };
        }
    }

    /// Forget `source`'s failures: it signed in.
    fn forgive(&mut self, source: &[u8; 16]) {
        self.sources.remove(source);
    }
}

/// How the front reaches the commons and the other connections.
pub trait Port {
    /// Run `f` over the commons, under their lock.
    fn commons<R>(&self, f: impl FnOnce(&mut Commons) -> R) -> R;

    /// Tell connection `to`.
    fn post(&self, to: ConnKey, notice: Notice);
}

/// What a connection does outside itself.
pub trait Host {
    /// A session's file worker.
    type Files;
    /// A tree connect's opener.
    type Opener;

    /// The monotonic uptime now.
    fn uptime(&self) -> Duration64;
    /// The wall time now.
    fn wall(&self) -> Time64;
    /// Fresh CSPRNG output.
    fn random(&mut self, out: &mut [u8]);
    /// Send the protocol worker a frame.
    fn to_protocol(&mut self, frame: &ToProtocol);
    /// Send the client bytes.
    fn to_client(&mut self, bytes: &[u8]);
    /// Ask the kernel to verify a sign-in.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: [`Errno::Busy`] for an account cooling down,
    /// anything else for a sign-in that does not verify.
    fn verify(&mut self, request: &NtlmVerifyRequest<'_>) -> Result<NtlmVerified, Errno>;
    /// Start a file worker as `uid` for `session`.
    ///
    /// # Errors
    ///
    /// Why it could not be started.
    fn spawn_files(&mut self, session: u64, uid: u32) -> Result<(Self::Files, ProcId), Errno>;
    /// Send a file worker a frame.
    fn to_files(&mut self, files: &Self::Files, frame: &ToFiles);
    /// End a file worker.
    fn end_files(&mut self, files: Self::Files);
    /// Start an opener as `uid`, answering under `token`, for the share
    /// `share` and the file worker `recipient`.
    ///
    /// # Errors
    ///
    /// Why it could not be started.
    fn spawn_opener(
        &mut self,
        token: Token,
        uid: u32,
        share: &str,
        recipient: ProcId,
    ) -> Result<(Self::Opener, ProcId), Errno>;
    /// Let an opener go.
    fn end_opener(&mut self, opener: Self::Opener);
    /// Record an audit event.
    fn log(&self, level: Level, id: tairix_log::EventId, message: &str, fields: &[Field<'_>]);
}

/// A signed-in session.
struct Session<F> {
    account: Account,
    files: Option<(F, ProcId)>,
    trees: HashMap<u32, Tree, BuildFastHash>,
}

/// A connected tree.
struct Tree {
    /// The share's name as the client spelled it.
    name: String,
    grant: Grant,
}

/// A tree connect under way.
struct Connecting<O> {
    session: u64,
    tree: u32,
    name: String,
    grant: Grant,
    opener: Option<(O, ProcId)>,
    access: Option<TreeAccess>,
}

/// An open, as the front knows it.
#[derive(Copy, Clone, Debug)]
struct OpenRec {
    session: u64,
    tree: u32,
    open: OpenId,
}

/// An admission held while the sessions holding opens of its file break
/// their handle caching: one round, then it is judged again.
#[derive(Debug)]
struct HandleBreak {
    token: Token,
    session: u64,
    tree: u32,
    handle: Handle,
    key: FileKey,
    access: Access,
    share: ShareAccess,
    directory: bool,
    /// The connections and sessions still to answer.
    owed: Vec<(ConnKey, u64)>,
}

/// Another connection's asking, carried to a session here.
#[derive(Copy, Clone, Debug)]
struct Relay {
    from: ConnKey,
    ticket: u64,
    session: u64,
}

/// What an operation's answer needs done on its way to the client.
#[derive(Copy, Clone, Debug)]
enum Waiting {
    Open {
        session: u64,
        tree: u32,
        handle: Handle,
    },
    Close {
        handle: Handle,
    },
    Disposition {
        handle: Handle,
        delete: bool,
    },
    Stat {
        handle: Handle,
    },
    Plain,
}

/// One connection, as the front serves it.
pub struct Connection<H: Host> {
    key: ConnKey,
    peer: [u8; 16],
    /// The hosts a sign-in may name this server by: its names, and the
    /// address this connection reached it at.
    targets: Vec<String>,
    challenges: Vec<[u8; 8]>,
    sessions: HashMap<u64, Session<H::Files>, BuildSipHash13>,
    connecting: HashMap<Token, Connecting<H::Opener>, BuildFastHash>,
    opens: HashMap<Handle, OpenRec, BuildFastHash>,
    waiting: HashMap<Token, Waiting, BuildFastHash>,
    locks: HashMap<Token, WaitId, BuildFastHash>,
    /// The tokens of operations each session's file worker has not answered.
    in_flight: HashMap<Token, u64, BuildFastHash>,
    /// This connection's admissions waiting on handle breaks, by ticket.
    handle_breaks: HashMap<u64, HandleBreak, BuildFastHash>,
    /// Other connections' askings carried to sessions here, by ticket.
    relayed: HashMap<u64, Relay, BuildFastHash>,
    next_ticket: u64,
    deadline: Option<Duration64>,
    signed_in: bool,
    closed: bool,
}

impl<H: Host> core::fmt::Debug for Connection<H> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Connection")
            .field("key", &self.key)
            .field("sessions", &self.sessions.len())
            .finish_non_exhaustive()
    }
}

impl<H: Host> Connection<H> {
    /// A connection just accepted from `peer`, its protocol worker started
    /// and told how to serve.
    pub fn start(
        key: ConnKey,
        peer: [u8; 16],
        config: ServerConfig,
        seed: HashSeed,
        host: &mut H,
    ) -> Self {
        let mut key_material = [0u8; SEED_LEN];
        host.random(&mut key_material);
        let targets = config.names.targets.clone();
        let start = ToProtocol::Start {
            config,
            uptime: host.uptime(),
            wall: host.wall(),
            seed: key_material,
        };
        host.to_protocol(&start);
        key_material.zeroize();
        host.log(
            Level::Info,
            events::CONNECTION_ACCEPTED,
            "connection accepted",
            &[Field {
                key: "connection",
                value: FieldValue::UnsignedInt(key),
            }],
        );
        Self {
            key,
            peer,
            targets,
            challenges: Vec::new(),
            sessions: HashMap::with_hasher(BuildSipHash13::with_seed(seed)),
            connecting: HashMap::with_hasher(BuildFastHash::new()),
            opens: HashMap::with_hasher(BuildFastHash::new()),
            waiting: HashMap::with_hasher(BuildFastHash::new()),
            locks: HashMap::with_hasher(BuildFastHash::new()),
            in_flight: HashMap::with_hasher(BuildFastHash::new()),
            handle_breaks: HashMap::with_hasher(BuildFastHash::new()),
            relayed: HashMap::with_hasher(BuildFastHash::new()),
            next_ticket: 0,
            deadline: None,
            signed_in: false,
            closed: false,
        }
    }

    /// The uptime the protocol worker next wants a tick at.
    #[must_use]
    pub const fn deadline(&self) -> Option<Duration64> {
        self.deadline
    }

    /// Whether a session has signed in.
    #[must_use]
    pub const fn signed_in(&self) -> bool {
        self.signed_in
    }

    /// Whether the connection has ended.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Bytes the client sent.
    pub fn received(&mut self, host: &mut H, bytes: &[u8]) {
        for chunk in bytes.chunks(crate::frames::CHUNK_MAX) {
            host.to_protocol(&ToProtocol::Received(chunk.to_vec()));
        }
    }

    /// The protocol worker's deadline came.
    pub fn tick(&mut self, host: &mut H) {
        self.deadline = None;
        let uptime = host.uptime();
        host.to_protocol(&ToProtocol::Tick(uptime));
    }

    /// A frame from the protocol worker.
    pub fn protocol<P: Port>(&mut self, host: &mut H, port: &P, frame: FromProtocol) {
        match frame {
            FromProtocol::Send(bytes) => host.to_client(&bytes),
            FromProtocol::Deadline(deadline) => self.deadline = deadline,
            FromProtocol::WantSeed => {
                let mut seed = [0u8; SEED_LEN];
                host.random(&mut seed);
                host.to_protocol(&ToProtocol::Reseed(seed));
                seed.zeroize();
            }
            FromProtocol::Closed => self.close(host, port),
            FromProtocol::Request(request) => self.request(host, port, request),
        }
    }

    fn request<P: Port>(&mut self, host: &mut H, port: &P, request: Request) {
        match request {
            Request::Challenge { token } => {
                let mut challenge = [0u8; 8];
                host.random(&mut challenge);
                if self.challenges.len() >= CHALLENGES_MAX {
                    self.challenges.remove(0);
                }
                self.challenges.push(challenge);
                answer(host, token, Answer::Challenge(challenge));
            }
            Request::Verify {
                token,
                session,
                sign_in,
            } => {
                let verified = self.verify(host, port, session, &sign_in);
                answer(host, token, Answer::Verified(verified));
            }
            Request::Connect {
                token,
                session,
                share,
                tree,
            } => self.connect(host, port, token, session, share, tree),
            Request::File {
                token,
                session,
                tree,
                op,
            } => self.file(host, port, token, session, tree, op),
            Request::Cancel { token } => {
                if let Some(wait) = self.locks.remove(&token) {
                    port.commons(|commons| commons.streams.cancel(wait));
                    self.deliver_settled(host, port);
                } else if let Some(files) = self
                    .in_flight
                    .get(&token)
                    .and_then(|session| self.sessions.get(session))
                    .and_then(|session| session.files.as_ref())
                {
                    host.to_files(&files.0, &ToFiles::Cancel { token });
                }
            }
            Request::TreeClosed { session, tree } => self.tree_closed(host, port, session, tree),
            Request::SessionClosed { session } => self.session_closed(host, port, session),
            Request::Replaces {
                session,
                previous,
                uid,
            } => {
                let owner = port.commons(|commons| match commons.sessions.get(&previous) {
                    Some(&(conn, owner_uid)) if owner_uid == uid && previous != session => {
                        Some(conn)
                    }
                    _ => None,
                });
                match owner {
                    Some(conn) if conn == self.key => {
                        host.to_protocol(&ToProtocol::Expire { session: previous });
                    }
                    Some(conn) => port.post(conn, Notice::Expire { session: previous }),
                    None => {}
                }
            }
        }
    }

    /// Verify a sign-in against a challenge this connection issued, then by
    /// the kernel, and refuse one bound to another host.
    fn verify<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        session: u64,
        sign_in: &tairix_smb::server::SignIn,
    ) -> Result<Verified, NtStatus> {
        let issued = self
            .challenges
            .iter()
            .position(|challenge| *challenge == sign_in.server_challenge);
        let now = host.uptime();
        let peer = self.peer;
        if !port.commons(|commons| commons.source_may_try(&peer, now)) {
            // Refused unheard: a wait is not lengthened by being tried.
            log_refusal(host, "a source cooling down");
            return Err(NtStatus::LOGON_FAILURE);
        }
        let Some(issued) = issued else {
            self.refused(host, port, "a challenge this connection did not issue");
            return Err(NtStatus::LOGON_FAILURE);
        };
        self.challenges.remove(issued);
        let request = NtlmVerifyRequest {
            user: &sign_in.user,
            domain: &sign_in.domain,
            server_challenge: sign_in.server_challenge,
            proof: sign_in.proof,
            blob: &sign_in.blob,
        };
        let Ok(mut verified) = host.verify(&request) else {
            self.refused(host, port, "the kernel refused the proof");
            return Err(NtStatus::LOGON_FAILURE);
        };
        if let Some(target) = verified.target_name() {
            if !tairix_smb::server::binds_this_server(target, &self.targets) {
                verified.session_base_key.zeroize();
                self.refused(host, port, "bound to another host");
                return Err(NtStatus::LOGON_FAILURE);
            }
        }
        let account = Account {
            uid: verified.uid,
            gid: verified.gid,
            groups: verified.groups().to_vec(),
        };
        let config = port.commons(|commons| {
            commons.forgive(&peer);
            commons.config()
        });
        let shares = visible(&config, &account);
        let renewal = self.sessions.contains_key(&session);
        if !renewal {
            let entry = Session {
                account: account.clone(),
                files: None,
                trees: HashMap::with_hasher(BuildFastHash::new()),
            };
            if self.sessions.try_insert(session, entry).is_err() {
                verified.session_base_key.zeroize();
                return Err(NtStatus::INSUFFICIENT_RESOURCES);
            }
            let key = self.key;
            let uid = account.uid;
            port.commons(|commons| {
                let _ = commons.sessions.try_insert(session, (key, uid));
            });
        }
        self.signed_in = true;
        host.log(
            Level::Info,
            events::SIGNED_IN,
            "signed in",
            &[Field {
                key: "uid",
                value: FieldValue::UnsignedInt(u64::from(account.uid)),
            }],
        );
        let answer = Verified {
            uid: account.uid,
            session_base_key: verified.session_base_key,
            shares,
        };
        verified.session_base_key.zeroize();
        Ok(answer)
    }

    /// Refuse a sign-in, counting it against its source.
    fn refused<P: Port>(&self, host: &H, port: &P, why: &str) {
        let now = host.uptime();
        let peer = self.peer;
        port.commons(|commons| commons.strike(peer, now));
        log_refusal(host, why);
    }

    fn connect<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        token: Token,
        session: u64,
        name: String,
        tree: u32,
    ) {
        let Some(signed_in) = self.sessions.get_mut(&session) else {
            answer(
                host,
                token,
                Answer::Connected(Err(NtStatus::USER_SESSION_DELETED)),
            );
            return;
        };
        let config = port.commons(|commons| commons.config());
        let granted = match grant(&config, &signed_in.account, &name) {
            Ok(granted) => granted,
            Err(status) => {
                log_tree(host, events::TREE_REFUSED, "tree connect refused", &name);
                answer(host, token, Answer::Connected(Err(status)));
                return;
            }
        };
        let uid = signed_in.account.uid;
        if signed_in.files.is_none() {
            let Ok(files) = host.spawn_files(session, uid) else {
                answer(
                    host,
                    token,
                    Answer::Connected(Err(NtStatus::INSUFF_SERVER_RESOURCES)),
                );
                return;
            };
            signed_in.files = Some(files);
        }
        let Some((_, recipient)) = signed_in.files else {
            return;
        };
        if self.connecting.try_reserve(1).is_err() {
            answer(
                host,
                token,
                Answer::Connected(Err(NtStatus::INSUFFICIENT_RESOURCES)),
            );
            return;
        }
        let Ok(opener) = host.spawn_opener(token, uid, &granted.id, recipient) else {
            answer(
                host,
                token,
                Answer::Connected(Err(NtStatus::INSUFF_SERVER_RESOURCES)),
            );
            return;
        };
        let connecting = Connecting {
            session,
            tree,
            name,
            grant: granted,
            opener: Some(opener),
            access: None,
        };
        // Room was reserved before the opener started, so this cannot fail.
        let _ = self.connecting.try_insert(token, connecting);
    }

    /// An opener's report on the tree connect `token`.
    pub fn opener(&mut self, host: &mut H, token: Token, report: FromOpener) {
        let Some(connecting) = self.connecting.get_mut(&token) else {
            return;
        };
        match report {
            FromOpener::Granted {
                handle,
                access,
                volume,
            } => {
                let access = narrower(connecting.grant.access, access);
                let files = self
                    .sessions
                    .get(&connecting.session)
                    .and_then(|session| session.files.as_ref());
                let grantor = connecting.opener.as_ref().map(|(_, proc)| *proc);
                match (files, grantor) {
                    (Some((files, _)), Some(grantor)) => {
                        connecting.access = Some(access);
                        host.to_files(
                            files,
                            &ToFiles::Folder {
                                tree: connecting.tree,
                                grantor,
                                handle,
                                access,
                                volume,
                            },
                        );
                    }
                    _ => self.connect_failed(host, token, NtStatus::BAD_NETWORK_NAME),
                }
            }
            FromOpener::Refused(status) => self.connect_failed(host, token, status),
        }
    }

    /// An opener ended; a tree connect it had not reported on fails.
    pub fn opener_ended(&mut self, host: &mut H, token: Token) {
        let reported = self
            .connecting
            .get(&token)
            .is_some_and(|connecting| connecting.access.is_some());
        if let Some(connecting) = self.connecting.get_mut(&token) {
            connecting.opener = None;
        }
        if !reported {
            self.connect_failed(host, token, NtStatus::BAD_NETWORK_NAME);
        }
    }

    fn connect_failed(&mut self, host: &mut H, token: Token, status: NtStatus) {
        let Some(mut connecting) = self.connecting.remove(&token) else {
            return;
        };
        if let Some((opener, _)) = connecting.opener.take() {
            host.end_opener(opener);
        }
        log_tree(
            host,
            events::TREE_REFUSED,
            "tree connect refused",
            &connecting.name,
        );
        answer(host, token, Answer::Connected(Err(status)));
    }

    /// A frame from `session`'s file worker.
    pub fn files<P: Port>(&mut self, host: &mut H, port: &P, session: u64, frame: FromFiles) {
        match frame {
            FromFiles::Folder { tree, result } => {
                let token = self
                    .connecting
                    .iter()
                    .find(|(_, connecting)| {
                        connecting.session == session && connecting.tree == tree
                    })
                    .map(|(token, _)| *token);
                let Some(token) = token else {
                    return;
                };
                let access = self
                    .connecting
                    .get(&token)
                    .and_then(|connecting| connecting.access);
                match (result, access) {
                    (Ok(()), Some(access)) => self.connected(host, token, access),
                    (Err(status), _) => self.connect_failed(host, token, status),
                    (Ok(()), None) => self.connect_failed(host, token, NtStatus::BAD_NETWORK_NAME),
                }
            }
            FromFiles::Admit {
                token,
                key,
                access,
                share,
                directory,
            } => self.admit(host, port, session, token, key, access, share, directory),
            FromFiles::Done { token, result } => self.done(host, port, token, result),
            FromFiles::Pending { token } => {
                if self.in_flight.get(&token) == Some(&session) {
                    host.to_protocol(&ToProtocol::Pending { token });
                }
            }
            FromFiles::Break { notice } => {
                host.to_protocol(&ToProtocol::LeaseBreak { session, notice });
            }
            FromFiles::HandlesBroken { ticket } => {
                self.handles_broken(host, port, ticket, (self.key, session));
            }
        }
    }

    fn connected(&mut self, host: &mut H, token: Token, access: TreeAccess) {
        let Some(mut connecting) = self.connecting.remove(&token) else {
            return;
        };
        if let Some((opener, _)) = connecting.opener.take() {
            host.end_opener(opener);
        }
        let mut grant = connecting.grant;
        grant.access = access;
        log_tree(
            host,
            events::TREE_CONNECTED,
            events::TREE_CONNECTED_MESSAGE,
            &connecting.name,
        );
        let held = Tree {
            name: connecting.name,
            grant,
        };
        let recorded = self
            .sessions
            .get_mut(&connecting.session)
            .is_some_and(|session| session.trees.try_insert(connecting.tree, held).is_ok());
        if recorded {
            answer(host, token, Answer::Connected(Ok(access)));
        } else {
            answer(
                host,
                token,
                Answer::Connected(Err(NtStatus::INSUFFICIENT_RESOURCES)),
            );
        }
    }

    #[allow(clippy::too_many_arguments)] // One admission's whole question, as the file worker asked it.
    fn admit<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        session: u64,
        token: Token,
        key: FileKey,
        access: Access,
        share: ShareAccess,
        directory: bool,
    ) {
        let Some(&Waiting::Open {
            session: opener,
            tree,
            handle,
        }) = self.waiting.get(&token)
        else {
            self.admitted(host, session, token, Err(NtStatus::INVALID_PARAMETER));
            return;
        };
        if opener != session {
            self.admitted(host, session, token, Err(NtStatus::INVALID_PARAMETER));
            return;
        }
        let asking = HandleBreak {
            token,
            session,
            tree,
            handle,
            key,
            access,
            share,
            directory,
            owed: Vec::new(),
        };
        match self.try_admit(port, &asking) {
            Err(NtStatus::SHARING_VIOLATION) => self.break_handles(host, port, asking),
            result => self.admitted(host, session, token, result),
        }
    }

    /// Admit `asking`'s open to its file's sharing and record it.
    fn try_admit<P: Port>(&mut self, port: &P, asking: &HandleBreak) -> Result<(), NtStatus> {
        let owner = (self.key, asking.session);
        let open = port.commons(|commons| {
            commons.admit(
                asking.key,
                asking.access,
                asking.share,
                asking.directory,
                owner,
            )
        })?;
        let record = OpenRec {
            session: asking.session,
            tree: asking.tree,
            open,
        };
        self.opens
            .try_insert(asking.handle, record)
            .map(|_| ())
            .map_err(|_| {
                port.commons(|commons| commons.release(open));
                NtStatus::INSUFFICIENT_RESOURCES
            })
    }

    fn admitted(&mut self, host: &mut H, session: u64, token: Token, result: Result<(), NtStatus>) {
        if let Some((files, _)) = self.sessions.get(&session).and_then(|s| s.files.as_ref()) {
            host.to_files(files, &ToFiles::Admitted { token, result });
        }
    }

    /// A sharing violation may be only opens a client keeps for caching
    /// (MS-FSA §2.1.5.1.2): ask every session holding opens of the file to
    /// break its handle caching, and judge the open again once all have.
    fn break_handles<P: Port>(&mut self, host: &mut H, port: &P, mut asking: HandleBreak) {
        let holders = port.commons(|commons| commons.holders(&asking.key));
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        if self.handle_breaks.try_reserve(1).is_err()
            || asking.owed.try_reserve(holders.len()).is_err()
        {
            self.admitted(
                host,
                asking.session,
                asking.token,
                Err(NtStatus::SHARING_VIOLATION),
            );
            return;
        }
        for (conn, holder) in holders {
            if conn == self.key {
                let Some((files, _)) = self.sessions.get(&holder).and_then(|s| s.files.as_ref())
                else {
                    continue;
                };
                host.to_files(
                    files,
                    &ToFiles::BreakHandles {
                        file: asking.key,
                        ticket,
                    },
                );
            } else {
                port.post(
                    conn,
                    Notice::BreakHandles {
                        file: asking.key,
                        session: holder,
                        from: self.key,
                        ticket,
                    },
                );
            }
            asking.owed.push((conn, holder));
        }
        if asking.owed.is_empty() {
            self.admitted(
                host,
                asking.session,
                asking.token,
                Err(NtStatus::SHARING_VIOLATION),
            );
            return;
        }
        let _ = self.handle_breaks.try_insert(ticket, asking);
    }

    /// `answerer` has broken what `ticket` asked: a relayed asking is answered
    /// to its asker, and an admission no one owes an answer is judged again.
    fn handles_broken<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        ticket: u64,
        answerer: (ConnKey, u64),
    ) {
        if let Some(relay) = self.relayed.remove(&ticket) {
            port.post(
                relay.from,
                Notice::HandlesBroken {
                    ticket: relay.ticket,
                    conn: self.key,
                    session: relay.session,
                },
            );
            return;
        }
        let Some(asking) = self.handle_breaks.get_mut(&ticket) else {
            return;
        };
        asking.owed.retain(|owed| *owed != answerer);
        if asking.owed.is_empty() {
            self.judge_again(host, port, ticket);
        }
    }

    fn judge_again<P: Port>(&mut self, host: &mut H, port: &P, ticket: u64) {
        let Some(asking) = self.handle_breaks.remove(&ticket) else {
            return;
        };
        let opener_waits = matches!(
            self.waiting.get(&asking.token),
            Some(Waiting::Open { session, .. }) if *session == asking.session
        );
        if !opener_waits {
            return;
        }
        let result = self.try_admit(port, &asking);
        self.admitted(host, asking.session, asking.token, result);
    }

    /// Another connection asks a session here to break its handle caching.
    fn relay_break<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        file: FileKey,
        session: u64,
        from: ConnKey,
        ticket: u64,
    ) {
        let nothing_to_break = Notice::HandlesBroken {
            ticket,
            conn: self.key,
            session,
        };
        let Some((files, _)) = self.sessions.get(&session).and_then(|s| s.files.as_ref()) else {
            port.post(from, nothing_to_break);
            return;
        };
        self.next_ticket += 1;
        let local = self.next_ticket;
        if self
            .relayed
            .try_insert(
                local,
                Relay {
                    from,
                    ticket,
                    session,
                },
            )
            .is_err()
        {
            port.post(from, nothing_to_break);
            return;
        }
        host.to_files(
            files,
            &ToFiles::BreakHandles {
                file,
                ticket: local,
            },
        );
    }

    /// `session` can answer nothing more: every asking it owed an answer is
    /// answered for it, and its own admissions are dropped.
    fn forget_handle_breaks<P: Port>(&mut self, host: &mut H, port: &P, session: u64) {
        let relays: Vec<u64> = self
            .relayed
            .iter()
            .filter(|(_, relay)| relay.session == session)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in relays {
            self.handles_broken(host, port, ticket, (self.key, session));
        }
        self.handle_breaks
            .retain(|_, asking| asking.session != session);
        let answered: Vec<u64> = self
            .handle_breaks
            .iter()
            .filter(|(_, asking)| asking.owed.contains(&(self.key, session)))
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in answered {
            self.handles_broken(host, port, ticket, (self.key, session));
        }
    }

    fn file<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        token: Token,
        session: u64,
        tree: u32,
        op: FileOp,
    ) {
        let open_of = |handle: Handle| self.opens.get(&handle).map(|record| record.open);
        let waiting = match &op {
            FileOp::Open(open) => Waiting::Open {
                session,
                tree,
                handle: open.handle,
            },
            FileOp::Close { handle, .. } => Waiting::Close { handle: *handle },
            FileOp::Set {
                handle,
                change: Change::Disposition(delete),
            } => Waiting::Disposition {
                handle: *handle,
                delete: *delete,
            },
            FileOp::Stat { handle } => Waiting::Stat { handle: *handle },
            FileOp::Lock {
                handle,
                ranges,
                wait,
            } => {
                let Some(open) = open_of(*handle) else {
                    answer(host, token, Answer::File(Err(NtStatus::FILE_CLOSED)));
                    return;
                };
                self.lock(host, port, token, open, ranges, *wait);
                return;
            }
            FileOp::Unlock { handle, ranges } => {
                let Some(open) = open_of(*handle) else {
                    answer(host, token, Answer::File(Err(NtStatus::FILE_CLOSED)));
                    return;
                };
                let result = port.commons(|commons| commons.streams.unlock(open, ranges));
                answer(host, token, Answer::File(result.map(|()| FileAnswer::Done)));
                self.deliver_settled(host, port);
                return;
            }
            FileOp::Read {
                handle,
                offset,
                length,
            } => {
                if let Some(open) = open_of(*handle) {
                    let length = u64::from(*length);
                    let checked =
                        port.commons(|commons| commons.streams.check_read(open, *offset, length));
                    if let Err(status) = checked {
                        answer(host, token, Answer::File(Err(status)));
                        return;
                    }
                }
                Waiting::Plain
            }
            FileOp::Write { handle, at, data } => {
                if let Some(open) = open_of(*handle) {
                    let checked =
                        port.commons(|commons| match at {
                            tairix_smb::server::op::At::Offset(offset) => commons
                                .streams
                                .check_write(open, *offset, data.len() as u64),
                            tairix_smb::server::op::At::End => commons.streams.check_append(open),
                        });
                    if let Err(status) = checked {
                        answer(host, token, Answer::File(Err(status)));
                        return;
                    }
                }
                Waiting::Plain
            }
            _ => Waiting::Plain,
        };
        let Some((files, _)) = self.sessions.get(&session).and_then(|s| s.files.as_ref()) else {
            answer(
                host,
                token,
                Answer::File(Err(NtStatus::NETWORK_NAME_DELETED)),
            );
            return;
        };
        if self.waiting.try_insert(token, waiting).is_err()
            || self.in_flight.try_insert(token, session).is_err()
        {
            self.waiting.remove(&token);
            answer(
                host,
                token,
                Answer::File(Err(NtStatus::INSUFFICIENT_RESOURCES)),
            );
            return;
        }
        host.to_files(files, &ToFiles::Op { token, tree, op });
    }

    fn lock<P: Port>(
        &mut self,
        host: &mut H,
        port: &P,
        token: Token,
        open: OpenId,
        ranges: &[tairix_smb::server::op::LockRange],
        wait: bool,
    ) {
        let key = self.key;
        let outcome = port.commons(|commons| {
            let id = wait.then(|| {
                commons.next_wait += 1;
                commons.next_wait
            });
            let outcome = commons.streams.lock(open, ranges, id);
            if let (Ok(Locked::Waiting), Some(id)) = (outcome, id) {
                let _ = commons.waits.try_insert(id, (key, token));
            }
            outcome.map(|locked| (locked, id))
        });
        match outcome {
            Ok((Locked::Granted, _)) => answer(host, token, Answer::File(Ok(FileAnswer::Done))),
            Ok((Locked::Waiting, Some(id))) => {
                let _ = self.locks.try_insert(token, id);
            }
            Ok((Locked::Waiting, None)) => {
                answer(host, token, Answer::File(Err(NtStatus::LOCK_NOT_GRANTED)));
            }
            Err(status) => answer(host, token, Answer::File(Err(status))),
        }
    }

    fn done<P: Port>(&mut self, host: &mut H, port: &P, token: Token, mut result: FileResult) {
        self.in_flight.remove(&token);
        let Some(waiting) = self.waiting.remove(&token) else {
            return;
        };
        match waiting {
            Waiting::Open { handle, .. } => {
                if result.is_err() {
                    if let Some(record) = self.opens.remove(&handle) {
                        port.commons(|commons| commons.release(record.open));
                    }
                }
            }
            Waiting::Close { handle } => {
                if let Some(record) = self.opens.remove(&handle) {
                    port.commons(|commons| commons.release(record.open));
                    self.deliver_settled(host, port);
                }
            }
            Waiting::Disposition { handle, delete } => {
                if let (Ok(_), Some(record)) = (&result, self.opens.get(&handle)) {
                    let open = record.open;
                    port.commons(|commons| commons.streams.set_delete_pending(open, delete));
                }
            }
            Waiting::Stat { handle } => {
                if let (Ok(FileAnswer::Metadata(metadata)), Some(record)) =
                    (&mut result, self.opens.get(&handle))
                {
                    let open = record.open;
                    metadata.delete_pending =
                        port.commons(|commons| commons.streams.delete_pending(open));
                }
            }
            Waiting::Plain => {}
        }
        answer(host, token, Answer::File(result));
    }

    /// Answer every lock that stopped waiting, telling other connections of
    /// theirs.
    fn deliver_settled<P: Port>(&mut self, host: &mut H, port: &P) {
        let settled = port.commons(Commons::settled);
        for (conn, notice) in settled {
            if conn == self.key {
                self.notice(host, port, notice);
            } else {
                port.post(conn, notice);
            }
        }
    }

    /// Something another connection, or the front, told this one.
    pub fn notice<P: Port>(&mut self, host: &mut H, port: &P, notice: Notice) {
        match notice {
            Notice::Settled { token, result } => {
                self.locks.remove(&token);
                answer(host, token, Answer::File(result.map(|()| FileAnswer::Done)));
            }
            Notice::Expire { session } => {
                host.to_protocol(&ToProtocol::Expire { session });
            }
            Notice::Shares => self.shares_changed(host, port),
            Notice::BreakHandles {
                file,
                session,
                from,
                ticket,
            } => self.relay_break(host, port, file, session, from, ticket),
            Notice::HandlesBroken {
                ticket,
                conn,
                session,
            } => self.handles_broken(host, port, ticket, (conn, session)),
        }
    }

    /// The shares document changed: each session is told what it reaches now,
    /// and loses the trees it reaches less, or elsewhere.
    fn shares_changed<P: Port>(&mut self, host: &mut H, port: &P) {
        let config = port.commons(|commons| commons.config());
        for (&session, signed_in) in &self.sessions {
            let shares = visible(&config, &signed_in.account);
            host.to_protocol(&ToProtocol::Shares { session, shares });
            for held in signed_in.trees.values() {
                if withdrawn(&config, &signed_in.account, &held.grant) {
                    log_tree(host, events::TREE_WITHDRAWN, "tree withdrawn", &held.name);
                    host.to_protocol(&ToProtocol::Revoke {
                        session,
                        share: held.name.clone(),
                    });
                }
            }
        }
    }

    fn tree_closed<P: Port>(&mut self, host: &mut H, port: &P, session: u64, tree: u32) {
        let closed: Vec<Handle> = self
            .opens
            .iter()
            .filter(|(_, record)| record.session == session && record.tree == tree)
            .map(|(handle, _)| *handle)
            .collect();
        self.release(port, &closed);
        self.deliver_settled(host, port);
        if let Some(signed_in) = self.sessions.get_mut(&session) {
            signed_in.trees.remove(&tree);
            if let Some((files, _)) = signed_in.files.as_ref() {
                host.to_files(files, &ToFiles::TreeClosed { tree });
            }
        }
    }

    fn session_closed<P: Port>(&mut self, host: &mut H, port: &P, session: u64) {
        let closed: Vec<Handle> = self
            .opens
            .iter()
            .filter(|(_, record)| record.session == session)
            .map(|(handle, _)| *handle)
            .collect();
        self.release(port, &closed);
        self.deliver_settled(host, port);
        self.fail_in_flight(host, session);
        self.forget_handle_breaks(host, port, session);
        if let Some(signed_in) = self.sessions.remove(&session) {
            if let Some((files, _)) = signed_in.files {
                host.end_files(files);
            }
        }
        port.commons(|commons| {
            if commons
                .sessions
                .get(&session)
                .is_some_and(|(conn, _)| *conn == self.key)
            {
                commons.sessions.remove(&session);
            }
        });
        host.log(
            Level::Info,
            events::SESSION_ENDED,
            "session ended",
            &[Field {
                key: "connection",
                value: FieldValue::UnsignedInt(self.key),
            }],
        );
    }

    /// A session's file worker ended: its operations fail, and the session
    /// with them, since nothing can reach its trees any more.
    pub fn files_ended<P: Port>(&mut self, host: &mut H, port: &P, session: u64) {
        if let Some(signed_in) = self.sessions.get_mut(&session) {
            signed_in.files = None;
        }
        self.fail_in_flight(host, session);
        self.forget_handle_breaks(host, port, session);
        host.log(
            Level::Warn,
            events::WORKER_ENDED,
            "file worker ended",
            &[Field {
                key: "connection",
                value: FieldValue::UnsignedInt(self.key),
            }],
        );
        host.to_protocol(&ToProtocol::Expire { session });
    }

    fn fail_in_flight(&mut self, host: &mut H, session: u64) {
        let lost: Vec<Token> = self
            .in_flight
            .iter()
            .filter(|(_, owner)| **owner == session)
            .map(|(token, _)| *token)
            .collect();
        for token in lost {
            self.in_flight.remove(&token);
            if let Some(waiting) = self.waiting.remove(&token) {
                if let Waiting::Open { handle, .. } = waiting {
                    self.opens.remove(&handle);
                }
                answer(
                    host,
                    token,
                    Answer::File(Err(NtStatus::INSUFF_SERVER_RESOURCES)),
                );
            }
        }
    }

    fn release<P: Port>(&mut self, port: &P, handles: &[Handle]) {
        let opens: Vec<OpenId> = handles
            .iter()
            .filter_map(|handle| self.opens.remove(handle).map(|record| record.open))
            .collect();
        if opens.is_empty() {
            return;
        }
        port.commons(|commons| {
            for open in opens {
                commons.release(open);
            }
        });
    }

    /// The connection ended: everything it held is let go.
    pub fn close<P: Port>(&mut self, host: &mut H, port: &P) {
        if self.closed {
            return;
        }
        self.closed = true;
        let sessions: Vec<u64> = self.sessions.keys().copied().collect();
        for session in sessions {
            self.session_closed(host, port, session);
        }
        let waits: Vec<WaitId> = self.locks.values().copied().collect();
        self.locks.clear();
        port.commons(|commons| {
            for wait in waits {
                commons.streams.cancel(wait);
                commons.waits.remove(&wait);
            }
        });
        self.deliver_settled(host, port);
        let connecting: Vec<Token> = self.connecting.keys().copied().collect();
        for token in connecting {
            if let Some(mut connecting) = self.connecting.remove(&token) {
                if let Some((opener, _)) = connecting.opener.take() {
                    host.end_opener(opener);
                }
            }
        }
        host.log(
            Level::Info,
            events::CONNECTION_ENDED,
            "connection ended",
            &[Field {
                key: "connection",
                value: FieldValue::UnsignedInt(self.key),
            }],
        );
    }
}

/// The longest NetBIOS name.
const NETBIOS_MAX: usize = 15;

/// The names this server answers to, from the machine's host name: its host
/// label as its NetBIOS name and under `local`, and the name itself; and
/// under `local`, each host label in `claimed`, which peers reach it at where
/// a conflict moved this computer's announced name.
#[must_use]
pub fn server_names<'a>(host_name: &str, claimed: impl IntoIterator<Item = &'a [u8]>) -> Names {
    let label = tairix_abi::sysinfo::host_label(host_name.as_bytes())
        .and_then(|label| core::str::from_utf8(label).ok())
        .unwrap_or(tairix_abi::sysinfo::DEFAULT_HOSTNAME);
    let netbios = label
        .get(..NETBIOS_MAX)
        .unwrap_or(label)
        .to_ascii_uppercase();
    let dns = alloc::format!("{label}.local");
    let mut targets = Vec::from([String::from(label), dns.clone(), netbios.clone()]);
    if host_name.contains('.') && tairix_abi::sysinfo::is_host_name(host_name.as_bytes()) {
        targets.push(String::from(host_name));
    }
    for host in claimed {
        let Ok(host) = core::str::from_utf8(host) else {
            continue;
        };
        let moved = alloc::format!("{host}.local");
        if !targets
            .iter()
            .any(|target| target.eq_ignore_ascii_case(&moved))
        {
            targets.push(moved);
        }
    }
    Names {
        netbios,
        workgroup: String::from("WORKGROUP"),
        dns,
        targets,
    }
}

/// Answer the engine's request `token`.
fn answer<H: Host>(host: &mut H, token: Token, answer: Answer) {
    host.to_protocol(&ToProtocol::Answer { token, answer });
}

fn log_refusal<H: Host>(host: &H, why: &str) {
    host.log(
        Level::Warn,
        events::SIGN_IN_REFUSED,
        "sign-in refused",
        &[Field {
            key: "why",
            value: FieldValue::Str(why),
        }],
    );
}

fn log_tree<H: Host>(host: &H, id: tairix_log::EventId, message: &str, share: &str) {
    host.log(
        Level::Info,
        id,
        message,
        &[Field {
            key: "share",
            value: FieldValue::Str(share),
        }],
    );
}

#[cfg(test)]
#[path = "front_tests.rs"]
mod tests;
