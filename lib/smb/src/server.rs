//! The SMB 3 server engine (`plans/SHARING.md` §5.1): one client connection's
//! protocol state, driven by the bytes the socket read and the answers its
//! requests get.
//!
//! Pure, as the rest of the crate is: the engine reads no socket, touches no
//! file and draws no randomness of its own. What it needs from outside — an
//! NTLM sign-in verified, a tree connected, a file operation performed — it
//! asks for as a [`Request`], and the program driving it answers each with an
//! [`Answer`]; the randomness and the time it needs arrive through an
//! [`Environment`]. Nothing waits: a request suspends only the compound that
//! asked, and every other one goes on.
//!
//! What the engine holds a client to:
//!
//! - dialects 3.0, 3.0.2 and 3.1.1 at or above the configured floor, with
//!   SHA-512 pre-auth integrity on 3.1.1 and validate-negotiate on the others;
//!   an SMB1 frame ends the connection;
//! - NTLMv2 inside SPNEGO, or raw NTLMSSP, verified by the kernel, the MIC and
//!   the mechListMIC checked here, a named service checked against this
//!   server's names, and no guest, anonymous or key-exchanged sign-in;
//! - every message after sign-in sealed: one that is not ends the connection;
//! - the credit window, each message id usable once, which also refuses a
//!   replayed message;
//! - fixed, fail-closed bounds on sessions, trees and opens, and a grace time
//!   to sign in.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::time::{Duration64, Time64};
use tairix_collections::HashMap;
use tairix_hash::BuildFastHash;
use zeroize::Zeroize;

use crate::crypt::{
    PreauthHash, SessionKeys, Transform, TRANSFORM_HEADER_LEN, TRANSFORM_PROTOCOL_ID,
};
use crate::file::create::Access;
use crate::file::name::SharePath;
use crate::file::{FileId, MAX_IO};
use crate::frame::{self, Framer};
use crate::header::{Address, Command, Flags, Header, HEADER_LEN};
use crate::negotiate::{Cipher, Dialect, NegotiateRequest, NegotiateResponse, SigningAlgorithm};
use crate::simple::ErrorResponse;
use crate::status::NtStatus;
use crate::wire::{Encoder, Guid};
use crate::SmbError;

mod credit;
mod files;
mod info;
pub mod leases;
#[cfg(any(test, feature = "test-support"))]
pub mod memory;
pub mod op;
mod pipe;
mod setup;
pub mod streams;
pub mod wire;

use credit::Window;
use op::{FileOp, FileResult, Handle};
use pipe::PipeState;

pub use credit::MAX_CREDITS;

/// How this server names itself, and what a client's sign-in may name it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Names {
    /// Its NetBIOS name: at most fifteen characters, upper case.
    pub netbios: String,
    /// Its workgroup's NetBIOS name.
    pub workgroup: String,
    /// Its DNS name.
    pub dns: String,
    /// Each host a client may name it by in the service a sign-in binds —
    /// `cifs/<host>` — compared ignoring ASCII case: its names and addresses.
    pub targets: Vec<String>,
}

/// Fixed bounds on what one connection may hold, each refused past.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Limits {
    /// Sessions at once.
    pub sessions: usize,
    /// Trees one session may connect.
    pub trees: usize,
    /// Opens one session may hold.
    pub opens: usize,
    /// Failed sign-ins before the connection ends.
    pub failed_sign_ins: u32,
    /// Seconds a connection has to sign in.
    pub sign_in_grace_secs: u64,
    /// Requests answered pending and not yet in full: a refused one answers
    /// `STATUS_INSUFFICIENT_RESOURCES`, a waiting create stays in its frame.
    pub async_requests: usize,
}

impl Limits {
    /// The bounds a server uses unless it has reason for others.
    pub const DEFAULT: Self = Self {
        sessions: 16,
        trees: 64,
        opens: 4096,
        failed_sign_ins: 3,
        sign_in_grace_secs: 30,
        async_requests: 512,
    };
}

/// The server's configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerConfig {
    /// The GUID it negotiates with, the same on every connection.
    pub server_guid: Guid,
    /// The oldest dialect it speaks.
    pub floor: Dialect,
    /// How it names itself.
    pub names: Names,
    /// The largest read and write it serves, at most [`MAX_IO`].
    pub max_io: u32,
    /// Its bounds.
    pub limits: Limits,
}

/// What the engine needs from outside that is not a request: randomness and
/// the time.
pub trait Environment {
    /// Fill `out` with fresh CSPRNG output.
    ///
    /// # Errors
    ///
    /// [`SmbError::OutOfMemory`] or any failure drawing it; the request
    /// needing it fails.
    fn random(&mut self, out: &mut [u8]) -> Result<(), SmbError>;

