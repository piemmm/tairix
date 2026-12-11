//! The front, run: two listeners on port 445, a thread for each connection
//! over its socket, its workers' pipes and its children, a thread following
//! the shares document, and one announcing the server on the link. Nothing
//! polls: each thread parks on its own wait-set until something it holds is
//! ready.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::net::{AcceptedConnection, SocketAddr, SocketId, SocketStreamEvent};
use tairix_abi::net_ipc::NetAddrFamily;
use tairix_abi::netshare_ipc::SMB_PORT;
use tairix_abi::notice::NoticeTopic;
use tairix_abi::ntlm::{
    NtlmVerified, NtlmVerifyRequest, NTLM_VERIFIED_MAX, NTLM_VERIFY_REQUEST_MAX,
};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{Errno, ProcId, SPAWN_SELF};
use tairix_collections::HashMap;
use tairix_discovery::{DiscoveryError, RtDiscovery, Waited};
use tairix_hash::{BuildFastHash, HashSeed};
use tairix_log::{Event, EventId, Field, Level};
use tairix_procinfo::{document_reading, ConfigFollower, ConfigReading};
use tairix_rt::sync::{Mutex, WorkerWake};
use tairix_rt::thread::Thread;
use tairix_rt::{LogSink, PrivatePort, WaitSet};
use tairix_sandbox::memory::WorkerMemory;
use tairix_sandbox::rt::{RtSessionChannel, SessionMembers, WaitSetReaper};
use tairix_sandbox::session::{SandboxSession, SessionBounds, SessionError};
use tairix_shareconfig::SharesConfig;
use tairix_smb::negotiate::Dialect;
use tairix_smb::server::{Limits, Names, ServerConfig, Token};
use zeroize::Zeroize;

use crate::announce::{Announcer, Discovery, OwnedEntry, SERVICE};
use crate::events;
use crate::frames::{
    fragment_bytes, fragments, FromFiles, FromOpener, FromProtocol, Reassembly, ToFiles,
    ToProtocol, FRAGMENT_MAX,
};
use crate::front::{server_names, Commons, ConnKey, Connection, Host, Notice, Port};
use crate::opener::ROLE as OPENER_ROLE;

use super::roles::FILES_ROLE;

static LOG_SINK: LogSink = LogSink;

/// Bytes of framed traffic each child channel queues either way: a few
/// fragments, so a connection commits little while idle.
const QUEUE: usize = 4 * (FRAGMENT_MAX + 64);

/// Connections that have not signed in, at most: a fixed defence against a
/// stranger holding the server's connections open. Past half of it, a new
/// one is dropped at random, likelier the fuller it is.
const UNAUTHENTICATED_MAX: usize = 64;

/// Socket events taken on one wake, so one busy client cannot starve its own
/// workers' replies.
const EVENTS_PER_WAKE: usize = 32;

const TOKEN_SOCKET: u64 = 1;
const TOKEN_INBOX: u64 = 2;
const TOKEN_REAPED: u64 = 3;
const TOKEN_LISTEN_V4: u64 = 4;
const TOKEN_LISTEN_V6: u64 = 5;
const TOKEN_NOTICE: u64 = 6;
const TOKEN_SERVICES: u64 = 7;
const TOKEN_CONFIGURATION: u64 = 8;

/// The notices the announcer follows: a service starting, the discovery
/// service among them, and the host name moving.
const ANNOUNCER_NOTICES: [(NoticeTopic, u64); 2] = [
    (NoticeTopic::Services, TOKEN_SERVICES),
    (NoticeTopic::Configuration, TOKEN_CONFIGURATION),
];

/// A child's token: its slot, then which of its ends or its exit.
const fn child_token(slot: u32, part: u64) -> u64 {
    ((slot as u64 + 1) << 8) | part
}

const PART_READ: u64 = 0;
const PART_WRITE: u64 = 1;
const PART_EXIT: u64 = 2;