    /// The time now.
    fn now(&self) -> Time64;
}

/// The engine's number for a request it is waiting on.
pub type Token = u64;

/// Whether a sign-in's `MsvAvTargetName`, UTF-16LE, names this server's file
/// service: `cifs/` and one of `targets`, compared ignoring ASCII case. A
/// client bound to another service's name is a relayed one.
#[must_use]
pub fn binds_this_server(target: &[u8], targets: &[String]) -> bool {
    let Ok(target) = crate::wire::from_utf16le(target) else {
        return false;
    };
    let Some((service, host)) = target.split_once('/') else {
        return false;
    };
    service.eq_ignore_ascii_case("cifs")
        && targets.iter().any(|name| name.eq_ignore_ascii_case(host))
}

/// An NTLMv2 sign-in for the kernel to verify.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignIn {
    /// The account name the client sent, UTF-16LE.
    pub user: Vec<u8>,
    /// The domain the client sent, UTF-16LE.
    pub domain: Vec<u8>,
    /// The challenge this connection issued.
    pub server_challenge: [u8; 8],
    /// The client's proof.
    pub proof: [u8; 16],
    /// The NTLMv2 client challenge after the proof.
    pub blob: Vec<u8>,
}

/// How far a session reaches a tree's share.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TreeAccess {
    /// Read only.
    ReadOnly,
    /// Read and write.
    ReadWrite,
}

/// A disk share as a listing names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareListing {
    /// Its name.
    pub name: String,
    /// What it says of itself.
    pub remark: String,
}

/// A verified sign-in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Verified {
    /// The account's uid.
    pub uid: u32,
    /// The session base key the proof established, wiped on drop.
    pub session_base_key: [u8; 16],
    /// The disk shares the account may reach, for a share listing.
    pub shares: Vec<ShareListing>,
}

impl Drop for Verified {
    fn drop(&mut self) {
        self.session_base_key.zeroize();
    }
}

/// Something the engine needs done.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Issue the challenge a sign-in's first leg is answered with: answered
    /// [`Answer::Challenge`]. The program verifying sign-ins issues it, so a
    /// sign-in is only ever verified against a challenge it chose.
    Challenge {
        /// The request's token.
        token: Token,
    },
    /// Verify a sign-in: answered [`Answer::Verified`].
    Verify {
        /// The request's token.
        token: Token,
        /// The session signing in, or renewing.
        session: u64,
        /// What to verify.
        sign_in: SignIn,
    },
    /// Connect a session to a disk share: answered [`Answer::Connected`].
    Connect {
        /// The request's token.
        token: Token,
        /// The session.
        session: u64,
        /// The share's name, as the client spelled it.
        share: String,
        /// The tree id the engine will give it.
        tree: u32,
    },
    /// Perform a file operation: answered [`Answer::File`].
    File {
        /// The request's token.
        token: Token,
        /// The session.
        session: u64,
        /// The tree.
        tree: u32,
        /// What to do.
        op: FileOp,
    },
    /// The client cancelled a request still waiting: answer it cancelled if
    /// it can be.
    Cancel {
        /// The request's token.
        token: Token,
    },
    /// A tree is gone, and every open on it: no answer.
    TreeClosed {
        /// The session.
        session: u64,
        /// The tree.
        tree: u32,
    },
    /// A session is gone, and everything it held: no answer.
    SessionClosed {
        /// The session.
        session: u64,
    },
    /// A new session replaces one the same account held before a reconnect:
    /// end the earlier one wherever it is. No answer.
    Replaces {
        /// The new session.
        session: u64,
        /// The session it replaces.
        previous: u64,
        /// The account both belong to.
        uid: u32,
    },
}

/// An answer to a [`Request`].
#[derive(Debug, Eq, PartialEq)]
pub enum Answer {
    /// A challenge issued: fresh CSPRNG output, never issued before.
    Challenge([u8; 8]),
    /// A sign-in verified, or refused with the status to answer.
    Verified(Result<Verified, NtStatus>),
    /// A tree connected, or refused with the status to answer.
    Connected(Result<TreeAccess, NtStatus>),
    /// A file operation's answer.
    File(FileResult),
}

/// Where a compound stands: the session, tree and open its related requests
/// inherit, and the status a failed one passes on.
#[derive(Copy, Clone, Debug, Default)]
struct Context {
    session: u64,
    tree: u32,
    file: Option<FileId>,
    failed: Option<NtStatus>,
}

/// One frame's requests, answered in order.
#[derive(Debug)]
struct Chain {
    buf: Vec<u8>,
    ranges: Vec<Range<usize>>,
    next: usize,
    /// The session the frame was sealed under.
    sealed: Option<u64>,
    context: Context,
    responses: Vec<Vec<u8>>,
}