/// What connections share, and how each is reached.
struct Shared {
    commons: Mutex<Commons>,
    inboxes: Mutex<HashMap<ConnKey, Arc<Inbox>, BuildFastHash>>,
    unauthenticated: Mutex<usize>,
    /// The names the server answers to as they stand, followed by the
    /// announcer; each connection takes them as it is accepted.
    names: Mutex<Names>,
}

/// What one connection is told by others.
struct Inbox {
    notices: Mutex<VecDeque<Notice>>,
    wake: WorkerWake,
}

struct RtPort(Arc<Shared>);

impl Port for RtPort {
    fn commons<R>(&self, f: impl FnOnce(&mut Commons) -> R) -> R {
        f(&mut self.0.commons.lock())
    }

    fn post(&self, to: ConnKey, notice: Notice) {
        let inbox = self.0.inboxes.lock().get(&to).cloned();
        if let Some(inbox) = inbox {
            inbox.notices.lock().push_back(notice);
            inbox.wake.nudge();
        }
    }
}

/// A child's channel: its session, the fragments waiting for room, and the
/// frame being put back together.
struct Link {
    session: SandboxSession<RtSessionChannel, LogSink>,
    members: SessionMembers,
    outbox: VecDeque<Vec<u8>>,
    reassembly: Reassembly,
    pid: Option<i64>,
}

impl Link {
    fn new(channel: RtSessionChannel, set: u64, slot: u32) -> Result<Self, Errno> {
        let pid = channel.pid();
        let bounds = SessionBounds::new(QUEUE, QUEUE).map_err(|_| Errno::OutOfRange)?;
        let session =
            SandboxSession::new(channel, bounds, LogSink).map_err(|_| Errno::OutOfMemory)?;
        Ok(Self {
            session,
            members: SessionMembers::new(
                set,
                child_token(slot, PART_READ),
                child_token(slot, PART_WRITE),
            ),
            outbox: VecDeque::new(),
            reassembly: Reassembly::default(),
            pid,
        })
    }

    /// Queue `frame` in its fragments, those with no room waiting in order.
    fn send(&mut self, frame: &[u8]) {
        for (more, piece) in fragments(frame) {
            let Ok(fragment) = fragment_bytes(more, piece) else {
                self.session.condemn("a fragment the heap refused");
                return;
            };
            if self.outbox.is_empty() {
                match self.session.send(&fragment) {
                    Ok(()) => continue,
                    Err(SessionError::OutboundFull) => {}
                    Err(_) => return,
                }
            }
            if self.outbox.try_reserve(1).is_err() {
                self.session.condemn("an outbox the heap refused");
                return;
            }
            self.outbox.push_back(fragment);
        }
    }

    fn writable(&mut self) {
        if self.session.on_writable().is_err() {
            return;
        }
        while let Some(fragment) = self.outbox.front() {
            match self.session.send(fragment) {
                Ok(()) => {
                    self.outbox.pop_front();
                }
                Err(_) => break,
            }
        }
    }

    /// The whole frames the child has sent.
    fn readable(&mut self) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        if self.session.on_readable().is_err() {
            return frames;
        }
        while let Ok(Some(fragment)) = self.session.recv(<[u8]>::to_vec) {
            match self.reassembly.take(&fragment) {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => {}
                Err(_) => {
                    self.session.condemn("a malformed fragment");
                    break;
                }
            }
        }
        frames
    }

    fn sync(&mut self) {
        let wants_write = self.session.wants_write() || !self.outbox.is_empty();
        let _ = self.members.sync(
            self.session.descriptors(),
            self.session.wants_read(),
            wants_write,
        );
    }

    fn end(mut self) {
        self.members.release();
        let _ = self.session.end();
    }
}

/// What a child slot holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Child {
    Files(u64),
    Opener(Token),
}

/// One connection's own world: its socket, its children and its wait-set.
struct RtHost {
    set: WaitSet,
    socket: SocketId,
    backlog: Vec<u8>,
    worker: Option<Link>,
    links: HashMap<u32, Link, BuildFastHash>,
    slots: HashMap<u32, Child, BuildFastHash>,
    next_slot: u32,
    reaper: Arc<WaitSetReaper>,
}

impl RtHost {
    fn slot_of(&self, child: Child) -> Option<u32> {
        self.slots
            .iter()
            .find(|(_, held)| **held == child)
            .map(|(slot, _)| *slot)
    }

    fn adopt(&mut self, child: Child, channel: RtSessionChannel) -> Result<u32, Errno> {
        self.next_slot += 1;
        let slot = self.next_slot;
        let link = Link::new(channel, self.set.handle(), slot)?;
        if let Some(pid) = link.pid {
            let _ = self.set.add(
                WaitSourceKind::Child,
                u64::try_from(pid).unwrap_or(0),
                child_token(slot, PART_EXIT),
            );
        }
        self.links
            .try_insert(slot, link)
            .map_err(|_| Errno::OutOfMemory)?;
        self.slots
            .try_insert(slot, child)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(slot)
    }

    fn release(&mut self, child: Child) {
        if let Some(slot) = self.slot_of(child) {
            self.slots.remove(&slot);
            if let Some(link) = self.links.remove(&slot) {
                link.end();
            }
        }
    }

    fn flush_client(&mut self) {
        let mut sent = 0;
        while sent < self.backlog.len() {
            let end = self
                .backlog
                .len()
                .min(sent + tairix_abi::net::SOCKET_MAX_DATAGRAM);
            match tairix_rt::net::stream_send(self.socket, &self.backlog[sent..end]) {
                Ok(0) | Err(_) => break,
                Ok(taken) => sent += taken as usize,
            }
        }
        self.backlog.drain(..sent);
    }
}

impl Host for RtHost {
    type Files = u64;
    type Opener = Token;

    fn uptime(&self) -> Duration64 {
        Duration64::from_nanos(tairix_rt::clock_get())
    }

    fn wall(&self) -> Time64 {
        tairix_rt::wall_time().map_or(Time64::UNIX_EPOCH, |reading| reading.time())
    }

    fn random(&mut self, out: &mut [u8]) {
        // An unseeded generator leaves the bytes zero, and the connection
        // still fails closed: its sign-ins cannot verify.
        let _ = tairix_rt::random_fill(out);
    }

    fn to_protocol(&mut self, frame: &ToProtocol) {
        let Ok(mut bytes) = frame.encode() else {
            return;
        };
        if let Some(worker) = self.worker.as_mut() {
            worker.send(&bytes);
        }
        if frame.is_secret() {
            bytes.zeroize();
        }
    }

    fn to_client(&mut self, bytes: &[u8]) {
        if self.backlog.try_reserve(bytes.len()).is_ok() {
            self.backlog.extend_from_slice(bytes);
            self.flush_client();
        }
    }

    fn verify(&mut self, request: &NtlmVerifyRequest<'_>) -> Result<NtlmVerified, Errno> {
        let mut encoded = [0u8; NTLM_VERIFY_REQUEST_MAX];
        let len = request.encode(&mut encoded)?;
        let mut out = [0u8; NTLM_VERIFIED_MAX];
        let answered = tairix_rt::ntlm_verify(&encoded[..len], &mut out)
            .map_err(Errno::from_syscall)
            .and_then(|written| NtlmVerified::decode(&out[..written]));
        out.zeroize();
        answered
    }

    fn spawn_files(&mut self, session: u64, uid: u32) -> Result<(u64, ProcId), Errno> {
        let reaper: Arc<dyn tairix_sandbox::session::Reaper + Send + Sync> = self.reaper.clone();
        let (channel, origin) =
            RtSessionChannel::launch_as(SPAWN_SELF, &[SPAWN_SELF, FILES_ROLE], uid, reaper)?;
        self.adopt(Child::Files(session), channel)?;
        Ok((session, origin.proc_id()))
    }

    fn to_files(&mut self, files: &u64, frame: &ToFiles) {
        let Ok(bytes) = frame.encode() else {
            return;
        };
        if let Some(slot) = self.slot_of(Child::Files(*files)) {
            if let Some(link) = self.links.get_mut(&slot) {
                link.send(&bytes);
            }
        }
    }