impl Chain {
    fn message(&self, index: usize) -> &[u8] {
        &self.buf[self.ranges[index].clone()]
    }
}

/// A request the engine waits on, and what answering it needs.
#[derive(Debug)]
struct Pending {
    header: Header,
    wait: Wait,
    /// The compound it suspended, or none for one answered after its interim
    /// response.
    chain: Option<Chain>,
}

/// What a pending request is.
#[derive(Debug)]
enum Wait {
    Challenge(setup::Challenging),
    Verify(setup::Verifying),
    Connect { share: String, tree: u32 },
    File(files::Call),
}

/// An open, as the engine holds it.
#[derive(Debug)]
struct OpenFile {
    tree: u32,
    persistent: u64,
    path: SharePath,
    granted: Access,
    directory: bool,
    /// `FileModeInformation`'s flags, from the create options.
    mode: u32,
    position: u64,
    /// The key a server-side copy names this open by, once asked.
    resume_key: Option<[u8; 24]>,
    pipe: Option<PipeState>,
}

/// A connected tree.
#[derive(Debug)]
struct Tree {
    id: u32,
    share: String,
    /// `None` for `IPC$`.
    access: Option<TreeAccess>,
    revoked: bool,
}

/// A signed-in session.
#[derive(Debug)]
struct Ready {
    uid: u32,
    keys: SessionKeys,
    shares: Vec<ShareListing>,
    trees: Vec<Tree>,
    next_tree: u32,
    /// Keyed by the engine's own handles, never a client's choice, so an
    /// unkeyed hash cannot be driven to collide.
    opens: HashMap<Handle, OpenFile, BuildFastHash>,
    /// A re-authentication under way.
    renewal: Option<setup::Signing>,
}

/// A session, signing in or signed in.
#[derive(Debug)]
enum Stage {
    SigningIn(setup::Signing),
    Ready(alloc::boxed::Box<Ready>),
}

#[derive(Debug)]
struct Session {
    id: u64,
    stage: Stage,
}

/// What negotiation settled.
#[derive(Debug)]
struct Negotiated {
    dialect: Dialect,
    cipher: Cipher,
    signing: SigningAlgorithm,
    request: NegotiateRequest,
    response: NegotiateResponse,
    preauth: PreauthHash,
}

/// One client connection, server side.
pub struct Server {
    config: ServerConfig,
    framer: Framer,
    out: Vec<u8>,
    window: Window,
    negotiated: Option<Negotiated>,
    sessions: Vec<Session>,
    pending: HashMap<Token, Pending, BuildFastHash>,
    /// How many of `pending` were answered pending.
    async_waiting: usize,
    requests: VecDeque<Request>,
    next_token: Token,
    next_async: u64,
    next_handle: Handle,
    failed_sign_ins: u32,
    /// The uptime by which a client must have signed in.
    sign_in_by: Option<Duration64>,
    closed: bool,
}

impl core::fmt::Debug for Server {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Server")
            .field("sessions", &self.sessions.len())
            .field("pending", &self.pending.len())
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

/// A frame no further than one message of the largest size negotiated and
/// its headers: what a signed-in client may send.
const FRAME_SLACK: usize = 64 << 10;

/// The frame a client that has not signed in may send: a negotiation or a
/// sign-in leg, which NTLM keeps small.
const SIGN_IN_FRAME_MAX: usize = 16 << 10;

/// What one message's own processing came to.
enum Step {
    /// Answer it now.
    Respond(NtStatus, Vec<u8>),
    /// Answer it now with a create's success, naming the open a related
    /// request after it inherits.
    Created(NtStatus, Vec<u8>, FileId),
    /// Answer it with this response, already made.
    Message(Vec<u8>),
    /// Answer it once `wait` is answered; the compound waits.
    Ask(Request, Wait),
    /// Answer it pending now and in full once `wait` is answered; the
    /// compound goes on.
    AskAsync(Request, Wait),
    /// Send nothing: a cancel.
    Nothing,
}

impl Server {
    /// A connection that has just been accepted, at `uptime`: the monotonic
    /// time [`tick`](Self::tick) is given too.
    #[must_use]
    pub fn new(mut config: ServerConfig, uptime: Duration64) -> Self {
        config.max_io = config.max_io.min(u32::try_from(MAX_IO).unwrap_or(u32::MAX));
        let grace = Duration64::from_secs(
            i64::try_from(config.limits.sign_in_grace_secs).unwrap_or(i64::MAX),
        );
        Self {
            config,
            framer: Framer::with_limit(SIGN_IN_FRAME_MAX),
            out: Vec::new(),
            window: Window::new(),
            negotiated: None,
            sessions: Vec::new(),
            pending: HashMap::with_hasher(BuildFastHash::new()),
            async_waiting: 0,
            requests: VecDeque::new(),
            next_token: 0,
            next_async: 0,
            next_handle: 0,
            failed_sign_ins: 0,
            sign_in_by: Some(uptime.saturating_add(grace)),
            closed: false,
        }
    }