    fn end_files(&mut self, files: u64) {
        self.release(Child::Files(files));
    }

    fn spawn_opener(
        &mut self,
        token: Token,
        uid: u32,
        share: &str,
        recipient: ProcId,
    ) -> Result<(Token, ProcId), Errno> {
        let mut hex = [0u8; tairix_abi::PROC_ID_HEX_LEN];
        let hex = recipient.write_hex(&mut hex);
        let reaper: Arc<dyn tairix_sandbox::session::Reaper + Send + Sync> = self.reaper.clone();
        let argv = [SPAWN_SELF, OPENER_ROLE, share.as_bytes(), hex.as_bytes()];
        let (channel, origin) = RtSessionChannel::launch_as(SPAWN_SELF, &argv, uid, reaper)?;
        self.adopt(Child::Opener(token), channel)?;
        Ok((token, origin.proc_id()))
    }

    fn end_opener(&mut self, opener: Token) {
        self.release(Child::Opener(opener));
    }

    fn log(&self, level: Level, id: EventId, message: &str, fields: &[Field<'_>]) {
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level,
                id,
                message,
                fields,
            },
        );
    }
}

/// How this server names itself to a connection that reached it at `local`.
fn server_config(base: &Names, local: &SocketAddr) -> ServerConfig {
    let mut names = base.clone();
    if let Some(address) = address_text(local) {
        names.targets.push(address);
    }
    ServerConfig {
        server_guid: guid_of(&base.dns),
        floor: Dialect::Smb300,
        names,
        max_io: u32::try_from(tairix_smb::file::MAX_IO).unwrap_or(u32::MAX),
        limits: Limits::DEFAULT,
    }
}

/// A stable server GUID: the same on every connection, from the name it
/// answers to.
fn guid_of(name: &str) -> [u8; 16] {
    let digest = tairix_crypto::sha256(name.as_bytes());
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&digest[..16]);
    guid
}

/// An address as a client names a server by it.
fn address_text(address: &SocketAddr) -> Option<String> {
    use core::fmt::Write;
    let mut text = String::new();
    match address.family {
        NetAddrFamily::V4 => {
            let a = &address.addr;
            write!(text, "{}.{}.{}.{}", a[0], a[1], a[2], a[3]).ok()?;
        }
        NetAddrFamily::V6 => {
            for (index, pair) in address.addr.chunks(2).enumerate() {
                if index > 0 {
                    text.push(':');
                }
                write!(text, "{:x}", u16::from_be_bytes([pair[0], pair[1]])).ok()?;
            }
        }
    }
    Some(text)
}

/// Serve as the front.
pub fn front() -> i32 {
    let Some(seed) = tairix_rt::hash_seed() else {
        return 70;
    };
    let shared = Arc::new(Shared {
        commons: Mutex::new(Commons::new(seed)),
        inboxes: Mutex::new(HashMap::with_hasher(BuildFastHash::new())),
        unauthenticated: Mutex::new(0),
        names: Mutex::new(server_names(&host_name(), [])),
    });
    let follower = Arc::clone(&shared);
    if Thread::spawn(move || follow_shares(&follower)).is_err() {
        return 70;
    }
    listen(&shared, seed)
}

/// The machine's host name as it stands, or none when it cannot be read.
fn host_name() -> String {
    tairix_procinfo::hostname(&tairix_procinfo::IpcTransport).unwrap_or_default()
}

/// The discovery service as the announcer reaches it: one session at a time,
/// following the announcer's notices so one park covers them both.
struct RtAnnounce {
    session: Option<RtDiscovery>,
}

impl Discovery for RtAnnounce {
    fn publish(&mut self, label: &[u8]) -> Result<u32, DiscoveryError> {
        let mut discovery = RtDiscovery::open()?;
        for (topic, token) in ANNOUNCER_NOTICES {
            discovery.follow(
                WaitSourceKind::SystemNotice,
                u64::from(topic.as_u32()),
                token,
            )?;
        }
        let request = discovery.session().publish(label, SERVICE, SMB_PORT, b"")?;
        self.session = Some(discovery);
        Ok(request)
    }