    /// Take `bytes` the client sent, answering what can be answered now.
    ///
    /// # Errors
    ///
    /// Whatever ends the connection: a frame that cannot be framed or opened,
    /// an unsealed message after sign-in, an SMB1 frame, a protocol violation
    /// the protocol answers by disconnecting. The connection is then closed
    /// and every later call fails.
    pub fn receive(&mut self, bytes: &[u8], env: &mut dyn Environment) -> Result<(), SmbError> {
        self.alive()?;
        let outcome = self.receive_frames(bytes, env);
        self.closing(outcome)
    }

    /// Answer the request `token`.
    ///
    /// # Errors
    ///
    /// As [`receive`](Self::receive); an answer to no request waiting, or of
    /// the wrong kind, is [`SmbError::Protocol`].
    pub fn answer(
        &mut self,
        token: Token,
        answer: Answer,
        env: &mut dyn Environment,
    ) -> Result<(), SmbError> {
        self.alive()?;
        let outcome = self.answered(token, answer, env);
        self.closing(outcome)
    }

    /// The request `token` will be a while: answer it pending now, where no
    /// request after it in its frame waits on it and the connection's pending
    /// requests are within their bound. Otherwise its frame goes on waiting.
    ///
    /// # Errors
    ///
    /// As [`receive`](Self::receive).
    pub fn going_async(&mut self, token: Token) -> Result<(), SmbError> {
        self.alive()?;
        let outcome = self.go_async(token);
        self.closing(outcome)
    }

    fn go_async(&mut self, token: Token) -> Result<(), SmbError> {
        if self.async_waiting >= self.config.limits.async_requests {
            return Ok(());
        }
        let last = |pending: &Pending| {
            pending
                .chain
                .as_ref()
                .is_some_and(|chain| chain.next == chain.ranges.len())
        };
        if !self.pending.get(&token).is_some_and(last) {
            return Ok(());
        }
        let Some(mut pending) = self.pending.remove(&token) else {
            return Ok(());
        };
        let Some(mut chain) = pending.chain.take() else {
            return Err(SmbError::Protocol);
        };
        self.next_async += 1;
        let async_id = self.next_async;
        let interim = self.response(
            &pending.header,
            NtStatus::PENDING,
            Some(async_id),
            &error_body()?,
        )?;
        chain
            .responses
            .try_reserve(1)
            .map_err(|_| SmbError::OutOfMemory)?;
        chain.responses.push(interim);
        pending.header.address = Address::Async { async_id };
        self.pending
            .try_insert(token, pending)
            .map_err(|_| SmbError::OutOfMemory)?;
        self.async_waiting += 1;
        self.send_chain(&chain)
    }

    /// Tell the client a lease of session `session` is breaking: unsolicited,
    /// under no session or message, and sealed under `session`'s keys, as
    /// every message to a client of this server is (MS-SMB2 §3.3.4.7). A
    /// session no longer signed in is told nothing: its opens, and the lease
    /// with them, are already going.
    ///
    /// # Errors
    ///
    /// As [`receive`](Self::receive).
    pub fn lease_break(
        &mut self,
        session: u64,
        notice: &crate::file::lease::LeaseBreak,
    ) -> Result<(), SmbError> {
        self.alive()?;
        let outcome = self.send_lease_break(session, notice);
        self.closing(outcome)
    }

    fn send_lease_break(
        &mut self,
        session: u64,
        notice: &crate::file::lease::LeaseBreak,
    ) -> Result<(), SmbError> {
        if self.ready(session).is_none() {
            return Ok(());
        }
        let mut enc = Encoder::new();
        Header {
            credit_charge: 0,
            status: NtStatus::SUCCESS,
            command: Command::OplockBreak,
            credits: 0,
            flags: Flags::SERVER_TO_REDIR,
            next_command: 0,
            message_id: u64::MAX,
            address: Address::Sync { tree_id: 0 },
            session_id: 0,
            signature: [0; 16],
        }
        .encode(&mut enc);
        crate::file::lease::BreakNotice::Lease(*notice).encode(&mut enc);
        let message = enc.finish()?;
        self.send(&[message], Some(session))
    }