    fn collect(
        &mut self,
        each: &mut dyn FnMut(&tairix_abi::discovery_ipc::Entry<'_>),
    ) -> Result<bool, DiscoveryError> {
        self.session
            .as_mut()
            .ok_or(DiscoveryError::Unavailable)?
            .session()
            .collect(each)
    }

    fn end(&mut self) {
        self.session = None;
    }
}

/// Announce the server on the link for as long as it serves, parked between
/// news: the session's doorbell, the notices it follows, and a refused
/// publication's retry. The names the server answers to follow the host name
/// and the names its announcement stands under.
fn announce(shared: &Shared) {
    let Ok(idle) = WaitSet::create() else {
        return;
    };
    for (topic, token) in ANNOUNCER_NOTICES {
        if idle
            .add(
                WaitSourceKind::SystemNotice,
                u64::from(topic.as_u32()),
                token,
            )
            .is_err()
        {
            return;
        }
    }
    let mut link = RtAnnounce { session: None };
    let mut announcer = Announcer::default();
    let mut hostname = host_name();
    announcer.host_named(&mut link, &LOG_SINK, tairix_rt::clock_get(), &hostname);
    while !announcer.is_done() {
        follow_names(shared, &hostname, &announcer);
        let until = announcer.wake_at();
        let woken = if let Some(discovery) = link.session.as_mut() {
            let mut entries = Vec::new();
            let waited = discovery.wait(until, &mut |entry| {
                if entries.try_reserve(1).is_ok() {
                    entries.push(OwnedEntry::of(entry));
                }
            });
            announcer.on_rung(&mut link, &LOG_SINK, tairix_rt::clock_get(), &entries);
            match waited {
                Ok(Waited::Rung) => continue,
                Ok(Waited::TimedOut) => None,
                Ok(Waited::Woken(token)) => Some(token),
                Err(error) => {
                    announcer.session_failed(&mut link, &LOG_SINK, tairix_rt::clock_get(), error);
                    continue;
                }
            }
        } else {
            match idle.wait_until(until.unwrap_or(u64::MAX)) {
                Ok(woken) => woken,
                // A dead wait-set would turn the loop into a busy poll.
                Err(_) => return,
            }
        };
        let now = tairix_rt::clock_get();
        match woken {
            None => announcer.on_wake(&mut link, &LOG_SINK, now),
            Some(TOKEN_SERVICES) => announcer.on_services(&mut link, &LOG_SINK, now),
            Some(_) => {
                hostname = host_name();
                announcer.host_named(&mut link, &LOG_SINK, now, &hostname);
            }
        }
    }
    follow_names(shared, &hostname, &announcer);
}

/// Bring the names the server answers to in line with `hostname` and the
/// names the announcement stands under.
fn follow_names(shared: &Shared, hostname: &str, announcer: &Announcer) {
    let names = server_names(hostname, announcer.claimed_hosts());
    let mut held = shared.names.lock();
    if held.targets != names.targets {
        *held = names;
    }
}

/// Follow the shares document, telling every connection when it changes.
fn follow_shares(shared: &Shared) {
    let Ok(set) = WaitSet::create() else {
        return;
    };
    let _ = set.add(
        WaitSourceKind::SystemNotice,
        u64::from(NoticeTopic::Configuration.as_u32()),
        TOKEN_NOTICE,
    );
    let mut follower: ConfigFollower<SharesConfig, SharesConfig> =
        ConfigFollower::new(SharesConfig::clone);
    let mut unreadable = false;
    loop {
        let reading: ConfigReading<SharesConfig> = document_reading::<SharesConfig>();
        let now_unreadable = matches!(reading, ConfigReading::Refused | ConfigReading::Unavailable);
        if now_unreadable && !unreadable {
            record(
                events::SHARES_UNREADABLE,
                "the shares document could not be read",
            );
        }
        unreadable = now_unreadable;
        let now = tairix_rt::clock_get();
        if let Some(config) = follower.take(now, reading) {
            shared.commons.lock().set_config(Arc::new(config.clone()));
            let keys: Vec<ConnKey> = shared.inboxes.lock().keys().copied().collect();
            for key in keys {
                notify(shared, key, Notice::Shares);
            }
        }
        let deadline = follower.retry_at().unwrap_or(u64::MAX);
        if set.wait_until(deadline).is_err() {
            return;
        }
    }
}

fn notify(shared: &Shared, to: ConnKey, notice: Notice) {
    let inbox = shared.inboxes.lock().get(&to).cloned();
    if let Some(inbox) = inbox {
        inbox.notices.lock().push_back(notice);
        inbox.wake.nudge();
    }
}

/// Accept connections on both families, each onto a thread of its own.
fn listen(shared: &Arc<Shared>, seed: HashSeed) -> i32 {
    let Ok(set) = WaitSet::create() else {
        return 70;
    };
    let mut listeners = Vec::new();
    for (family, token) in [
        (NetAddrFamily::V4, TOKEN_LISTEN_V4),
        (NetAddrFamily::V6, TOKEN_LISTEN_V6),
    ] {
        match listener(family) {
            Ok((socket, port)) => {
                let _ = set.add(WaitSourceKind::Port, port.id(), token);
                listeners.push((socket, port));
            }
            Err(errno) => log_unavailable(errno),
        }
    }
    if listeners.is_empty() {
        return 70;
    }
    record(events::SERVICE_STARTED, events::LISTENING);
    // Only now: the discovery service admits a publication only for a port
    // its publisher already serves.
    let announcer = Arc::clone(shared);
    if Thread::spawn(move || announce(&announcer)).is_err() {
        log_unavailable(Errno::OutOfMemory);
    }
    let mut next_key: ConnKey = 0;
    let mut buf = alloc::vec![0u8; SocketStreamEvent::MAX_WIRE_LEN];
    loop {
        if set.wait_until(u64::MAX).is_err() {
            return 70;
        }
        for (socket, port) in &listeners {
            while tairix_rt::net::stream_recv(port.id(), &mut buf).is_ok() {}
            loop {
                let Ok(conn_port) = PrivatePort::bind(SocketStreamEvent::MAX_WIRE_LEN, 32) else {
                    break;
                };
                match tairix_rt::net::accept(*socket, conn_port.id()) {
                    Ok(accepted) => {
                        next_key += 1;
                        admit(shared, seed, next_key, accepted, conn_port);
                    }
                    Err(_) => break,
                }
            }
        }
    }
}

fn listener(family: NetAddrFamily) -> Result<(SocketId, PrivatePort), Errno> {
    let port = PrivatePort::bind(SocketStreamEvent::MAX_WIRE_LEN, 32)?;
    let socket = tairix_rt::net::stream_socket(family, port.id())?;
    tairix_rt::net::bind(
        socket,
        SocketAddr {
            family,
            addr: [0; 16],
            port: SMB_PORT,
        },
    )?;
    tairix_rt::net::listen(socket)?;
    Ok((socket, port))
}

/// Admit an accepted connection onto its own thread, or refuse it.
fn admit(
    shared: &Arc<Shared>,
    seed: HashSeed,
    key: ConnKey,
    accepted: AcceptedConnection,
    port: PrivatePort,
) {
    let admitted = {
        let mut unauthenticated = shared.unauthenticated.lock();
        let room = *unauthenticated < UNAUTHENTICATED_MAX && !early_drop(*unauthenticated);
        if room {
            *unauthenticated += 1;
        }
        room
    };
    if !admitted {
        let _ = tairix_rt::net::close(accepted.socket);
        record(
            events::CONNECTION_REFUSED,
            "too many connections not signed in",
        );
        return;
    }
    let config = server_config(&shared.names.lock(), &accepted.local);
    let shared = Arc::clone(shared);
    let spawned = Thread::spawn(move || serve(&shared, key, accepted, &port, config, seed));
    if spawned.is_err() {
        record(events::CONNECTION_REFUSED, "no thread for the connection");
    }
}

/// Whether a connection arriving while `waiting` have not signed in is
/// dropped: never below half the bound, then likelier the nearer it is.
fn early_drop(waiting: usize) -> bool {
    let half = UNAUTHENTICATED_MAX / 2;
    if waiting < half {
        return false;
    }
    let mut draw = [0u8; 1];
    let _ = tairix_rt::random_fill(&mut draw);
    usize::from(draw[0]) * half < (waiting - half) * 256
}

/// Serve one connection until it ends.
fn serve(
    shared: &Arc<Shared>,
    key: ConnKey,
    accepted: AcceptedConnection,
    port: &PrivatePort,
    config: ServerConfig,
    seed: HashSeed,
) {
    let inbox = Arc::new(Inbox {
        notices: Mutex::new(VecDeque::new()),
        wake: WorkerWake::create(),
    });
    let _ = shared.inboxes.lock().try_insert(key, Arc::clone(&inbox));
    let Ok(set) = WaitSet::create() else {
        return;
    };
    let reaper = Arc::new(WaitSetReaper::new(set.handle(), TOKEN_REAPED));
    let mut host = RtHost {
        set,
        socket: accepted.socket,
        backlog: Vec::new(),
        worker: None,
        links: HashMap::with_hasher(BuildFastHash::new()),
        slots: HashMap::with_hasher(BuildFastHash::new()),
        next_slot: 0,
        reaper,
    };
    let rt_port = RtPort(Arc::clone(shared));
    let worker = RtSessionChannel::launch(SPAWN_SELF, WorkerMemory::Messages, None)
        .and_then(|channel| Link::new(channel, host.set.handle(), 0));
    match worker {
        Ok(link) => {
            if let Some(pid) = link.pid {
                let _ = host.set.add(
                    WaitSourceKind::Child,
                    u64::try_from(pid).unwrap_or(0),
                    child_token(0, PART_EXIT),
                );
            }
            host.worker = Some(link);
        }
        Err(errno) => {
            log_unavailable(errno);
            finish(shared, key, true);
            return;
        }
    }
    let _ = host.set.add(WaitSourceKind::Port, port.id(), TOKEN_SOCKET);
    if let Some(read) = inbox.wake.read_end() {
        let _ = host
            .set
            .add(WaitSourceKind::Stream, u64::from(read), TOKEN_INBOX);
    }
    let mut peer = [0u8; 16];
    peer.copy_from_slice(&accepted.peer.addr);
    let mut connection = Connection::start(key, peer, config, seed, &mut host);
    let mut counted = true;
    let mut buf = alloc::vec![0u8; SocketStreamEvent::MAX_WIRE_LEN];
    while !connection.is_closed() {
        sync(&mut host);
        let deadline = connection
            .deadline()
            .map_or(u64::MAX, |uptime| uptime.saturating_total_nanos());
        let token = match host.set.wait_until(deadline) {
            Ok(Some(token)) => token,
            Ok(None) => {
                connection.tick(&mut host);
                continue;
            }
            Err(_) => break,
        };
        dispatch(
            &mut connection,
            &mut host,
            &rt_port,
            &inbox,
            port,
            token,
            &mut buf,
        );
        if counted && connection.signed_in() {
            counted = false;
            *shared.unauthenticated.lock() -= 1;
        }
    }
    connection.close(&mut host, &rt_port);
    finish(shared, key, counted);
    if let Some(worker) = host.worker.take() {
        worker.end();
    }
    let slots: Vec<u32> = host.links.keys().copied().collect();
    for slot in slots {
        if let Some(link) = host.links.remove(&slot) {
            link.end();
        }
    }
    let _ = tairix_rt::net::close(host.socket);
}

fn finish(shared: &Shared, key: ConnKey, counted: bool) {
    shared.inboxes.lock().remove(&key);
    if counted {
        let mut unauthenticated = shared.unauthenticated.lock();
        *unauthenticated = unauthenticated.saturating_sub(1);
    }
}

fn sync(host: &mut RtHost) {
    if let Some(worker) = host.worker.as_mut() {
        worker.sync();
    }
    for link in host.links.values_mut() {
        link.sync();
    }
}

#[allow(clippy::too_many_arguments)] // One wake's whole context, as the loop holds it.
fn dispatch(
    connection: &mut Connection<RtHost>,
    host: &mut RtHost,
    port: &RtPort,
    inbox: &Inbox,
    socket_port: &PrivatePort,
    token: u64,
    buf: &mut [u8],
) {
    match token {
        TOKEN_SOCKET => {
            for _ in 0..EVENTS_PER_WAKE {
                match tairix_rt::net::stream_recv(socket_port.id(), buf) {
                    Ok(SocketStreamEvent::Data { payload, .. }) => {
                        let payload = payload.to_vec();
                        connection.received(host, &payload);
                    }
                    Ok(SocketStreamEvent::Room { .. }) => host.flush_client(),
                    Ok(SocketStreamEvent::Closed { .. }) => {
                        connection.close(host, port);
                        return;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        TOKEN_INBOX => {
            inbox.wake.drain();
            let notices: Vec<Notice> = inbox.notices.lock().drain(..).collect();
            for notice in notices {
                connection.notice(host, port, notice);
            }
        }
        TOKEN_REAPED => host.reaper.collect(),
        token => child_event(connection, host, port, token),
    }
}

fn child_event(connection: &mut Connection<RtHost>, host: &mut RtHost, port: &RtPort, token: u64) {
    let slot = u32::try_from((token >> 8).saturating_sub(1)).unwrap_or(u32::MAX);
    let which = token & 0xff;
    if slot == 0 {
        match which {
            PART_READ => {
                let frames = host.worker.as_mut().map(Link::readable).unwrap_or_default();
                for frame in frames {
                    match FromProtocol::decode(&frame) {
                        Ok(frame) => connection.protocol(host, port, frame),
                        Err(_) => connection.close(host, port),
                    }
                }
            }
            PART_WRITE => {
                if let Some(worker) = host.worker.as_mut() {
                    worker.writable();
                }
            }
            _ => connection.close(host, port),
        }
        return;
    }
    let Some(child) = host.slots.get(&slot).copied() else {
        return;
    };
    match which {
        PART_READ => {
            let frames = host
                .links
                .get_mut(&slot)
                .map(Link::readable)
                .unwrap_or_default();
            for frame in frames {
                match child {
                    Child::Files(session) => {
                        if let Ok(frame) = FromFiles::decode(&frame) {
                            connection.files(host, port, session, frame);
                        }
                    }
                    Child::Opener(token) => {
                        if let Ok(frame) = FromOpener::decode(&frame) {
                            connection.opener(host, token, frame);
                        }
                    }
                }
            }
        }
        PART_WRITE => {
            if let Some(link) = host.links.get_mut(&slot) {
                link.writable();
            }
        }
        _ => {
            host.slots.remove(&slot);
            if let Some(link) = host.links.remove(&slot) {
                link.end();
            }
            match child {
                Child::Files(session) => connection.files_ended(host, port, session),
                Child::Opener(token) => connection.opener_ended(host, token),
            }
        }
    }
}

fn record(id: EventId, message: &str) {
    tairix_log::log(
        &LOG_SINK,
        &Event {
            level: Level::Info,
            id,
            message,
            fields: &[],
        },
    );
}

fn log_unavailable(errno: Errno) {
    tairix_log::log(
        &LOG_SINK,
        &Event {
            level: Level::Error,
            id: events::SERVICE_UNAVAILABLE,
            message: "the file server could not start a part of itself",
            fields: &[Field {
                key: "errno",
                value: tairix_log::FieldValue::SignedInt(errno.to_syscall()),
            }],
        },
    );
}