    /// The bytes to send the client, taken.
    pub fn take_output(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.out)
    }

    /// The next thing the engine needs done.
    pub fn next_request(&mut self) -> Option<Request> {
        self.requests.pop_front()
    }

    /// The uptime at which the engine next needs [`tick`](Self::tick)ing:
    /// the end of the time a client has to sign in.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration64> {
        self.sign_in_by.filter(|_| !self.closed)
    }

    /// Let time pass to `uptime`.
    ///
    /// # Errors
    ///
    /// [`SmbError::Protocol`] once a client that has not signed in has had
    /// its grace time; the connection is closed.
    pub fn tick(&mut self, uptime: Duration64) -> Result<(), SmbError> {
        self.alive()?;
        if self.sign_in_by.is_some_and(|by| uptime >= by) {
            return self.closing(Err(SmbError::Protocol));
        }
        Ok(())
    }

    /// Replace the disk shares session `session`'s account may reach, as its
    /// share listing names them.
    pub fn set_shares(&mut self, session: u64, shares: Vec<ShareListing>) {
        if let Some(ready) = self.ready_mut(session) {
            ready.shares = shares;
        }
    }

    /// Withdraw session `session`'s trees on `share`: every request on them
    /// fails as a deleted share from now on, and their opens close.
    pub fn revoke(&mut self, session: u64, share: &str) {
        let Some(ready) = self.ready_mut(session) else {
            return;
        };
        let mut closed = Vec::new();
        for tree in &mut ready.trees {
            if !tree.revoked && crate::server::setup::same_share(&tree.share, share) {
                tree.revoked = true;
                closed.push(tree.id);
            }
        }
        ready.opens.retain(|_, open| !closed.contains(&open.tree));
        for tree in closed {
            self.requests
                .push_back(Request::TreeClosed { session, tree });
        }
    }

    /// End session `session`, which a session on another connection replaced:
    /// what it held is gone, its keys with it, so a frame sealed under them
    /// later ends the connection as any frame under keys never held does.
    pub fn expire(&mut self, session: u64) {
        if self.ready(session).is_some() {
            self.end_session(session);
        }
    }

    /// The connection ended: every session it held ends with it.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        for session in core::mem::take(&mut self.sessions) {
            if matches!(session.stage, Stage::Ready(_)) {
                self.requests.push_back(Request::SessionClosed {
                    session: session.id,
                });
            }
        }
        self.pending.clear();
        self.async_waiting = 0;
        self.out.clear();
    }

    /// Whether the connection has ended.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    fn alive(&self) -> Result<(), SmbError> {
        if self.closed {
            Err(SmbError::Protocol)
        } else {
            Ok(())
        }
    }

    fn closing(&mut self, outcome: Result<(), SmbError>) -> Result<(), SmbError> {
        if outcome.is_err() {
            self.close();
        }
        outcome
    }

    fn receive_frames(&mut self, bytes: &[u8], env: &mut dyn Environment) -> Result<(), SmbError> {
        self.framer.push(bytes)?;
        while let Some(frame) = self.framer.next_frame()? {
            let (buf, at) = frame.into_parts();
            let chain = self.open_frame(buf, at)?;
            self.run(chain, env)?;
        }
        Ok(())
    }

    /// The requests a frame carries, opened if it was sealed.
    fn open_frame(&mut self, mut buf: Vec<u8>, at: usize) -> Result<Chain, SmbError> {
        let protocol = buf.get(at..at + 4).ok_or(SmbError::Malformed)?;
        let (sealed, start) = if protocol == TRANSFORM_PROTOCOL_ID {
            let transform = Transform::parse(&buf[at..])?;
            let ready = self
                .ready_mut(transform.session_id)
                .ok_or(SmbError::Integrity)?;
            ready.keys.open(&mut buf[at..])?;
            (Some(transform.session_id), at + TRANSFORM_HEADER_LEN)
        } else if protocol == crate::header::PROTOCOL_ID {
            (None, at)
        } else {
            // SMB1, compression never negotiated, or nothing at all.
            return Err(SmbError::Protocol);
        };
        let ranges = frame::messages(&buf[start..])?
            .into_iter()
            .map(|range| start + range.start..start + range.end)
            .collect();
        Ok(Chain {
            buf,
            ranges,
            next: 0,
            sealed,
            context: Context::default(),
            responses: Vec::new(),
        })
    }

    /// Answer a compound's requests from where it stands, until one waits or
    /// all are answered.
    fn run(&mut self, mut chain: Chain, env: &mut dyn Environment) -> Result<(), SmbError> {
        while chain.next < chain.ranges.len() {
            let index = chain.next;
            chain.next += 1;
            let mut header = Header::decode(chain.message(index))?;
            if header.flags.contains(Flags::SERVER_TO_REDIR) {
                return Err(SmbError::Protocol);
            }
            let related = header.flags.contains(Flags::RELATED_OPERATIONS);
            if related {
                if index == 0 {
                    // A compound cannot begin with an inheritance.
                    let step = Step::Respond(NtStatus::INVALID_PARAMETER, error_body()?);
                    self.consume(&header)?;
                    self.finish_step(&mut chain, &header, step)?;
                    continue;
                }
                if header.session_id == u64::MAX {
                    header.session_id = chain.context.session;
                }
                if let Address::Sync { tree_id } = header.address {
                    if tree_id == u32::MAX {
                        header.address = Address::Sync {
                            tree_id: chain.context.tree,
                        };
                    }
                }
            } else {
                chain.context = Context::default();
            }
            if header.command != Command::Cancel {
                self.consume(&header)?;
            }
            chain.context.session = header.session_id;
            if let Address::Sync { tree_id } = header.address {
                chain.context.tree = tree_id;
            }
            let step = if let (true, Some(status)) = (related, chain.context.failed) {
                Step::Respond(status, error_body()?)
            } else {
                let message = chain.buf[chain.ranges[index].clone()].to_vec();
                self.request(&mut chain, &header, &message, env)?
            };
            if self.finish_step(&mut chain, &header, step)? {
                return Ok(());
            }
        }
        self.send_chain(&chain)
    }

    /// Act on a message's step: answered now, waited on, or answered pending.
    /// Whether the compound now waits.
    fn finish_step(
        &mut self,
        chain: &mut Chain,
        header: &Header,
        step: Step,
    ) -> Result<bool, SmbError> {
        match step {
            Step::Respond(status, body) => {
                if status.is_error() {
                    chain.context.failed = Some(status);
                }
                let message = self.response(header, status, None, &body)?;
                chain
                    .responses
                    .try_reserve(1)
                    .map_err(|_| SmbError::OutOfMemory)?;
                chain.responses.push(message);
                Ok(false)
            }
            Step::Created(status, body, file) => {
                chain.context.file = Some(file);
                let message = self.response(header, status, None, &body)?;
                chain
                    .responses
                    .try_reserve(1)
                    .map_err(|_| SmbError::OutOfMemory)?;
                chain.responses.push(message);
                Ok(false)
            }
            Step::Message(message) => {
                chain
                    .responses
                    .try_reserve(1)
                    .map_err(|_| SmbError::OutOfMemory)?;
                chain.responses.push(message);
                Ok(false)
            }
            Step::Nothing => Ok(false),
            Step::Ask(request, wait) => {
                let token = self.ask(request)?;
                let chain = core::mem::replace(chain, empty_chain());
                self.pending
                    .try_insert(
                        token,
                        Pending {
                            header: *header,
                            wait,
                            chain: Some(chain),
                        },
                    )
                    .map_err(|_| SmbError::OutOfMemory)?;
                Ok(true)
            }
            Step::AskAsync(request, wait) => {
                if self.async_waiting >= self.config.limits.async_requests {
                    let step = Step::Respond(NtStatus::INSUFFICIENT_RESOURCES, error_body()?);
                    return self.finish_step(chain, header, step);
                }
                self.next_async += 1;
                let async_id = self.next_async;
                let interim =
                    self.response(header, NtStatus::PENDING, Some(async_id), &error_body()?)?;
                chain
                    .responses
                    .try_reserve(1)
                    .map_err(|_| SmbError::OutOfMemory)?;
                chain.responses.push(interim);
                let token = self.ask(request)?;
                let mut header = *header;
                header.address = Address::Async { async_id };
                self.pending
                    .try_insert(
                        token,
                        Pending {
                            header,
                            wait,
                            chain: None,
                        },
                    )
                    .map_err(|_| SmbError::OutOfMemory)?;
                self.async_waiting += 1;
                Ok(false)
            }
        }
    }

    /// Queue `request` under a fresh token.
    fn ask(&mut self, mut request: Request) -> Result<Token, SmbError> {
        self.next_token += 1;
        let token = self.next_token;
        match &mut request {
            Request::Challenge { token: slot }
            | Request::Verify { token: slot, .. }
            | Request::Connect { token: slot, .. }
            | Request::File { token: slot, .. }
            | Request::Cancel { token: slot } => *slot = token,
            _ => {}
        }
        self.requests
            .try_reserve(1)
            .map_err(|_| SmbError::OutOfMemory)?;
        self.requests.push_back(request);
        Ok(token)
    }

    fn answered(
        &mut self,
        token: Token,
        answer: Answer,
        env: &mut dyn Environment,
    ) -> Result<(), SmbError> {
        let Some(Pending {
            header,
            wait,
            chain,
        }) = self.pending.remove(&token)
        else {
            // A request abandoned with its session is answered into nothing;
            // one never asked is the driver's mistake.
            return if token != 0 && token <= self.next_token {
                Ok(())
            } else {
                Err(SmbError::Protocol)
            };
        };
        let step = match (wait, answer) {
            (Wait::Challenge(challenging), Answer::Challenge(challenge)) => {
                self.challenged(&header, challenging, challenge, env)?
            }
            (Wait::Verify(verifying), Answer::Verified(verified)) => {
                self.verified(&header, verifying, verified, env)?
            }
            (Wait::Connect { share, tree }, Answer::Connected(connected)) => {
                self.connected(&header, share, tree, connected)?
            }
            (Wait::File(call), Answer::File(result)) => {
                self.file_answered(&header, call, result)?
            }
            _ => return Err(SmbError::Protocol),
        };
        if let Some(mut chain) = chain {
            if self.finish_step(&mut chain, &header, step)? {
                return Ok(());
            }
            return self.run(chain, env);
        }
        self.async_waiting = self.async_waiting.saturating_sub(1);
        // The final answer to a request answered pending before; a create's
        // open names nothing a compound could still inherit.
        let (Step::Respond(status, body) | Step::Created(status, body, _)) = step else {
            return Err(SmbError::Protocol);
        };
        let message = self.response(&header, status, None, &body)?;
        let sealed = self.sealed_for(&header);
        self.send(&[message], sealed)
    }

    /// Use the message ids a request is sent with.
    fn consume(&mut self, header: &Header) -> Result<(), SmbError> {
        self.window.consume(header.message_id, header.credit_charge)
    }

    /// The session a response to `header` is sealed under, if any.
    fn sealed_for(&self, header: &Header) -> Option<u64> {
        self.ready(header.session_id).map(|_| header.session_id)
    }

    /// One response message: the header answering `request`, then `body`,
    /// which was written behind a header-sized gap.
    fn response(
        &mut self,
        request: &Header,
        status: NtStatus,
        async_id: Option<u64>,
        body: &[u8],
    ) -> Result<Vec<u8>, SmbError> {
        let final_async = matches!(request.address, Address::Async { .. }) && async_id.is_none();
        let credits = if final_async {
            0
        } else {
            self.window.grant(request.credits)
        };
        let address = match (async_id, request.address) {
            (Some(async_id), _) => Address::Async { async_id },
            (None, address) => address,
        };
        let flags =
            Flags::SERVER_TO_REDIR.with(if request.flags.contains(Flags::RELATED_OPERATIONS) {
                Flags::RELATED_OPERATIONS
            } else {
                Flags::from_bits(0)
            });
        let mut enc = Encoder::new();
        Header {
            credit_charge: request.credit_charge,
            status,
            command: request.command,
            credits,
            flags,
            next_command: 0,
            message_id: request.message_id,
            address,
            session_id: request.session_id,
            signature: [0; 16],
        }
        .encode(&mut enc);
        enc.bytes(body.get(HEADER_LEN..).ok_or(SmbError::Protocol)?);
        enc.finish()
    }

    /// Send a compound's responses once all are made.
    fn send_chain(&mut self, chain: &Chain) -> Result<(), SmbError> {
        if chain.responses.is_empty() {
            return Ok(());
        }
        let sealed = chain.sealed;
        self.send(&chain.responses, sealed)
    }

    /// Frame `messages` as one compound, sealed under session `sealed`'s keys
    /// when there is one.
    fn send(&mut self, messages: &[Vec<u8>], sealed: Option<u64>) -> Result<(), SmbError> {
        let mut compound = Vec::new();
        let room = TRANSFORM_HEADER_LEN + messages.iter().map(|m| m.len() + 7).sum::<usize>();
        compound
            .try_reserve(room)
            .map_err(|_| SmbError::OutOfMemory)?;
        let base = if sealed.is_some() {
            TRANSFORM_HEADER_LEN
        } else {
            0
        };
        compound.resize(base, 0);
        for (index, message) in messages.iter().enumerate() {
            let start = compound.len();
            compound.extend_from_slice(message);
            if index + 1 < messages.len() {
                // Each message starts eight-byte aligned from the compound's
                // own start, not the transform's.
                compound.resize(base + (compound.len() - base).next_multiple_of(8), 0);
                let next = u32::try_from(compound.len() - start).map_err(|_| SmbError::TooLarge)?;
                compound[start + crate::header::NEXT_COMMAND_RANGE.start
                    ..start + crate::header::NEXT_COMMAND_RANGE.end]
                    .copy_from_slice(&next.to_le_bytes());
            }
        }
        if let Some(session) = sealed {
            let ready = self.ready_mut(session).ok_or(SmbError::Protocol)?;
            ready.keys.seal(session, &mut compound)?;
        }
        let prefix = frame::prefix(compound.len())?;
        self.out
            .try_reserve(prefix.len() + compound.len())
            .map_err(|_| SmbError::OutOfMemory)?;
        self.out.extend_from_slice(&prefix);
        self.out.extend_from_slice(&compound);
        Ok(())
    }

    /// Dispatch one request.
    fn request(
        &mut self,
        chain: &mut Chain,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        match header.command {
            Command::Negotiate => self.negotiate(header, message, env),
            Command::SessionSetup => self.session_setup(chain, header, message, env),
            Command::Echo
                if self.negotiated.is_some()
                    && chain.sealed.is_none()
                    && header.session_id == 0 =>
            {
                Ok(Step::Respond(NtStatus::SUCCESS, echo_body()?))
            }
            _ => {
                let session = header.session_id;
                if self.ready(session).is_none() {
                    return Ok(Step::Respond(NtStatus::USER_SESSION_DELETED, error_body()?));
                }
                // A signed-in session is served only sealed, and only under
                // its own keys.
                if chain.sealed != Some(session) {
                    return Err(SmbError::Integrity);
                }
                self.session_request(chain, header, message, env)
            }
        }
    }

    /// A request on a signed-in session.
    fn session_request(
        &mut self,
        chain: &mut Chain,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        match header.command {
            Command::Logoff => self.logoff(header),
            Command::TreeConnect => self.tree_connect(header, message),
            Command::TreeDisconnect => self.tree_disconnect(header),
            Command::Echo => Ok(Step::Respond(NtStatus::SUCCESS, echo_body()?)),
            Command::Cancel => {
                self.cancel(header);
                Ok(Step::Nothing)
            }
            _ => self.file_request(chain, header, message, env),
        }
    }

    /// A cancel: the request it names, if it waits on something that can be
    /// cancelled, is asked to give up.
    fn cancel(&mut self, header: &Header) {
        let target = self.pending.iter().find(|(_, pending)| {
            pending.header.session_id == header.session_id
                && match (header.address, pending.header.address) {
                    (Address::Async { async_id }, Address::Async { async_id: waiting }) => {
                        async_id == waiting
                    }
                    (Address::Sync { .. }, _) => pending.header.message_id == header.message_id,
                    _ => false,
                }
        });
        if let Some((&token, pending)) = target {
            if pending.chain.is_none() {
                self.requests.push_back(Request::Cancel { token });
            }
        }
    }

    fn ready(&self, session: u64) -> Option<&Ready> {
        self.sessions.iter().find_map(|s| match &s.stage {
            Stage::Ready(ready) if s.id == session => Some(&**ready),
            _ => None,
        })
    }

    fn ready_mut(&mut self, session: u64) -> Option<&mut Ready> {
        self.sessions.iter_mut().find_map(|s| match &mut s.stage {
            Stage::Ready(ready) if s.id == session => Some(&mut **ready),
            _ => None,
        })
    }

    /// The frame bound once a session is signed in.
    fn signed_in_frame_max(&self) -> usize {
        self.config.max_io as usize + FRAME_SLACK
    }

    /// The challenge's names, borrowed from the configuration.
    fn challenge_names(&self) -> crate::ntlm::acceptor::ServerNames<'_> {
        crate::ntlm::acceptor::ServerNames {
            netbios: &self.config.names.netbios,
            workgroup: &self.config.names.workgroup,
            dns: &self.config.names.dns,
        }
    }
}

/// A chain holding nothing, left where one was moved out.
fn empty_chain() -> Chain {
    Chain {
        buf: Vec::new(),
        ranges: Vec::new(),
        next: 0,
        sealed: None,
        context: Context::default(),
        responses: Vec::new(),
    }
}

/// A body written behind a header-sized gap.
fn behind_header(encode: impl FnOnce(&mut Encoder)) -> Result<Vec<u8>, SmbError> {
    let mut enc = Encoder::new();
    enc.zeros(HEADER_LEN);
    encode(&mut enc);
    enc.finish()
}

/// An error response's body, with no error data.
fn error_body() -> Result<Vec<u8>, SmbError> {
    behind_header(|enc| {
        ErrorResponse {
            context_count: 0,
            data: Vec::new(),
        }
        .encode(enc);
    })
}

/// An `ECHO` response's body.
fn echo_body() -> Result<Vec<u8>, SmbError> {
    behind_header(crate::simple::encode_empty)
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
