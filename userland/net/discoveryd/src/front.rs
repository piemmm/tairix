//! The front: the process holding the multicast DNS sockets and every
//! authority, which never parses a byte a peer sent.
//!
//! It owns one supervised decoder ([`crate::decoder`]) and drives it:
//!
//! * **Relay.** A datagram the stack delivered is relayed only when the stack
//!   found its sender on-link, the sender is within its relay budget, and the
//!   decoder runs an engine for the interface; the payload crosses unread. A
//!   sender past its budget is refused before the budget every sender shares
//!   is charged, so one flooding peer cannot starve the rest.
//! * **Links.** The stack tells each socket every interface its group
//!   membership rides and every edge on one. The front tells the decoder, and
//!   believes nothing the decoder says about an interface until the decoder
//!   has acknowledged the edge, so an answer an engine emitted before its link
//!   went down is never taken for one after.
//! * **Questions.** A client's typed request becomes one or two questions,
//!   each shared with every request asking it, admitted against the caller's
//!   kernel-attested identity and grants. The front holds the decoder to its
//!   word ([`crate::questions`]): an answer is taken only for a question it
//!   asked, on an interface the decoder runs, within what an honest engine
//!   could hold.
//! * **Transmit.** The decoder asks to send; the front sends only to the
//!   group, within a per-interface budget, or back to a peer it relayed from
//!   on that interface within the last second, once for each datagram it
//!   relayed.
//! * **Back-pressure and time**, as before: a datagram the decoder's queue has
//!   no room for is held, and everything after it waits, so the decoder sees
//!   frames in the order they were decided; ticks come no closer together
//!   than [`MIN_TICK_INTERVAL_NS`].
//! * **Publication.** A client's publication is admitted only when the
//!   caller is an application the kernel attests, granted the type, and
//!   itself serving the port it names — which the stack confirms and then
//!   watches, so the announcement ends with the socket. It is announced on
//!   every link whose posture is `publish` and from which the socket is
//!   reached, at this computer's host record there ([`crate::publications`]).
//! * **Containment.** A decoder that dies, breaks the framing, or sends a
//!   frame the front cannot believe is reaped and logged, everything derived
//!   from it is dropped and flushed from every client, and its replacement —
//!   keyed afresh — is told every link and asked every question again, and
//!   announces every publication again.
//!
//! Every instant here is monotonic nanoseconds, the unit the owner's clock and
//! wait-set speak.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_abi::discovery_ipc::{
    encode_doorbell, encode_id_reply, Change, DiscoveryRequest, Entry, Query, ServiceTypeField,
    Standing, Transport, PUBLISH_ACCOUNT_BURST, PUBLISH_ACCOUNT_RATE, REQUESTS_PER_ACCOUNT,
};
use tairix_abi::ipc::IPC_MEMORY_RETRY_NS;
use tairix_abi::net::{
    SocketAddr, SocketDatagram, SocketDelivery, SocketId, SocketLinkEvent, SocketStreamEvent,
    SocketType, StreamCloseReason, WatchedEndpoint,
};
use tairix_abi::net_ipc::{
    address_parts, ip_from_parts, DiscoveryPosture, NetAddrFamily, NetInterfaceStateRecord,
    IF_NAME_LEN,
};
use tairix_abi::reply::encode_status_reply;
use tairix_abi::time::{Duration64, NANOS_PER_SEC_U64};
use tairix_abi::{CapabilityId, Errno, FieldValue, Origin, ProcId};
use tairix_hash::HashSeed;
use tairix_inline::{ArrayString, ArrayVec};
use tairix_log::{Event, Field, Level, Sink};
use tairix_net::dnssd::{InstanceName, ServiceType, MAX_SERVICE_TYPE_TEXT_LEN};
use tairix_net::http::{Authority, Host as UrlHost, HostName};
use tairix_net::mdns::{Destination, NameKind, TxtRecord, GROUP_V4, GROUP_V6, MAX_QUESTIONS, PORT};
use tairix_net::rate::{PeerBudgets, TokenBucket};
use tairix_net::wsd::{self, Endpoint, MetadataPath, Uuid, MAX_FETCHES, MAX_METADATA};
use tairix_net::IpAddr;
use tairix_sandbox::proto::FRAME_HEADER_LEN;
use tairix_sandbox::session::{SessionBounds, SessionDescriptors, SessionError};
use tairix_sandbox::supervise::{SessionLauncher, SupervisedSession};
use tairix_util::fallible;
use tairix_util::secret::Wiped;

use crate::events::{
    DECODER_STARTED, DOORBELLS_LOST, HOST_CONFLICTED, PUBLICATION_CONFLICTED,
    PUBLICATION_WITHDRAWN, PUBLISHED, REQUEST_DENIED,
};
use crate::grants::Grants;
use crate::publications::{
    admits_rename, Admitted, Announcement, HostLabel, HostTold, InterfaceView, OnLink, Publication,
    Publications, Serving,
};
use crate::query::{plan, Needs, QUESTIONS_PER_REQUEST};
use crate::questions::{Questions, Spend, Verdict};
use crate::sessions::{Session, Sessions, Subscribed};
use crate::wire::{
    Budgets, Edge, FetchRequest, FromDecoder, FromWsd, HostAddresses, Reported, ToDecoder, ToWsd,
    CACHE_KEY_LEN, CONFIGURE_LEN, CONTROL_MAX, GROUP_BURST, GROUP_RATE, MAX_FROM_DECODER,
    MAX_TO_DECODER, RNG_KEY_LEN, TICK_LEN, WSD_BURST, WSD_RATE,
};

/// Bytes of frames the front may hold queued for its decoder.
pub const OUTBOUND_QUEUE: usize = 64 * 1024;

/// Bytes of the decoder's frames the front accumulates before taking them:
/// room for a burst of answers from one datagram.
pub const INBOUND_QUEUE: usize = 16 * 1024;

/// The least time between two ticks, however soon the decoder asks.
pub const MIN_TICK_INTERVAL_NS: u64 = 10_000_000;

/// Senders whose relay budget is tracked at once.
const RELAY_TRACKED_SOURCES: usize = 32;

/// Datagrams one sender may have relayed in a burst, and per second after.
const RELAY_SOURCE_BURST: u32 = 64;
const RELAY_SOURCE_RATE: u32 = 32;

/// The same for every sender together.
const RELAY_SHARED_BURST: u32 = 2048;
const RELAY_SHARED_RATE: u32 = 1024;

/// WS-Discovery senders whose relay budget is tracked at once, each held to
/// a burst and a rate far above a computer's few announcements a minute,
/// beneath one budget all of them share.
const WSD_TRACKED_SOURCES: usize = 32;
const WSD_SOURCE_BURST: u32 = 16;
const WSD_SOURCE_RATE: u32 = 4;
const WSD_SHARED_BURST: u32 = 256;
const WSD_SHARED_RATE: u32 = 128;

/// WS-Discovery senders remembered as places a fetch may go, and for how
/// long after one was last relayed: as long as the decoder keeps a computer
/// that has stopped answering.
const WSD_SENDERS: usize = 32;
const WSD_SENDER_WINDOW_NS: u64 = 150_000_000_000;

/// Metadata fetches in flight on every link together.
const FETCHES: usize = 8;

/// How long a fetch may take, from opening its connection to the target
/// closing it.
const FETCH_DEADLINE_NS: u64 = 5_000_000_000;

/// The longest metadata request the front builds: the HTTP head naming a
/// longest path and host name, and a WS-Transfer `Get` around a longest
/// endpoint.
const FETCH_REQUEST_MAX: usize = 2048;

/// Accounts whose budgets are tracked; a quieter one forgotten can only be
/// handed a fresh budget.
const BUDGETED_ACCOUNTS: usize = 64;

/// Fresh questions one account's requests may raise in a burst, and per
/// second after. Each is queried on every link out of the group budget every
/// client shares — 32 to a datagram, 8 datagrams a second — so one account
/// takes at most half a datagram a second of it, and a client churning names
/// cannot starve another's first query.
const FRESH_ACCOUNT_BURST: u32 = 64;
const FRESH_ACCOUNT_RATE: u32 = 16;

/// The same for every account together: a quarter of the group budget.
const FRESH_SHARED_BURST: u32 = 256;
const FRESH_SHARED_RATE: u32 = 64;

/// Replays one account's requests may have the decoder make in a burst, and
/// per second after: each walks everything its question holds, so a client
/// starting and stopping one request in a loop costs no more than this.
const REPLAY_ACCOUNT_BURST: u32 = 32;
const REPLAY_ACCOUNT_RATE: u32 = 8;

/// The same for every account together.
const REPLAY_SHARED_BURST: u32 = 256;
const REPLAY_SHARED_RATE: u32 = 64;

/// Peers a reply may be owed to at once.
const ASKERS: usize = 32;

/// How long after a relayed datagram its sender may be answered directly:
/// past the half-second a responder may hold an answer back (RFC 6762 §6).
const ASKER_WINDOW_NS: u64 = NANOS_PER_SEC_U64;

/// Direct replies one sender can be owed at once.
const ASKER_CREDITS: u8 = 4;

/// Publications every account together may make in a burst, and per second
/// after.
const PUBLISH_SHARED_BURST: u32 = 16;
const PUBLISH_SHARED_RATE: u32 = 4;

/// How long a retirement waits for the decoder's last goodbye: past the
/// half-second two goodbyes take, well within the service manager's grace.
const RETIRE_LIMIT_NS: u64 = 2 * NANOS_PER_SEC_U64;

/// How long after the stack's interfaces could not be read they are read
/// again, doubling with each failure to [`INTERFACES_RETRY_MAX_NS`].
const INTERFACES_RETRY_NS: u64 = NANOS_PER_SEC_U64;
const INTERFACES_RETRY_MAX_NS: u64 = 32 * NANOS_PER_SEC_U64;

/// How long the decoder may owe an acknowledgement before it is condemned.
/// An honest one answers as it reads the frame, so only a withheld answer
/// runs this long — holding question slots and account charges hostage —
/// and the bound leaves a decoder starved of the CPU ample time.
const ACK_DEADLINE_NS: u64 = 30_000_000_000;

// Every frame either side can send fits the queue it crosses, so a refusal
// is back-pressure and never a frame that can never be sent.
const _: () = assert!(OUTBOUND_QUEUE - FRAME_HEADER_LEN >= MAX_TO_DECODER);
const _: () = assert!(INBOUND_QUEUE - FRAME_HEADER_LEN >= MAX_FROM_DECODER);

/// The question slots one account may keep: its requests' subscriptions and
/// the questions it left that the decoder has not yet said it stopped.
const ACCOUNT_QUESTIONS: usize = QUESTIONS_PER_REQUEST * REQUESTS_PER_ACCOUNT;

// No one account can keep more than half the questions every client shares.
const _: () = assert!(2 * ACCOUNT_QUESTIONS <= MAX_QUESTIONS);

/// Everything the front does to the world outside it, so the front itself is
/// host-testable.
pub trait Host {
    /// Fill `out` with unpredictable bytes.
    ///
    /// # Errors
    ///
    /// The source's typed refusal.
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Errno>;

    /// Send `payload` to `to` out of `interface`, from `protocol`'s socket of
    /// `to`'s family.
    ///
    /// # Errors
    ///
    /// The stack's refusal.
    fn transmit(
        &mut self,
        protocol: Protocol,
        interface: [u8; IF_NAME_LEN],
        to: SocketAddr,
        payload: &[u8],
    ) -> Result<(), Errno>;

    /// Open a stream connection to `to` over `interface`, its events arriving
    /// through [`Front::on_stream`].
    ///
    /// # Errors
    ///
    /// The stack's refusal.
    fn fetch_open(
        &mut self,
        interface: [u8; IF_NAME_LEN],
        to: SocketAddr,
    ) -> Result<SocketId, Errno>;

    /// Send `bytes` on an open fetch connection, returning how many the stack
    /// took; a [`SocketStreamEvent::Room`] follows a short send.
    ///
    /// # Errors
    ///
    /// The stack's refusal.
    fn fetch_send(&mut self, socket: SocketId, bytes: &[u8]) -> Result<usize, Errno>;

    /// Close a fetch connection.
    fn fetch_close(&mut self, socket: SocketId);

    /// Post `doorbell` to a client's delivery port.
    ///
    /// # Errors
    ///
    /// [`Errno::WouldBlock`] when the port has no room,
    /// [`Errno::LimitExceeded`] when this service's queued-bytes budget is
    /// spent, [`Errno::OutOfMemory`], or the kernel's other refusals.
    fn ring(&mut self, port: u64, doorbell: &[u8]) -> Result<(), Errno>;

    /// Be told when `peer` exits.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when it already has, or the kernel's refusal.
    fn watch(&mut self, peer: ProcId) -> Result<(), Errno>;

    /// Watch the socket `owner` serves `port` from in `family` — a listener
    /// for a stream type, a bound socket for a datagram one — its end arriving
    /// through [`Front::on_stream`] as a release.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when `owner` serves no such socket, or the stack's
    /// other refusals.
    fn watch_endpoint(
        &mut self,
        owner: ProcId,
        family: NetAddrFamily,
        port: u16,
        sock_type: SocketType,
    ) -> Result<WatchedEndpoint, Errno>;

    /// End a watch.
    fn unwatch(&mut self, watch: SocketId);

    /// Every interface's discovery posture and addresses, as the stack holds
    /// them.
    ///
    /// # Errors
    ///
    /// The stack's refusal.
    fn discovery_interfaces(&mut self) -> Result<Vec<NetInterfaceStateRecord>, Errno>;

    /// This computer's host name.
    ///
    /// # Errors
    ///
    /// The refusal of the query that reads it.
    fn hostname(&mut self) -> Result<Vec<u8>, Errno>;
}

/// A call in service on the discovery endpoint, as the kernel attests it.
pub trait Caller {
    /// Who made the call.
    fn origin(&self) -> &Origin;

    /// Whether the caller owns `port`, so its doorbell can only ring a
    /// mailbox it drains itself.
    fn owns_port(&self, port: u64) -> bool;
}

/// Why the front cannot go on at all.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fatal {
    /// The random source refused the keys a decoder needs: without them no
    /// decoder can be started, so the service stops rather than run one
    /// under predictable keys.
    Entropy(Errno),
}

/// Which link-local discovery protocol a socket speaks.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Protocol {
    /// Multicast DNS, on port 5353.
    MulticastDns,
    /// WS-Discovery, on port 3702.
    WsDiscovery,
}

impl Protocol {
    /// The group, and port, the protocol multicasts to over IPv6 or IPv4.
    fn group(self, v6: bool) -> SocketAddr {
        let (group, port) = match (self, v6) {
            (Self::MulticastDns, false) => (IpAddr::V4(GROUP_V4), PORT),
            (Self::MulticastDns, true) => (IpAddr::V6(GROUP_V6), PORT),
            (Self::WsDiscovery, false) => (IpAddr::V4(wsd::GROUP_V4), wsd::PORT),
            (Self::WsDiscovery, true) => (IpAddr::V6(wsd::GROUP_V6), wsd::PORT),
        };
        let (family, addr) = address_parts(group);
        SocketAddr { family, addr, port }
    }
}

/// The sockets the front listens on, by protocol and family.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Sockets {
    /// The multicast DNS IPv4 socket, joined to `224.0.0.251`.
    pub v4: Option<SocketId>,
    /// The multicast DNS IPv6 socket, joined to `ff02::fb`.
    pub v6: Option<SocketId>,
    /// The WS-Discovery IPv4 socket, joined to `239.255.255.250`.
    pub wsd_v4: Option<SocketId>,
    /// The WS-Discovery IPv6 socket, joined to `ff02::c`.
    pub wsd_v6: Option<SocketId>,
}

impl Sockets {
    /// Whether `socket` is one of the WS-Discovery sockets.
    fn is_wsd(&self, socket: SocketId) -> bool {
        Some(socket) == self.wsd_v4 || Some(socket) == self.wsd_v6
    }
}

/// Where the decoder's time stands.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Clock {
    /// The decoder has reported since the last tick, or has had none.
    Idle,
    /// A tick fell due while the decoder's queue had no room for it.
    Owed,
    /// A tick was queued and the decoder has not reported since.
    Sent,
}

/// What the current decoder was last told of a link.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Told {
    /// Nothing, or that it went down.
    Down,
    /// That it came up. `flapped` records that it has since gone down, so the
    /// decoder is told so even if it has come back.
    Up {
        /// It went down after the decoder was told it up.
        flapped: bool,
    },
}

/// One interface a socket's membership rides.
struct Link {
    name: [u8; IF_NAME_LEN],
    /// Whether each family's socket says it is up.
    v4: bool,
    v6: bool,
    /// Its posture as the stack last reported it, or `None` before it was
    /// read; off or unknown, it is down for discovery whatever its sockets
    /// say.
    posture: Option<DiscoveryPosture>,
    told: Told,
    /// Edges told the decoder it has not yet acknowledged.
    pending: u8,
    /// The host record the decoder was last told for it.
    host: Option<HostTold>,
    /// The last host frame sent for it, which the decoder's reports on the
    /// record name.
    host_claim: u64,
    /// The label the decoder said the record stands under for `host_claim`,
    /// when it has.
    claimed: Option<HostLabel>,
    /// Peers claimed every name the host record moved to: nothing is
    /// announced here until the host name, the addresses or the posture
    /// change, or the link starts over.
    host_conflicted: bool,
    group: TokenBucket,
    wsd_group: TokenBucket,
    /// The fetches its engine has asked for, no more than an honest engine
    /// may: each keeps its slot until its outcome is in the decoder's queue,
    /// so an outcome never needs memory it might not get.
    fetches: ArrayVec<Fetch, MAX_FETCHES>,
}

impl Link {
    /// A socket says it is up.
    fn present(&self) -> bool {
        self.v4 || self.v6
    }

    /// It is up for discovery.
    fn up(&self) -> bool {
        self.present()
            && self
                .posture
                .is_some_and(|posture| posture != DiscoveryPosture::Off)
    }

    fn told_up(&self) -> bool {
        matches!(self.told, Told::Up { .. })
    }

    /// The decoder runs an engine for it and has said everything it had to
    /// say about the one before.
    fn settled(&self) -> bool {
        self.told_up() && self.pending == 0
    }

    /// Close every fetch its engine made, which the decoder has been told is
    /// gone with its link.
    fn drop_fetches<H: Host>(&mut self, host: &mut H) {
        for fetch in &mut self.fetches {
            fetch.land(host, None);
        }
        self.fetches.clear();
    }
}

/// A peer the front relayed from recently, which may be answered directly.
#[derive(Copy, Clone, Debug)]
struct Asker {
    interface: [u8; IF_NAME_LEN],
    addr: IpAddr,
    port: u16,
    credits: u8,
    until: u64,
}

/// A WS-Discovery sender relayed from recently, to which a fetch may go.
#[derive(Copy, Clone, Debug)]
struct WsdSender {
    interface: [u8; IF_NAME_LEN],
    addr: IpAddr,
    until: u64,
}

/// One metadata fetch the decoder asked for.
struct Fetch {
    fetch: u32,
    flight: Flight,
}

enum Flight {
    /// Its connection is opening, or carrying the request and the response.
    Flying {
        socket: SocketId,
        request: Vec<u8>,
        /// How much of `request` the stack has taken, once connected.
        sent: Option<usize>,
        response: Vec<u8>,
        deadline: u64,
    },
    /// Done, waiting for room in the decoder's queue: the whole response, or
    /// `None` for a fetch that failed.
    Landed(Option<Vec<u8>>),
}

impl Fetch {
    fn socket(&self) -> Option<SocketId> {
        match self.flight {
            Flight::Flying { socket, .. } => Some(socket),
            Flight::Landed(_) => None,
        }
    }

    /// When it fails, unless it lands first.
    fn deadline(&self) -> Option<u64> {
        match self.flight {
            Flight::Flying { deadline, .. } => Some(deadline),
            Flight::Landed(_) => None,
        }
    }

    /// End it with `response`, closing its connection.
    fn land<H: Host>(&mut self, host: &mut H, response: Option<Vec<u8>>) {
        if let Flight::Flying { socket, .. } = self.flight {
            host.fetch_close(socket);
        }
        self.flight = Flight::Landed(response);
    }

    /// Send what the stack will take of the request, once connected.
    fn send<H: Host>(&mut self, host: &mut H) {
        let Flight::Flying {
            socket,
            request,
            sent: Some(sent),
            ..
        } = &mut self.flight
        else {
            return;
        };
        let Some(rest) = request.get(*sent..).filter(|rest| !rest.is_empty()) else {
            return;
        };
        match host.fetch_send(*socket, rest) {
            Ok(taken) => *sent += taken.min(rest.len()),
            Err(_) => self.land(host, None),
        }
    }

    /// Take bytes of the response, failing the fetch once they pass the
    /// bound.
    fn receive<H: Host>(&mut self, host: &mut H, payload: &[u8]) {
        let Flight::Flying { response, .. } = &mut self.flight else {
            return;
        };
        if response.len() + payload.len() <= MAX_METADATA
            && response.try_reserve(payload.len()).is_ok()
        {
            response.extend_from_slice(payload);
        } else {
            self.land(host, None);
        }
    }

    /// Take the connection's end: the response is whole only when the target
    /// closed it in order after taking the whole request.
    fn closed<H: Host>(&mut self, host: &mut H, reason: StreamCloseReason) {
        let Flight::Flying {
            request,
            sent,
            response,
            ..
        } = &mut self.flight
        else {
            return;
        };
        let whole = reason == StreamCloseReason::PeerClosed && *sent == Some(request.len());
        let response = whole.then(|| core::mem::take(response));
        self.land(host, response);
    }
}

/// An acknowledgement the decoder owes. It carries out frames in the order
/// they were sent and answers each as it does, so it owes them in order too.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Owed {
    Linked {
        interface: [u8; IF_NAME_LEN],
        up: bool,
    },
    Stopped(u32),
    Replayed {
        question: u32,
        token: u32,
    },
}

/// The front's state.
pub struct Front<L: SessionLauncher, S: Sink + Clone, H: Host> {
    decoder: SupervisedSession<L, S>,
    sink: S,
    host: H,
    sockets: Sockets,
    grants: Grants,
    admission: PeerBudgets<IpAddr, RELAY_TRACKED_SOURCES>,
    wsd_admission: PeerBudgets<IpAddr, WSD_TRACKED_SOURCES>,
    wsd_senders: ArrayVec<WsdSender, WSD_SENDERS>,
    /// What each account's requests may cost the decoder in fresh questions.
    fresh: PeerBudgets<u32, BUDGETED_ACCOUNTS>,
    /// What each account's requests may cost the decoder in replays.
    replays: PeerBudgets<u32, BUDGETED_ACCOUNTS>,
    /// The relay's encoding buffer, holding at most one datagram frame.
    frame: Vec<u8>,
    /// Where one frame from the decoder is read into.
    inbound: Vec<u8>,
    /// The length of a frame in `frame` the decoder's queue had no room for.
    held: Option<usize>,
    /// The instant the current decoder last reported needing time.
    deadline: Option<u64>,
    clock: Clock,
    last_tick: u64,
    links: Vec<Link>,
    questions: Questions,
    sessions: Sessions,
    askers: ArrayVec<Asker, ASKERS>,
    /// What the decoder owes, oldest first, with when each was sent.
    owed: VecDeque<(Owed, u64)>,
    /// Flush passes made, so each request is told once per pass.
    flush_pass: u64,
    /// What clients publish.
    publications: Publications,
    /// What each account's publications may cost.
    publishing: PeerBudgets<u32, BUDGETED_ACCOUNTS>,
    /// This computer's host label, when its host name is one.
    hostname: Option<HostLabel>,
    /// Each interface as the stack last reported it.
    interfaces: Vec<InterfaceView>,
    /// The last reading of the interfaces failed: when they are read again,
    /// and how long the wait was. Nothing is announced until one succeeds.
    interfaces_retry: Option<(u64, u64)>,
    /// A publication had no room to record what it was asked as, so was not
    /// asked: when a sync asks it again, if none has by then.
    publish_retry: Option<u64>,
    /// The claim the next host or publish frame is sent under: never reused,
    /// so a report on an older one is known for what it is.
    next_claim: u64,
    /// A retirement under way: when it stops waiting, and whether the decoder
    /// has been asked.
    retiring: Option<(u64, bool)>,
    /// The decoder has withdrawn everything a retirement asked it to.
    retired: bool,
}

impl<L: SessionLauncher, S: Sink + Clone, H: Host> Front<L, S, H> {
    /// A front whose decoders `launcher` starts, logging to `sink`, keying
    /// each decoder through `host`, learning its links through `sockets`, and
    /// admitting browses against `grants`. The first decoder is due at once.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when a buffer cannot be committed, and the
    /// random source's refusal of the key answers are fingerprinted under.
    pub fn new(
        launcher: L,
        sink: S,
        mut host: H,
        sockets: Sockets,
        grants: Grants,
    ) -> Result<Self, Errno> {
        let bounds =
            SessionBounds::new(OUTBOUND_QUEUE, INBOUND_QUEUE).map_err(|_| Errno::OutOfRange)?;
        let frame = fallible::filled(MAX_TO_DECODER, 0u8).ok_or(Errno::OutOfMemory)?;
        let inbound = fallible::filled(MAX_FROM_DECODER, 0u8).ok_or(Errno::OutOfMemory)?;
        let mut key = Wiped::<{ HashSeed::LEN }>::new();
        host.fill_random(&mut key[..])?;
        Ok(Self {
            decoder: SupervisedSession::new(launcher, bounds, sink.clone()),
            sink,
            host,
            sockets,
            grants,
            admission: PeerBudgets::new(
                RELAY_SOURCE_BURST,
                RELAY_SOURCE_RATE,
                RELAY_SHARED_BURST,
                RELAY_SHARED_RATE,
            ),
            wsd_admission: PeerBudgets::new(
                WSD_SOURCE_BURST,
                WSD_SOURCE_RATE,
                WSD_SHARED_BURST,
                WSD_SHARED_RATE,
            ),
            wsd_senders: ArrayVec::new(),
            fresh: PeerBudgets::new(
                FRESH_ACCOUNT_BURST,
                FRESH_ACCOUNT_RATE,
                FRESH_SHARED_BURST,
                FRESH_SHARED_RATE,
            ),
            replays: PeerBudgets::new(
                REPLAY_ACCOUNT_BURST,
                REPLAY_ACCOUNT_RATE,
                REPLAY_SHARED_BURST,
                REPLAY_SHARED_RATE,
            ),
            frame,
            inbound,
            held: None,
            deadline: None,
            clock: Clock::Idle,
            last_tick: 0,
            links: Vec::new(),
            questions: Questions::new(HashSeed::from_bytes(*key)),
            sessions: Sessions::default(),
            askers: ArrayVec::new(),
            owed: VecDeque::new(),
            flush_pass: 0,
            publications: Publications::default(),
            publishing: PeerBudgets::new(
                PUBLISH_ACCOUNT_BURST,
                PUBLISH_ACCOUNT_RATE,
                PUBLISH_SHARED_BURST,
                PUBLISH_SHARED_RATE,
            ),
            hostname: None,
            interfaces: Vec::new(),
            interfaces_retry: None,
            publish_retry: None,
            next_claim: 1,
            retiring: None,
            retired: false,
        })
    }

    /// The instant the owner must wake by, or `None` when only a delivery, a
    /// call, or the decoder can wake it. After [`Self::on_wake`] it is always
    /// later than the instant that call was given, so the owner never spins.
    #[must_use]
    pub fn wake_at(&self) -> Option<u64> {
        let tick = self
            .deadline
            .filter(|_| self.may_tick())
            .map(|at| at.max(self.last_tick.saturating_add(MIN_TICK_INTERVAL_NS)));
        let overdue = self
            .owed
            .front()
            .filter(|_| self.decoder.is_live())
            .map(|&(_, sent)| sent.saturating_add(ACK_DEADLINE_NS));
        let fetch = self
            .links
            .iter()
            .flat_map(|link| link.fetches.iter())
            .filter_map(Fetch::deadline)
            .min();
        let retire = self
            .retiring
            .filter(|_| !self.retired)
            .map(|(until, _)| until);
        [
            self.decoder.restart_deadline(),
            tick,
            overdue,
            fetch,
            self.sessions.retry_at(),
            retire,
            self.interfaces_retry.map(|(at, _)| at),
            self.publish_retry,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Do whatever `now` has reached: start and key a decoder that is due,
    /// give a live one the tick its deadline asks for, ask again for a
    /// publication that had no room to be recorded, offer again the doorbells
    /// the kernel had no memory for once their pause has run, and record the
    /// doorbells given up on.
    ///
    /// # Errors
    ///
    /// [`Fatal`] when the keys a due decoder needs cannot be drawn.
    pub fn on_wake(&mut self, now: u64) -> Result<(), Fatal> {
        if self
            .owed
            .front()
            .is_some_and(|&(_, sent)| now >= sent.saturating_add(ACK_DEADLINE_NS))
        {
            self.decoder
                .condemn(now, "the decoder withheld an acknowledgement");
            self.forget_decoder();
        }
        let mut expired = false;
        for link in &mut self.links {
            for fetch in &mut link.fetches {
                if fetch.deadline().is_some_and(|deadline| now >= deadline) {
                    fetch.land(&mut self.host, None);
                    expired = true;
                }
            }
        }
        if self.decoder.restart_deadline().is_some_and(|at| now >= at) {
            self.start(now)?;
        }
        let due = self.deadline.is_some_and(|at| {
            now >= at && now >= self.last_tick.saturating_add(MIN_TICK_INTERVAL_NS)
        });
        if due && self.may_tick() {
            self.tick(now);
        }
        let publish_due = self.publish_retry.is_some_and(|at| now >= at);
        if publish_due {
            self.publish_retry = None;
        }
        if expired || publish_due {
            self.sync(now);
        }
        if self.interfaces_retry.is_some_and(|(at, _)| now >= at) {
            self.on_interfaces(now);
        }
        let Self { sessions, host, .. } = self;
        sessions.retry_starved(now, &mut |port, session| {
            host.ring(port, &encode_doorbell(session))
        });
        self.report_lost_doorbells();
        Ok(())
    }

    /// Whether the owner should drain the delivery port: a decoder is live
    /// and nothing is waiting for room in its queue. A link event waits in
    /// the stack, which redelivers it when the port drains, never drops it.
    #[must_use]
    pub fn wants_deliveries(&self) -> bool {
        self.decoder.is_live() && self.held.is_none()
    }

    /// Take one delivery from the stack at `now`.
    pub fn on_delivery(&mut self, now: u64, delivery: &SocketDelivery<'_>) {
        match delivery {
            SocketDelivery::Datagram(datagram) => self.relay(now, datagram),
            SocketDelivery::Link(event) => {
                self.on_link(event);
                self.sync(now);
            }
        }
    }

    /// Relay `datagram` to the decoder when the stack found its sender
    /// on-link, the decoder runs an engine for its interface, and its sender
    /// is within its protocol's relay budget.
    fn relay(&mut self, now: u64, datagram: &SocketDatagram<'_>) {
        if !datagram.source_on_link || !self.wants_deliveries() {
            return;
        }
        let interface = datagram.interface;
        if !self
            .links
            .iter()
            .any(|link| link.name == interface && link.told_up())
        {
            return;
        }
        let at = Duration64::from_nanos(now);
        let source = ip_from_parts(datagram.source.family, datagram.source.addr);
        let relayed = if self.sockets.is_wsd(datagram.socket) {
            if !self.wsd_admission.allow(at, source) {
                return;
            }
            self.note_wsd_sender(now, interface, source);
            ToDecoder::Wsd(ToWsd::Datagram {
                now,
                interface,
                source,
                payload: datagram.payload,
            })
        } else {
            if !self.admission.allow(at, source) {
                return;
            }
            self.note_asker(now, interface, source, datagram.source.port);
            ToDecoder::Datagram {
                now,
                interface,
                source,
                port: datagram.source.port,
                to_group: datagram.to_group,
                payload: datagram.payload,
            }
        };
        if let Some(len) = relayed.encode(&mut self.frame) {
            self.queue(len);
        }
    }

    /// Panic unless the question and session tables are each consistent,
    /// and nothing is owed by a decoder that is not live: the oracle the
    /// fuzz harness holds the front to.
    #[cfg(any(test, feature = "test-support"))]
    pub fn assert_consistent(&self) {
        self.questions.assert_consistent();
        self.sessions.assert_consistent();
        assert!(self.owed.is_empty() || self.decoder.is_live());
    }

    /// Panic unless the front holds nothing a client asked for, and its
    /// decoder owes no acknowledgement: the leak oracle once every client has
    /// gone, the decoder has said everything, and the owner synced its watches.
    #[cfg(any(test, feature = "test-support"))]
    pub fn assert_idle(&self) {
        self.assert_consistent();
        self.questions.assert_idle();
        self.sessions.assert_idle();
        assert!(self.owed.is_empty(), "an acknowledgement owed for nothing");
        assert!(
            self.publications.is_empty(),
            "a publication held for nobody"
        );
    }

    /// Answer one call on the discovery endpoint from `caller`, writing the
    /// reply into `reply` and returning its length.
    pub fn serve(
        &mut self,
        now: u64,
        caller: &dyn Caller,
        request: &[u8],
        reply: &mut [u8],
    ) -> usize {
        let result = match DiscoveryRequest::decode(request) {
            Ok(request) => self.dispatch(now, caller, &request, reply),
            Err(err) => Err(err),
        };
        self.sync(now);
        match result {
            Ok(len) => len,
            Err(err) => {
                let status = encode_status_reply(Err(err));
                let len = status.len().min(reply.len());
                reply[..len].copy_from_slice(&status[..len]);
                len
            }
        }
    }

    /// `peer` has exited: its sessions end, the questions only it asked stop
    /// being asked, and its publications are withdrawn.
    pub fn on_peer_exit(&mut self, now: u64, peer: ProcId) {
        while let Some(session) = self.sessions.close_any(peer) {
            self.unsubscribe_all(&session);
            self.end_publications_of(&session, "its owner exited");
        }
        self.sync(now);
    }

    /// The stack's interfaces moved: read each one's posture and addresses
    /// again, and bring every link's announcements in line. A reading that
    /// fails announces nothing anywhere until one succeeds, retried after a
    /// wait that doubles with each failure.
    pub fn on_interfaces(&mut self, now: u64) {
        let Some(views) = self.read_interfaces() else {
            let wait = self
                .interfaces_retry
                .map_or(INTERFACES_RETRY_NS, |(_, wait)| {
                    wait.saturating_mul(2).min(INTERFACES_RETRY_MAX_NS)
                });
            self.interfaces_retry = Some((now.saturating_add(wait), wait));
            self.sync(now);
            return;
        };
        self.interfaces_retry = None;
        // An address set or posture that moved is a new host record to claim,
        // so a name given up on the old one may be tried again.
        for link in &mut self.links {
            let old = self.interfaces.iter().find(|view| view.name == link.name);
            let new = views.iter().find(|view| view.name == link.name);
            let shape =
                |view: Option<&InterfaceView>| view.map(|view| (view.advertised, view.posture));
            if shape(old) != shape(new) {
                link.host_conflicted = false;
            }
            link.posture = new.map(|view| view.posture);
        }
        self.interfaces = views;
        self.sync(now);
    }

    /// Each interface as the stack reports it now, or `None` when it cannot
    /// be read whole.
    fn read_interfaces(&mut self) -> Option<Vec<InterfaceView>> {
        let records = self.host.discovery_interfaces().ok()?;
        let mut views = Vec::new();
        views.try_reserve(records.len()).ok()?;
        views.extend(records.iter().map(InterfaceView::of));
        Some(views)
    }

    /// The machine's configuration moved: read the host name again, and
    /// announce this computer under it.
    pub fn on_configuration(&mut self, now: u64) {
        let Ok(name) = self.host.hostname() else {
            return;
        };
        let label = HostLabel::of(&name);
        if label != self.hostname {
            self.hostname = label;
            for link in &mut self.links {
                link.host_conflicted = false;
            }
        }
        self.sync(now);
    }

    /// Withdraw everything announced, the service stopping: the decoder sends
    /// every goodbye and says so, and [`Self::retired`] reports when the
    /// owner may exit.
    pub fn retire(&mut self, now: u64) {
        if self.retiring.is_some() {
            return;
        }
        self.retiring = Some((now.saturating_add(RETIRE_LIMIT_NS), false));
        while let Some(index) = self.publications.first_live() {
            let Some(publication) = self.publications.get(index) else {
                break;
            };
            let (session, owner, request) =
                (publication.session, publication.owner, publication.request);
            let _ = self.sessions.remove_request(session, owner, request);
            self.end_publication(index, "the service stopping");
        }
        self.sync(now);
    }

    /// Whether a retirement has finished: every goodbye sent, no decoder left
    /// to send them, or the wait over.
    #[must_use]
    pub fn retired(&self, now: u64) -> bool {
        self.retiring
            .is_some_and(|(until, _)| self.retired || !self.decoder.is_live() || now >= until)
    }

    /// Bring the owner's watches on client ports in line with the doorbells
    /// owed there, which it retries through [`Self::retry_rings`] once a
    /// watched port has room; as [`Sessions::sync_rooms`].
    pub fn sync_room_watches(
        &mut self,
        watch: &mut dyn FnMut(u64) -> bool,
        unwatch: &mut dyn FnMut(u64),
    ) {
        self.sessions.sync_rooms(watch, unwatch);
    }

    /// Post every doorbell owed for room: the room wake's work.
    pub fn retry_rings(&mut self) {
        let Self { sessions, host, .. } = self;
        sessions.retry_owed(&mut |port, session| host.ring(port, &encode_doorbell(session)));
    }

    /// Record how many doorbells client ports refused for good, once the
    /// count has doubled since it was last recorded.
    fn report_lost_doorbells(&mut self) {
        let Some(total) = self.sessions.lost_to_report() else {
            return;
        };
        tairix_log::log(
            &self.sink,
            &Event {
                level: Level::Warn,
                id: DOORBELLS_LOST,
                message: "discoveryd: doorbells client ports refused for good were given up on",
                fields: &[Field {
                    key: "total",
                    value: FieldValue::UnsignedInt(total),
                }],
            },
        );
    }

    /// The decoder's write end has room. The held datagram goes first — it
    /// was decided before anything waiting behind it.
    pub fn on_decoder_writable(&mut self, now: u64) {
        if self.decoder.on_writable(now).is_err() {
            self.forget_decoder();
            return;
        }
        if let Some(len) = self.held.take() {
            self.queue(len);
        }
        if self.clock == Clock::Owed {
            self.tick(now);
        }
        self.sync(now);
    }

    /// The decoder's read end has bytes, or has closed.
    pub fn on_decoder_readable(&mut self, now: u64) {
        if self.decoder.on_readable(now).is_err() {
            self.forget_decoder();
            return;
        }
        let mut inbound = core::mem::take(&mut self.inbound);
        loop {
            let taken = self.decoder.recv(now, |frame| {
                let slot = inbound.get_mut(..frame.len())?;
                slot.copy_from_slice(frame);
                Some(frame.len())
            });
            let len = match taken {
                Ok(Some(Some(len))) => len,
                Ok(Some(None)) => {
                    self.decoder
                        .condemn(now, "the decoder sent a frame longer than any it sends");
                    self.forget_decoder();
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    self.forget_decoder();
                    break;
                }
            };
            let believed = match FromDecoder::decode(&inbound[..len]) {
                Ok(frame) => self.on_frame(now, frame),
                Err(_) => false,
            };
            if !believed {
                self.decoder
                    .condemn(now, "the decoder sent a frame no decoder sends");
                self.forget_decoder();
                break;
            }
        }
        self.inbound = inbound;
        self.sync(now);
    }

    /// The live decoder's descriptors, for the owner's wait-set.
    #[must_use]
    pub fn descriptors(&self) -> Option<SessionDescriptors> {
        self.decoder.descriptors()
    }

    /// Whether the owner should arm read readiness on the decoder.
    #[must_use]
    pub fn wants_read(&self) -> bool {
        self.decoder.wants_read()
    }

    /// Whether the owner should arm write-room readiness on the decoder.
    #[must_use]
    pub fn wants_write(&self) -> bool {
        self.decoder.wants_write()
    }

    /// Whether a tick may fall due: a decoder is live to take it, and no tick
    /// is owed or awaiting the decoder's report.
    fn may_tick(&self) -> bool {
        self.decoder.is_live() && self.clock == Clock::Idle
    }

    /// Draw a fresh decoder's keys, start it, and hand them to it; it is told
    /// its links and asked its questions as its queue takes them.
    ///
    /// The keys are drawn before the start, so a decoder is never left
    /// running without them.
    fn start(&mut self, now: u64) -> Result<(), Fatal> {
        let mut cache_key = Wiped::<CACHE_KEY_LEN>::new();
        let mut rng_key = Wiped::<RNG_KEY_LEN>::new();
        self.host
            .fill_random(&mut cache_key[..])
            .map_err(Fatal::Entropy)?;
        self.host
            .fill_random(&mut rng_key[..])
            .map_err(Fatal::Entropy)?;
        let Some(generation) = self.decoder.start(now) else {
            return Ok(());
        };
        self.forget_decoder();
        let mut frame = Wiped::<CONFIGURE_LEN>::new();
        let configure = ToDecoder::Configure {
            cache_key: &cache_key,
            rng_key: &rng_key,
        };
        // A fresh worker's queue is empty, and a configuration always fits
        // one; a worker that failed already is paced like any other.
        if let Some(len) = configure.encode(&mut frame[..]) {
            let _ = self.decoder.send(&frame[..len]);
        }
        tairix_log::log(
            &self.sink,
            &Event {
                level: Level::Info,
                id: DECODER_STARTED,
                message: "discoveryd: decoder started",
                fields: &[Field {
                    key: "generation",
                    value: FieldValue::UnsignedInt(generation),
                }],
            },
        );
        self.sync(now);
        Ok(())
    }

    /// Pass the decoder time.
    fn tick(&mut self, now: u64) {
        let mut frame = [0u8; TICK_LEN];
        let Some(len) = (ToDecoder::Tick { now }).encode(&mut frame) else {
            return;
        };
        match self.decoder.send(&frame[..len]) {
            Ok(()) => {
                self.clock = Clock::Sent;
                self.last_tick = now;
            }
            Err(SessionError::WorkerFailed) => self.forget_decoder(),
            // Every refusal but a failed worker is the queue lacking room: a
            // tick always fits an empty one.
            Err(_) => self.clock = Clock::Owed,
        }
    }

    /// Queue the relay frame of `len` bytes, holding it if the queue has no
    /// room.
    fn queue(&mut self, len: usize) {
        match self.decoder.send(&self.frame[..len]) {
            Err(SessionError::OutboundFull) => self.held = Some(len),
            Err(SessionError::WorkerFailed) => self.forget_decoder(),
            // Every relay frame fits the queue, so nothing else can refuse
            // one; if it did, the datagram is dropped.
            Ok(()) | Err(_) => {}
        }
    }

    /// Record a sender relayed from on `interface` as one that may be answered
    /// directly for a while. When the table is full the entry nearest its
    /// end makes way.
    fn note_asker(&mut self, now: u64, interface: [u8; IF_NAME_LEN], addr: IpAddr, port: u16) {
        let until = now.saturating_add(ASKER_WINDOW_NS);
        if let Some(asker) = self
            .askers
            .iter_mut()
            .find(|asker| asker.interface == interface && asker.addr == addr && asker.port == port)
        {
            asker.credits = asker.credits.saturating_add(1).min(ASKER_CREDITS);
            asker.until = until;
            return;
        }
        let asker = Asker {
            interface,
            addr,
            port,
            credits: 1,
            until,
        };
        if let Err(full) = self.askers.try_push(asker) {
            if let Some(oldest) = self.askers.iter_mut().min_by_key(|asker| asker.until) {
                *oldest = full.into_value();
            }
        }
    }

    /// Record a WS-Discovery sender relayed from on `interface` as a place a
    /// fetch may go for a while. When the table is full the entry nearest its
    /// end makes way.
    fn note_wsd_sender(&mut self, now: u64, interface: [u8; IF_NAME_LEN], addr: IpAddr) {
        let until = now.saturating_add(WSD_SENDER_WINDOW_NS);
        if let Some(sender) = self
            .wsd_senders
            .iter_mut()
            .find(|sender| sender.interface == interface && sender.addr == addr)
        {
            sender.until = until;
            return;
        }
        let sender = WsdSender {
            interface,
            addr,
            until,
        };
        if let Err(full) = self.wsd_senders.try_push(sender) {
            if let Some(oldest) = self
                .wsd_senders
                .iter_mut()
                .min_by_key(|sender| sender.until)
            {
                *oldest = full.into_value();
            }
        }
    }

    /// Take one event on a fetch connection, or on a publication's watch, at
    /// `now`.
    pub fn on_stream(&mut self, now: u64, event: &SocketStreamEvent<'_>) {
        let (SocketStreamEvent::Connected { socket }
        | SocketStreamEvent::Data { socket, .. }
        | SocketStreamEvent::Closed { socket, .. }
        | SocketStreamEvent::Room { socket }
        | SocketStreamEvent::Accepted { socket }) = *event
        else {
            if let SocketStreamEvent::Released { socket } = *event {
                self.on_released(now, socket);
            }
            return;
        };
        let Some(fetch) = self
            .links
            .iter_mut()
            .flat_map(|link| link.fetches.iter_mut())
            .find(|fetch| fetch.socket() == Some(socket))
        else {
            return;
        };
        let host = &mut self.host;
        match *event {
            SocketStreamEvent::Connected { .. } => {
                if let Flight::Flying { sent, .. } = &mut fetch.flight {
                    *sent = Some(0);
                }
                fetch.send(host);
            }
            SocketStreamEvent::Room { .. } => fetch.send(host),
            SocketStreamEvent::Data { payload, .. } => fetch.receive(host, payload),
            SocketStreamEvent::Closed { reason, .. } => fetch.closed(host, reason),
            SocketStreamEvent::Accepted { .. } | SocketStreamEvent::Released { .. } => {
                fetch.land(host, None);
            }
        }
        self.sync(now);
    }

    /// A socket the watch `watch` watched has ended. Each publication using
    /// it is announced on whatever links its other socket still reaches, or,
    /// with none left, withdrawn everywhere and its request told it is gone.
    fn on_released(&mut self, now: u64, watch: SocketId) {
        if !self.publications.forget_watch(watch) {
            return;
        }
        self.host.unwatch(watch);
        while let Some(index) = self.publications.by_watch(watch) {
            let Some(publication) = self.publications.get_mut(index) else {
                break;
            };
            publication.serving.retain(|socket| socket.watch != watch);
            if !publication.serving.is_empty() {
                continue;
            }
            let (session, request, owner) =
                (publication.session, publication.request, publication.owner);
            self.end_publication(index, "the socket serving its port closed");
            // Queued while the request stands; one its client has no room for
            // is told lost instead, and the request stands for it to stop.
            let queued = self
                .sessions
                .queue(session, request, &Entry::Released { request });
            ring(&mut self.sessions, &mut self.host, session, queued.ring);
            if queued.taking {
                let _ = self.sessions.remove_request(session, owner, request);
            }
        }
        self.sync(now);
    }

    /// Hand the decoder every fetch outcome its queue has room for. A
    /// response that cannot be framed is reported as a failure, so no fetch
    /// goes unanswered.
    fn deliver_landed(&mut self, now: u64) {
        for at in 0..self.links.len() {
            let mut slot = 0;
            while let Some(fetch) = self.links[at].fetches.get(slot) {
                let Flight::Landed(response) = &fetch.flight else {
                    slot += 1;
                    continue;
                };
                let (interface, id) = (self.links[at].name, fetch.fetch);
                let fetched = response.as_deref().and_then(|response| {
                    ToDecoder::Wsd(ToWsd::Fetched {
                        now,
                        interface,
                        fetch: id,
                        response,
                    })
                    .encode(&mut self.frame)
                });
                let Some(len) = fetched.or_else(|| {
                    ToDecoder::Wsd(ToWsd::FetchFailed {
                        now,
                        interface,
                        fetch: id,
                    })
                    .encode(&mut self.frame)
                }) else {
                    return;
                };
                match self.decoder.send(&self.frame[..len]) {
                    Ok(()) => {
                        self.links[at].fetches.remove(slot);
                    }
                    Err(SessionError::WorkerFailed) => {
                        self.forget_decoder();
                        return;
                    }
                    Err(_) => return,
                }
            }
        }
    }

    /// Make the fetch the decoder asked for, reporting whether an honest
    /// decoder could have asked it. One the front will not make — to an
    /// address that has not sent from the link lately, past the fetches the
    /// front makes at once, or one whose connection cannot be opened — is
    /// told back as failed; one past what the engine may have in flight, or
    /// reusing an id it has in flight, is a lie.
    fn fetch(&mut self, now: u64, request: &FetchRequest<'_>) -> bool {
        let interface = request.interface;
        let flying = self
            .links
            .iter()
            .flat_map(|link| link.fetches.iter())
            .filter(|fetch| fetch.socket().is_some())
            .count();
        let heard = self.wsd_senders.iter().any(|sender| {
            sender.interface == interface && sender.addr == request.addr && sender.until >= now
        });
        let Self { links, host, .. } = self;
        let Some(link) = links.iter_mut().find(|link| link.name == interface) else {
            return true;
        };
        // Asked by an engine the decoder has since been told is gone.
        if !link.settled() {
            return true;
        }
        if link.fetches.is_full() || link.fetches.iter().any(|f| f.fetch == request.fetch) {
            return false;
        }
        let flight = (heard && flying < FETCHES)
            .then(|| open_fetch(host, now, request))
            .flatten()
            .unwrap_or(Flight::Landed(None));
        let fetch = Fetch {
            fetch: request.fetch,
            flight,
        };
        if let Err(refused) = link.fetches.try_push(fetch) {
            refused.into_value().land(host, None);
            return false;
        }
        true
    }

    /// Apply one link event from a multicast DNS socket. The WS-Discovery
    /// sockets' events are not needed: they join the same interfaces, and
    /// their sends need no membership.
    fn on_link(&mut self, event: &SocketLinkEvent) {
        let v4 = Some(event.socket) == self.sockets.v4;
        if !v4 && Some(event.socket) != self.sockets.v6 {
            return;
        }
        let at = if let Some(at) = self
            .links
            .iter()
            .position(|link| link.name == event.interface)
        {
            at
        } else {
            if !event.up || self.links.try_reserve(1).is_err() {
                return;
            }
            let view = self
                .interfaces
                .iter()
                .find(|view| view.name == event.interface);
            self.links.push(Link {
                name: event.interface,
                v4: false,
                v6: false,
                posture: view.map(|view| view.posture),
                told: Told::Down,
                pending: 0,
                host: None,
                host_conflicted: false,
                host_claim: 0,
                claimed: None,
                group: TokenBucket::new(GROUP_BURST, GROUP_RATE),
                wsd_group: TokenBucket::new(WSD_BURST, WSD_RATE),
                fetches: ArrayVec::new(),
            });
            self.links.len() - 1
        };
        let link = &mut self.links[at];
        let was_up = link.up();
        if v4 {
            link.v4 = event.up;
        } else {
            link.v6 = event.up;
        }
        if was_up && !link.up() && link.told_up() {
            link.told = Told::Up { flapped: true };
        }
    }

    /// Tell the decoder whatever it has not been told — each link's edge,
    /// each question stopped, asked, or owed a replay — in that order, until
    /// its queue is full. Nothing is sent while a datagram waits for room,
    /// so the decoder never meets a frame about a link out of order.
    fn sync(&mut self, now: u64) {
        if !self.decoder.is_live() || self.held.is_some() {
            return;
        }
        for at in 0..self.links.len() {
            let link = &self.links[at];
            let down = match link.told {
                Told::Up { flapped } => flapped || !link.up(),
                Told::Down => false,
            };
            let up = link.told == Told::Down && link.up();
            if !(down || up) {
                continue;
            }
            let interface = link.name;
            let edge = if up {
                Edge::Up(Budgets {
                    group: link.group.level(),
                    wsd: link.wsd_group.level(),
                })
            } else {
                Edge::Down
            };
            if !self.send_owed(
                now,
                &ToDecoder::Link {
                    now,
                    interface,
                    edge,
                },
                Owed::Linked { interface, up },
            ) {
                return;
            }
            let link = &mut self.links[at];
            link.pending = link.pending.saturating_add(1);
            if down {
                link.told = Told::Down;
                link.drop_fetches(&mut self.host);
                self.forget_announcements(at);
                self.flush_pass += 1;
                let Self {
                    questions,
                    sessions,
                    host,
                    flush_pass,
                    ..
                } = self;
                questions.flush_link(interface, &mut |session, request| {
                    flush_request(sessions, host, session, request, interface, *flush_pass);
                });
            } else {
                link.told = Told::Up { flapped: false };
            }
        }
        // A link whose socket no longer reports it, and which the decoder is
        // done with, is forgotten.
        self.links
            .retain(|link| link.present() || link.told_up() || link.pending > 0);
        while let Some(question) = self.questions.next_stop() {
            if !self.send_owed(now, &ToDecoder::Stop { question }, Owed::Stopped(question)) {
                return;
            }
            self.questions.stopped(question);
        }
        while let Some((question, form, name)) = self.questions.next_ask() {
            if !self.send_control(&ToDecoder::Ask {
                now,
                question,
                form,
                name: name.as_wire(),
            }) {
                return;
            }
            self.questions.asked(question);
        }
        while let Some((question, token)) = self.questions.next_replay() {
            if !self.send_owed(
                now,
                &ToDecoder::Replay { question, token },
                Owed::Replayed { question, token },
            ) {
                return;
            }
            self.questions.replay_sent(question, token);
        }
        if !self.sync_announcements(now) {
            return;
        }
        self.deliver_landed(now);
    }

    /// Tell the decoder what each settled link should announce: first every
    /// withdrawal it is owed, then, link by link, the publications that
    /// should go, the host record, and the publications that should come —
    /// in that order, so no instance ever names a host record the decoder is
    /// not holding. A retirement, once asked for, goes last. `false` when the
    /// decoder's queue filled.
    fn sync_announcements(&mut self, now: u64) -> bool {
        while let Some((interface, publication)) = self.publications.next_owed() {
            if !self.send_control(&ToDecoder::Withdraw {
                now,
                interface,
                publication,
            }) {
                return false;
            }
            self.publications.owed_sent();
        }
        if self.retiring.is_none() {
            for at in 0..self.links.len() {
                if self.links[at].settled() && !self.sync_link(now, at) {
                    return false;
                }
            }
        }
        if let Some((until, false)) = self.retiring {
            if !self.send_control(&ToDecoder::Retire { now }) {
                return false;
            }
            self.retiring = Some((until, true));
        }
        true
    }

    /// [`Self::sync_announcements`] for the link at `at`.
    fn sync_link(&mut self, now: u64, at: usize) -> bool {
        let desired = self.desired_host(at);
        let interface = self.links[at].name;
        let reach = Reach::of(
            desired.as_ref(),
            self.view(&interface).map(|view| view.held),
        );
        for index in 0..self.publications.len() {
            let Some(publication) = self.publications.get(index) else {
                continue;
            };
            let Some(standing) = publication.on(&interface).map(|on| on.standing) else {
                continue;
            };
            let wire = publication.wire;
            if !matches!(standing, Announcement::Asked | Announcement::Live)
                || reach.is_some_and(|reach| reach.reaches(publication))
            {
                continue;
            }
            if !self.send_control(&ToDecoder::Withdraw {
                now,
                interface,
                publication: wire,
            }) {
                return false;
            }
            let Self {
                publications,
                sessions,
                host,
                ..
            } = self;
            if let Some(publication) = publications.get_mut(index) {
                publication.forget(&interface);
                lapse(sessions, host, publication, interface, Some(standing));
            }
        }
        if desired != self.links[at].host && !self.send_host(now, at, desired) {
            return false;
        }
        if self.links[at].host.is_none() {
            return true;
        }
        let host = self.links[at].host_claim;
        for index in 0..self.publications.len() {
            if !self.publications.get(index).is_some_and(|publication| {
                publication.on(&interface).is_none()
                    && reach.is_some_and(|reach| reach.reaches(publication))
            }) {
                continue;
            }
            if !self.send_publish(now, index, interface, host) {
                return false;
            }
        }
        true
    }

    /// Tell the decoder the host record `desired` for the link at `at`;
    /// `false` when its queue filled.
    fn send_host(&mut self, now: u64, at: usize, desired: Option<HostTold>) -> bool {
        let interface = self.links[at].name;
        let claim = self.claim();
        let empty = HostAddresses::default();
        let (label, addresses) = desired.as_ref().map_or((&[][..], empty), |host| {
            (host.label.as_bytes(), host.addresses)
        });
        if !self.send_control(&ToDecoder::Host {
            now,
            interface,
            claim,
            label,
            addresses,
        }) {
            return false;
        }
        let link = &mut self.links[at];
        if desired.as_ref().map(|host| &host.label) != link.host.as_ref().map(|host| &host.label) {
            link.claimed = None;
        }
        link.host_claim = claim;
        link.host = desired;
        if link.host.is_none() {
            // The decoder dropped the link's every claim, so a publication
            // given up there is tried afresh under the next.
            self.publications.forget_link(&interface, &mut |_, _| {});
        }
        true
    }

    /// Ask the decoder to announce the publication at `index` on
    /// `interface`, under the record host frame `host` claimed there; `false`
    /// when its queue filled. It is recorded first, so the decoder's report
    /// on it always finds it; with no room to record it, it is asked at the
    /// next sync instead, which a memory retry brings about at the latest.
    fn send_publish(
        &mut self,
        now: u64,
        index: usize,
        interface: [u8; IF_NAME_LEN],
        host: u64,
    ) -> bool {
        let claim = self.claim();
        let mut bytes = [0u8; CONTROL_MAX];
        let Some(publication) = self.publications.get_mut(index) else {
            return true;
        };
        let encoded = ToDecoder::Publish {
            now,
            interface,
            publication: publication.wire,
            claim,
            port: publication.port,
            service: ServiceTypeField {
                name: publication.service.name(),
                transport: publication.service.transport(),
            },
            instance: publication.instance.as_bytes(),
            txt: publication.txt.as_octets(),
        }
        .encode(&mut bytes);
        let Some(len) = encoded else {
            return true;
        };
        let asked = OnLink {
            link: interface,
            standing: Announcement::Asked,
            claim,
            host,
            label: ArrayVec::new(),
        };
        if publication.set(asked).is_err() {
            self.publish_retry
                .get_or_insert(now.saturating_add(IPC_MEMORY_RETRY_NS));
            return true;
        }
        if self.send_encoded(&bytes[..len]) {
            return true;
        }
        if let Some(publication) = self.publications.get_mut(index) {
            publication.forget(&interface);
        }
        false
    }

    /// The next claim, never one handed out before: 2^64 frames are never
    /// sent.
    fn claim(&mut self) -> u64 {
        let claim = self.next_claim;
        self.next_claim = claim.wrapping_add(1);
        claim
    }

    /// Whether `claim` was handed out.
    fn issued(&self, claim: u64) -> bool {
        claim != 0 && claim < self.next_claim
    }

    /// The interface named `name` as the stack last reported it.
    fn view(&self, name: &[u8; IF_NAME_LEN]) -> Option<&InterfaceView> {
        self.interfaces.iter().find(|view| view.name == *name)
    }

    /// The host record the link at `at` should carry: this computer's label
    /// and the addresses an announcement may carry there, where its posture
    /// is `publish`, its name is not given up, and the interfaces were read.
    fn desired_host(&self, at: usize) -> Option<HostTold> {
        let link = &self.links[at];
        if link.host_conflicted || self.interfaces_retry.is_some() {
            return None;
        }
        let label = self.hostname.clone()?;
        let view = self.view(&link.name)?;
        if view.posture != DiscoveryPosture::Publish {
            return None;
        }
        let mut addresses = HostAddresses::default();
        for &address in view.advertised.as_slice() {
            let up = if address.is_ipv4() { link.v4 } else { link.v6 };
            if up {
                addresses.push(address);
            }
        }
        (!addresses.is_empty()).then_some(HostTold { label, addresses })
    }

    /// The host label clients are told the link at `at` reaches this
    /// computer at: the one the decoder said its record stands under, else
    /// the one asked for.
    fn host_label(&self, at: usize) -> Option<HostLabel> {
        let link = &self.links[at];
        link.claimed
            .clone()
            .or_else(|| link.host.as_ref().map(|host| host.label.clone()))
    }

    /// Forget what the link at `at` announced, which went down with it:
    /// every publication live there lapses, and the next edge up starts its
    /// host record afresh.
    fn forget_announcements(&mut self, at: usize) {
        let interface = self.links[at].name;
        self.links[at].host = None;
        self.links[at].claimed = None;
        self.links[at].host_conflicted = false;
        let Self {
            publications,
            sessions,
            host,
            ..
        } = self;
        publications.forget_link(&interface, &mut |publication, was| {
            lapse(sessions, host, publication, interface, Some(was));
        });
    }

    /// Send a control frame the decoder answers with `owed`, recording the
    /// debt only once the queue took the frame, and reporting whether it did.
    fn send_owed(&mut self, now: u64, frame: &ToDecoder<'_>, owed: Owed) -> bool {
        if self.owed.try_reserve(1).is_err() || !self.send_control(frame) {
            return false;
        }
        self.owed.push_back((owed, now));
        true
    }

    /// The question replay `token` replays, when that replay is the oldest
    /// thing the decoder owes.
    fn replaying(&self, token: u32) -> Option<u32> {
        match self.owed.front() {
            Some(&(
                Owed::Replayed {
                    question,
                    token: owed,
                },
                _,
            )) if owed == token => Some(question),
            _ => None,
        }
    }

    /// The decoder acknowledged `owed`, which must be the oldest it owes.
    fn acknowledged(&mut self, owed: Owed) -> bool {
        let next = self.owed.front().map(|&(next, _)| next);
        if next == Some(owed) {
            self.owed.pop_front();
        }
        next == Some(owed)
    }

    /// Send one control frame, reporting whether the decoder's queue took it.
    fn send_control(&mut self, frame: &ToDecoder<'_>) -> bool {
        let mut bytes = [0u8; CONTROL_MAX];
        let Some(len) = frame.encode(&mut bytes) else {
            return false;
        };
        self.send_encoded(&bytes[..len])
    }

    /// Send one encoded control frame, reporting whether the decoder's queue
    /// took it.
    fn send_encoded(&mut self, bytes: &[u8]) -> bool {
        match self.decoder.send(bytes) {
            Ok(()) => true,
            Err(SessionError::WorkerFailed) => {
                self.forget_decoder();
                false
            }
            Err(_) => false,
        }
    }

    /// Carry out one frame from the decoder, reporting whether it is one an
    /// honest decoder sends.
    fn on_frame(&mut self, now: u64, frame: FromDecoder<'_>) -> bool {
        match frame {
            FromDecoder::Deadline(at) => {
                self.deadline = at;
                self.clock = Clock::Idle;
                true
            }
            FromDecoder::Answer(entry) => {
                let linked = entry_interface(&entry)
                    .and_then(|name| self.links.iter().find(|link| link.name == name))
                    .is_some_and(Link::settled);
                let verdict = self.questions.on_answer(&entry, linked, now);
                self.tell(verdict, &entry)
            }
            FromDecoder::Held { token, entry } => {
                // A replay's answers come before its end, while it is the
                // oldest thing owed, and are about the question it replays.
                let replaying = self.replaying(token);
                let Entry::Answer {
                    request: question,
                    change: Change::Added,
                    ..
                } = entry
                else {
                    return false;
                };
                if replaying != Some(question) {
                    return false;
                }
                let verdict = self.questions.on_held(token, &entry);
                self.tell(verdict, &entry)
            }
            FromDecoder::Replayed { token } => {
                let Some(question) = self.replaying(token) else {
                    return false;
                };
                self.owed.pop_front();
                self.questions.replayed(question, token);
                true
            }
            FromDecoder::Transmit {
                interface,
                at,
                to,
                payload,
            } => self.transmit(now, interface, at, to, payload),
            FromDecoder::Wsd(FromWsd::Transmit {
                interface,
                at,
                payload,
            }) => self.transmit_wsd(now, interface, at, payload),
            FromDecoder::Wsd(FromWsd::Fetch(request)) => self.fetch(now, &request),
            FromDecoder::Linked { interface, up } => {
                if !self.acknowledged(Owed::Linked { interface, up }) {
                    return false;
                }
                let Some(link) = self.links.iter_mut().find(|link| link.name == interface) else {
                    return false;
                };
                let Some(pending) = link.pending.checked_sub(1) else {
                    return false;
                };
                link.pending = pending;
                true
            }
            FromDecoder::Stopped { question } => {
                self.acknowledged(Owed::Stopped(question)) && self.questions.on_stopped(question)
            }
            FromDecoder::Publication {
                interface,
                publication,
                claim,
                reported,
            } => self.on_publication(interface, (publication, claim), reported),
            FromDecoder::HostConflicted { interface, claim } => {
                self.on_host_conflicted(interface, claim)
            }
            FromDecoder::HostNamed {
                interface,
                claim,
                label,
            } => self.on_host_named(interface, claim, label),
            // Said once, and only once asked.
            FromDecoder::Retired => {
                if self.retired || !matches!(self.retiring, Some((_, true))) {
                    return false;
                }
                self.retired = true;
                true
            }
        }
    }

    /// The decoder reports where the publication named `wire` stands on
    /// `interface`, as the publish frame `claim` asked; `false` when no
    /// honest decoder reports it.
    fn on_publication(
        &mut self,
        interface: [u8; IF_NAME_LEN],
        (wire, claim): (u32, u64),
        reported: Reported<'_>,
    ) -> bool {
        if !self.publications.issued(wire) || !self.issued(claim) {
            return false;
        }
        let Some(at) = self.settled_link(&interface) else {
            return true;
        };
        let host_label = self.host_label(at);
        // Withdrawn from the link, or everywhere, since the decoder spoke.
        let Some(publication) = self
            .publications
            .by_wire(wire)
            .and_then(|index| self.publications.get_mut(index))
        else {
            return true;
        };
        let Some(on) = publication.on(&interface).cloned() else {
            return true;
        };
        if claim != on.claim {
            // Asked again since; a later claim than its own was never made.
            return claim < on.claim;
        }
        // A name given up is never claimed again, and only the front decides
        // a publication lapsed.
        let (standing, label) = match (on.standing, reported) {
            (Announcement::Conflicted, _) => return false,
            (_, Reported::Live { label }) => (Announcement::Live, label),
            (_, Reported::Conflicted) => (Announcement::Conflicted, &[][..]),
        };
        let renamed = standing == Announcement::Conflicted
            || admits_rename(publication.instance.as_bytes(), label, NameKind::Instance);
        let (Some(host_label), true, Ok(label)) = (host_label, renamed, ArrayVec::try_from(label))
        else {
            return false;
        };
        if publication
            .set(OnLink {
                standing,
                label,
                ..on
            })
            .is_err()
        {
            return true;
        }
        let (session, request, service) = (
            publication.session,
            publication.request,
            publication.service,
        );
        let entry_standing = match reported {
            Reported::Live { label } => Standing::Live {
                label,
                host: host_label.as_bytes(),
            },
            Reported::Conflicted => {
                self.audit_interface(
                    PUBLICATION_CONFLICTED,
                    "discoveryd: a publication was given up to conflicting claims",
                    interface,
                    Some(service),
                );
                Standing::Conflicted
            }
        };
        inform(
            &mut self.sessions,
            &mut self.host,
            session,
            request,
            &Entry::Publication {
                request,
                interface,
                standing: entry_standing,
            },
        );
        true
    }

    /// The decoder gave up on `interface` the host record the host frame
    /// `claim` last claimed or moved, and every publication there with it;
    /// `false` when no honest decoder says so.
    fn on_host_conflicted(&mut self, interface: [u8; IF_NAME_LEN], claim: u64) -> bool {
        if !self.issued(claim) {
            return false;
        }
        let Some(at) = self.settled_link(&interface) else {
            return true;
        };
        let link = &mut self.links[at];
        if claim > link.host_claim || (claim == link.host_claim && link.host.is_none()) {
            return false;
        }
        // A claim since moved by a later host frame is the decoder's to claim
        // afresh under that frame; the current one is given up until a new
        // claim.
        if claim == link.host_claim {
            link.host = None;
            link.claimed = None;
            link.host_conflicted = true;
        }
        self.audit_interface(
            HOST_CONFLICTED,
            "discoveryd: this computer's name was given up to conflicting claims",
            interface,
            None,
        );
        // Every publication asked for under that record went with it, and is
        // asked again under the next claim.
        let Self {
            publications,
            sessions,
            host,
            ..
        } = self;
        publications.forget_host(&interface, claim, &mut |publication, was| {
            if was != Announcement::Conflicted {
                let request = publication.request;
                inform(
                    sessions,
                    host,
                    publication.session,
                    request,
                    &Entry::Publication {
                        request,
                        interface,
                        standing: Standing::Conflicted,
                    },
                );
            }
        });
        true
    }

    /// The decoder says the host record on `interface` stands under `label`
    /// for the host frame `claim`; `false` when no honest decoder says so.
    /// Every publication live there is told the label clients reach it at.
    fn on_host_named(&mut self, interface: [u8; IF_NAME_LEN], claim: u64, label: &[u8]) -> bool {
        if !self.issued(claim) {
            return false;
        }
        let Some(at) = self.settled_link(&interface) else {
            return true;
        };
        let link = &self.links[at];
        if claim != link.host_claim {
            // Moved by a later host frame, whose own naming follows.
            return claim < link.host_claim;
        }
        let Some(asked) = &link.host else {
            return false;
        };
        let Some(named) = HostLabel::of(label).filter(|named| {
            admits_rename(asked.label.as_bytes(), named.as_bytes(), NameKind::Host)
        }) else {
            return false;
        };
        if link.claimed.as_ref() == Some(&named) {
            return true;
        }
        self.links[at].claimed = Some(named.clone());
        let Self {
            publications,
            sessions,
            host,
            ..
        } = self;
        for index in 0..publications.len() {
            let Some(publication) = publications.get(index) else {
                continue;
            };
            let Some(on) = publication
                .on(&interface)
                .filter(|on| on.standing == Announcement::Live)
            else {
                continue;
            };
            let request = publication.request;
            inform(
                sessions,
                host,
                publication.session,
                request,
                &Entry::Publication {
                    request,
                    interface,
                    standing: Standing::Live {
                        label: &on.label,
                        host: named.as_bytes(),
                    },
                },
            );
        }
        true
    }

    /// The index of the link named `interface`, when the decoder runs an
    /// engine for it and has said everything about the one before.
    fn settled_link(&self, interface: &[u8; IF_NAME_LEN]) -> Option<usize> {
        self.links
            .iter()
            .position(|link| link.name == *interface && link.settled())
    }

    /// The link a datagram the decoder built at `at` may leave `interface`
    /// by.
    fn outgoing(&self, now: u64, interface: [u8; IF_NAME_LEN], at: u64) -> Outgoing {
        if at > now {
            return Outgoing::Lie;
        }
        match self.links.iter().position(|link| link.name == interface) {
            Some(index) if self.links[index].settled() => Outgoing::By(index),
            _ => Outgoing::Stale,
        }
    }

    /// Send `payload` to `protocol`'s groups on the families link `index` is
    /// up on.
    fn send_to_groups(&mut self, protocol: Protocol, index: usize, payload: &[u8]) {
        let link = &self.links[index];
        let (interface, families) = (link.name, [(link.v4, false), (link.v6, true)]);
        for (up, v6) in families {
            if up {
                let _ = self
                    .host
                    .transmit(protocol, interface, protocol.group(v6), payload);
            }
        }
    }

    /// Send a WS-Discovery datagram the decoder built at `at` to
    /// `interface`'s groups, charged to its WS-Discovery budget at that
    /// instant; `false` when no honest decoder sends it.
    fn transmit_wsd(
        &mut self,
        now: u64,
        interface: [u8; IF_NAME_LEN],
        at: u64,
        payload: &[u8],
    ) -> bool {
        let index = match self.outgoing(now, interface, at) {
            Outgoing::Lie => return false,
            Outgoing::Stale => return true,
            Outgoing::By(index) => index,
        };
        if !self.links[index]
            .wsd_group
            .allow(Duration64::from_nanos(at))
        {
            return false;
        }
        self.send_to_groups(Protocol::WsDiscovery, index, payload);
        true
    }

    /// Queue `entry` for the requests `verdict` names, ringing each quiet
    /// session; `false` when the verdict is that the decoder lied.
    fn tell(&mut self, verdict: Verdict, entry: &Entry<'_>) -> bool {
        if verdict == Verdict::Lie {
            return false;
        }
        let Self {
            questions,
            sessions,
            host,
            ..
        } = self;
        questions.tell(verdict, &mut |session, request| {
            let queued = sessions.queue(session, request, entry);
            ring(sessions, host, session, queued.ring);
            queued.taking
        });
        true
    }

    /// Stop every question `session`'s requests asked.
    fn unsubscribe_all(&mut self, session: &Session) {
        for request in session.requests() {
            for &question in &request.questions {
                self.questions
                    .unsubscribe(question, session.id(), request.id);
            }
        }
    }

    /// Send a datagram the decoder built at `at`, if its destination is one
    /// the front may reach: the group, charged to the interface's budget at
    /// that instant, or a peer it relayed from there recently, once per
    /// datagram relayed. `false` when no honest decoder sends it: one from
    /// the future, or past a budget it spends exactly as the front charges.
    fn transmit(
        &mut self,
        now: u64,
        interface: [u8; IF_NAME_LEN],
        at: u64,
        to: Destination,
        payload: &[u8],
    ) -> bool {
        let index = match self.outgoing(now, interface, at) {
            Outgoing::Lie => return false,
            Outgoing::Stale => return true,
            Outgoing::By(index) => index,
        };
        let link = &mut self.links[index];
        match to {
            Destination::Group => {
                if !link.group.allow(Duration64::from_nanos(at)) {
                    return false;
                }
                self.send_to_groups(Protocol::MulticastDns, index, payload);
            }
            Destination::Peer { addr, port } => {
                let family_up = if addr.is_ipv4() { link.v4 } else { link.v6 };
                let Some(asker) = self.askers.iter_mut().find(|asker| {
                    asker.interface == interface
                        && asker.addr == addr
                        && asker.port == port
                        && asker.until >= now
                        && asker.credits > 0
                }) else {
                    // The engine budgets its own replies, so one the front
                    // will not send is a refusal, not a lie.
                    return true;
                };
                if !family_up {
                    return true;
                }
                asker.credits -= 1;
                let (family, octets) = address_parts(addr);
                let _ = self.host.transmit(
                    Protocol::MulticastDns,
                    interface,
                    SocketAddr {
                        family,
                        addr: octets,
                        port,
                    },
                    payload,
                );
            }
        }
        true
    }

    /// Carry out one client call, returning the reply's length.
    fn dispatch(
        &mut self,
        now: u64,
        caller: &dyn Caller,
        request: &DiscoveryRequest<'_>,
        reply: &mut [u8],
    ) -> Result<usize, Errno> {
        let origin = caller.origin();
        if !origin.capabilities().holds_cap(CapabilityId::NET) {
            self.deny(origin, "discovery needs CAP_NET", None);
            return Err(Errno::PermissionDenied);
        }
        let owner = origin.proc_id();
        match *request {
            DiscoveryRequest::Open { deliver_port } => {
                // Rung with this service's identity, a doorbell aimed at
                // another process's port would spam a mailbox its caller
                // cannot reach.
                if !caller.owns_port(deliver_port) {
                    self.deny(origin, "doorbell port not the caller's", None);
                    return Err(Errno::PermissionDenied);
                }
                // A session is only held for a principal whose exit will be
                // heard.
                if !self.sessions.holds_any(owner) {
                    self.host.watch(owner)?;
                }
                let session = self.sessions.open(owner, origin.uid(), deliver_port)?;
                encode_id_reply(Ok(session), reply)
            }
            DiscoveryRequest::Close { session } => {
                let closed = self.sessions.close(session, owner)?;
                self.unsubscribe_all(&closed);
                self.end_publications_of(&closed, "its session closed");
                status_ok(reply)
            }
            DiscoveryRequest::Start { session, query } => {
                let id = self.start_request(now, origin, session, &query)?;
                encode_id_reply(Ok(id), reply)
            }
            DiscoveryRequest::Stop { session, request } => {
                let stopped = self.sessions.remove_request(session, owner, request)?;
                for &question in &stopped.questions {
                    self.questions.unsubscribe(question, session, request);
                }
                if let Some(index) = self.publications.find(session, request) {
                    self.end_publication(index, "stopped");
                }
                status_ok(reply)
            }
            DiscoveryRequest::Collect { session, capacity } => self.sessions.collect(
                session,
                owner,
                usize::try_from(capacity).map_err(|_| Errno::OutOfRange)?,
                reply,
            ),
            DiscoveryRequest::Publish {
                session,
                instance,
                service,
                port,
                txt,
            } => {
                let id = self.publish(now, origin, session, instance, service, port, txt)?;
                encode_id_reply(Ok(id), reply)
            }
        }
    }

    /// Admit one publication — attested, granted and owned — returning its
    /// request id.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller's identity, its session, and each field of the publication"
    )]
    fn publish(
        &mut self,
        now: u64,
        origin: &Origin,
        session: u32,
        instance: &[u8],
        service: ServiceTypeField<'_>,
        port: u16,
        txt: &[u8],
    ) -> Result<u32, Errno> {
        let owner = origin.proc_id();
        // Who: an application the kernel attests, never a claim on the wire.
        let Some(app) = origin.app() else {
            self.deny(origin, "publishing needs an attested application", None);
            return Err(Errno::PermissionDenied);
        };
        let kind =
            ServiceType::new(service.name, service.transport).map_err(|_| Errno::OutOfRange)?;
        let instance = InstanceName::new(instance).map_err(|_| Errno::OutOfRange)?;
        let txt = TxtRecord::new(txt).map_err(|_| Errno::OutOfRange)?;
        // What: a type granted to that application.
        if !self.grants.publishes(app, &kind) {
            self.deny(origin, "publishing a type needs a grant for it", Some(kind));
            return Err(Errno::PermissionDenied);
        }
        if self.retiring.is_some() {
            return Err(Errno::Busy);
        }
        let account = self.sessions.owned(session, owner)?.uid();
        if !self.sessions.has_room(session, owner)? || self.publications.full_for(account) {
            return Err(Errno::LimitExceeded);
        }
        if !self.publishing.allow(Duration64::from_nanos(now), account) {
            return Err(Errno::Busy);
        }
        // Where: a socket the caller itself serves the port from, watched so
        // the announcement ends with it.
        let sock_type = match kind.transport() {
            Transport::Tcp => SocketType::Stream,
            Transport::Udp => SocketType::Datagram,
        };
        let serving = match self.watch_port(owner, port, sock_type) {
            Ok(serving) if !serving.is_empty() => serving,
            Ok(_) => {
                self.deny(
                    origin,
                    "publishing needs the caller to serve the port it names",
                    Some(kind),
                );
                return Err(Errno::PermissionDenied);
            }
            Err(err) => return Err(err),
        };
        let request = match self.sessions.add_request(session, owner, Subscribed::new()) {
            Ok(request) => request,
            Err(err) => {
                self.unwatch_all(&serving);
                return Err(err);
            }
        };
        let admitted = Admitted {
            session,
            request,
            owner,
            account,
            service: kind,
            instance,
            port,
            txt,
            serving: serving.clone(),
        };
        if let Err(err) = self.publications.admit(admitted) {
            self.unwatch_all(&serving);
            let _ = self.sessions.remove_request(session, owner, request);
            return Err(err);
        }
        self.audit_publication(
            PUBLISHED,
            "discoveryd: publication admitted",
            account,
            (kind, port),
            None,
        );
        Ok(request)
    }

    /// The sockets `owner` serves `port` from, a watch on each shared with
    /// its other publications on it: none when it serves the port in neither
    /// family.
    ///
    /// # Errors
    ///
    /// The stack's refusal of a watch for any reason but the port not being
    /// served, and [`Errno::OutOfMemory`] when a watch cannot be held; no
    /// watch is kept.
    fn watch_port(
        &mut self,
        owner: ProcId,
        port: u16,
        kind: SocketType,
    ) -> Result<ArrayVec<Serving, 2>, Errno> {
        let mut serving = ArrayVec::<Serving, 2>::new();
        for family in [NetAddrFamily::V4, NetAddrFamily::V6] {
            let watched = match self.publications.share_watch(owner, family, port, kind) {
                Some(shared) => Ok(shared),
                // The stack says the same however the port is not served.
                None => match self.host.watch_endpoint(owner, family, port, kind) {
                    Err(Errno::NotFound) => continue,
                    Err(err) => Err(err),
                    Ok(watched) => {
                        let fresh = Serving {
                            watch: watched.watch,
                            local: watched.local,
                        };
                        self.publications
                            .add_watch(owner, kind, fresh)
                            .map(|()| fresh)
                            .inspect_err(|_| self.host.unwatch(fresh.watch))
                    }
                },
            };
            match watched {
                Ok(socket) => {
                    let _ = serving.try_push(socket);
                }
                Err(err) => {
                    self.unwatch_all(&serving);
                    return Err(err);
                }
            }
        }
        Ok(serving)
    }

    /// Give up one publication's use of each of `serving`'s watches, ending
    /// every watch no publication uses any longer.
    fn unwatch_all(&mut self, serving: &[Serving]) {
        for socket in serving {
            if self.publications.release_watch(socket.watch) {
                self.host.unwatch(socket.watch);
            }
        }
    }

    /// End the live publication at `index`, ending each watch no other
    /// publication uses; the decoder is told to withdraw it from every link
    /// as the queue allows.
    fn end_publication(&mut self, index: usize, why: &'static str) {
        let Some(publication) = self.publications.get(index) else {
            return;
        };
        let (account, endpoint) = (publication.account, (publication.service, publication.port));
        for watch in self.publications.end(index) {
            self.host.unwatch(watch);
        }
        self.audit_publication(
            PUBLICATION_WITHDRAWN,
            "discoveryd: publication withdrawn",
            account,
            endpoint,
            Some(why),
        );
    }

    /// Withdraw every publication `session` held.
    fn end_publications_of(&mut self, session: &Session, why: &'static str) {
        for request in session.requests() {
            if let Some(index) = self.publications.find(session.id(), request.id) {
                self.end_publication(index, why);
            }
        }
    }

    /// Audit one publication's admission or withdrawal: its account, its
    /// type and port, and why it went.
    fn audit_publication(
        &self,
        id: tairix_log::EventId,
        message: &'static str,
        account: u32,
        (service, port): (ServiceType, u16),
        why: Option<&'static str>,
    ) {
        let mut rendered = ArrayString::<MAX_SERVICE_TYPE_TEXT_LEN>::new();
        let _ = core::fmt::Write::write_fmt(&mut rendered, format_args!("{service}"));
        tairix_log::log(
            &self.sink,
            &Event {
                level: Level::Info,
                id,
                message,
                fields: &[
                    Field {
                        key: "uid",
                        value: FieldValue::UnsignedInt(u64::from(account)),
                    },
                    Field {
                        key: "service",
                        value: FieldValue::Str(rendered.as_str()),
                    },
                    Field {
                        key: "port",
                        value: FieldValue::UnsignedInt(u64::from(port)),
                    },
                    Field {
                        key: "reason",
                        value: FieldValue::Str(why.unwrap_or("")),
                    },
                ],
            },
        );
    }

    /// Audit a name given up on `interface`.
    fn audit_interface(
        &self,
        id: tairix_log::EventId,
        message: &'static str,
        interface: [u8; IF_NAME_LEN],
        service: Option<ServiceType>,
    ) {
        let mut rendered = ArrayString::<MAX_SERVICE_TYPE_TEXT_LEN>::new();
        if let Some(service) = service {
            let _ = core::fmt::Write::write_fmt(&mut rendered, format_args!("{service}"));
        }
        let end = interface
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(IF_NAME_LEN);
        tairix_log::log(
            &self.sink,
            &Event {
                level: Level::Warn,
                id,
                message,
                fields: &[
                    Field {
                        key: "interface",
                        value: FieldValue::Str(
                            core::str::from_utf8(&interface[..end]).unwrap_or(""),
                        ),
                    },
                    Field {
                        key: "service",
                        value: FieldValue::Str(rendered.as_str()),
                    },
                ],
            },
        );
    }

    /// Admit and start one request, returning its id.
    fn start_request(
        &mut self,
        now: u64,
        origin: &Origin,
        session: u32,
        query: &Query<'_>,
    ) -> Result<u32, Errno> {
        let owner = origin.proc_id();
        let planned = plan(query)?;
        let everything = origin
            .capabilities()
            .holds_cap(CapabilityId::NET_DISCOVER_ALL);
        match planned.needs {
            Needs::Nothing => {}
            Needs::Type(service) => {
                let granted = origin
                    .app()
                    .is_some_and(|app| self.grants.browses(app, &service));
                if !(everything || granted) {
                    self.deny(
                        origin,
                        "browsing a type needs a grant for it or CAP_NET_DISCOVER_ALL",
                        Some(service),
                    );
                    return Err(Errno::PermissionDenied);
                }
            }
            Needs::Everything => {
                if !everything {
                    self.deny(
                        origin,
                        "enumerating every type needs CAP_NET_DISCOVER_ALL",
                        None,
                    );
                    return Err(Errno::PermissionDenied);
                }
            }
        }
        let account = self.sessions.owned(session, owner)?.uid();
        let charged = self.questions.charged(account);
        if !self.sessions.has_room(session, owner)?
            || charged + QUESTIONS_PER_REQUEST > ACCOUNT_QUESTIONS
        {
            return Err(Errno::LimitExceeded);
        }
        let request = self
            .sessions
            .add_request(session, owner, Subscribed::new())?;
        let mut subscribed = Subscribed::new();
        let Self {
            questions,
            fresh,
            replays,
            ..
        } = self;
        let at = Duration64::from_nanos(now);
        let mut may = |spend| match spend {
            Spend::Ask => fresh.allow(at, account),
            Spend::Replay => replays.allow(at, account),
        };
        for asking in &planned.asks {
            match questions.subscribe(
                asking.form,
                asking.name,
                session,
                request,
                account,
                &mut may,
            ) {
                Ok(question) => {
                    // Never more than the plan's own bound, which this shares.
                    let _ = subscribed.try_push(question);
                }
                Err(err) => {
                    for &question in &subscribed {
                        self.questions.unsubscribe(question, session, request);
                    }
                    let _ = self.sessions.remove_request(session, owner, request);
                    return Err(err);
                }
            }
        }
        self.sessions
            .owned(session, owner)?
            .set_questions(request, subscribed);
        Ok(request)
    }

    /// Audit a refused request, naming what the caller lacked and the type it
    /// asked for — never whether anyone else holds it.
    fn deny(&self, origin: &Origin, reason: &'static str, service: Option<ServiceType>) {
        let mut rendered = ArrayString::<MAX_SERVICE_TYPE_TEXT_LEN>::new();
        if let Some(service) = service {
            let _ = core::fmt::Write::write_fmt(&mut rendered, format_args!("{service}"));
        }
        tairix_log::log(
            &self.sink,
            &Event {
                level: Level::Warn,
                id: REQUEST_DENIED,
                message: "discoveryd: request refused",
                fields: &[
                    Field {
                        key: "reason",
                        value: FieldValue::Str(reason),
                    },
                    Field {
                        key: "uid",
                        value: FieldValue::UnsignedInt(u64::from(origin.uid())),
                    },
                    Field {
                        key: "service",
                        value: FieldValue::Str(rendered.as_str()),
                    },
                ],
            },
        );
    }

    /// Drop everything learned from the current decoder — a replacement knows
    /// none of it, and a decoder that failed may have lied about all of it —
    /// and tell every client that held an answer so.
    fn forget_decoder(&mut self) {
        self.held = None;
        self.deadline = None;
        self.owed.clear();
        self.clock = Clock::Idle;
        for link in &mut self.links {
            link.drop_fetches(&mut self.host);
            link.told = Told::Down;
            link.pending = 0;
        }
        for link in &mut self.links {
            link.host = None;
            link.claimed = None;
            link.host_conflicted = false;
        }
        let Self {
            publications,
            sessions,
            host,
            ..
        } = self;
        publications.forget_decoder(&mut |publication, interface, was| {
            lapse(sessions, host, publication, interface, Some(was));
        });
        // A replacement withdraws nothing it never announced.
        if let Some((until, _)) = self.retiring {
            self.retiring = Some((until, false));
        }
        let Self {
            questions,
            sessions,
            host,
            flush_pass,
            ..
        } = self;
        // The table names requests link by link, so a new link starts a pass.
        let mut link = None;
        questions.forget_decoder(&mut |session, request, interface| {
            if link != Some(interface) {
                *flush_pass += 1;
                link = Some(interface);
            }
            flush_request(sessions, host, session, request, interface, *flush_pass);
        });
    }
}

/// Tell request `request` of `session` that what it held on `interface` is
/// gone, once in flush pass `pass`, ringing the session as queueing asks.
fn flush_request<H: Host>(
    sessions: &mut Sessions,
    host: &mut H,
    session: u32,
    request: u32,
    interface: [u8; IF_NAME_LEN],
    pass: u64,
) {
    let rung = sessions.flush(session, request, interface, pass);
    ring(sessions, host, session, rung);
}

/// Queue `entry` for request `request` of `session`, ringing it when it was
/// quiet.
fn inform<H: Host>(
    sessions: &mut Sessions,
    host: &mut H,
    session: u32,
    request: u32,
    entry: &Entry<'_>,
) {
    let queued = sessions.queue(session, request, entry);
    ring(sessions, host, session, queued.ring);
}

/// Tell `publication`'s request it lapsed on `interface`, when it was live
/// there.
fn lapse<H: Host>(
    sessions: &mut Sessions,
    host: &mut H,
    publication: &Publication,
    interface: [u8; IF_NAME_LEN],
    was: Option<Announcement>,
) {
    if was == Some(Announcement::Live) {
        let request = publication.request;
        inform(
            sessions,
            host,
            publication.session,
            request,
            &Entry::Publication {
                request,
                interface,
                standing: Standing::Lapsed,
            },
        );
    }
}

/// Ring `session` on the port `rung` names, when queueing for it asked for a
/// doorbell, and record how the post went.
fn ring<H: Host>(sessions: &mut Sessions, host: &mut H, session: u32, rung: Option<u64>) {
    if let Some(port) = rung {
        let result = host.ring(port, &encode_doorbell(session));
        sessions.rang(session, result);
    }
}

/// Where a link's host record sends peers: the families it carries, and the
/// addresses the link holds.
#[derive(Clone, Copy)]
struct Reach {
    v4: bool,
    v6: bool,
    held: HostAddresses,
}

impl Reach {
    /// The reach of `host` on a link holding `held`, when it announces one.
    fn of(host: Option<&HostTold>, held: Option<HostAddresses>) -> Option<Self> {
        let (v4, v6) = host?.families();
        Some(Self {
            v4,
            v6,
            held: held?,
        })
    }

    /// Whether `publication`'s owner serves its port in every family the
    /// record carries: the stack keeps each family's ports apart, so a peer
    /// sent to one it does not serve could reach another process.
    fn reaches(&self, publication: &Publication) -> bool {
        let served = |family| {
            publication
                .serving
                .iter()
                .any(|socket| socket.local.family == family && socket.reached_from(&self.held))
        };
        (self.v4 || self.v6)
            && (!self.v4 || served(NetAddrFamily::V4))
            && (!self.v6 || served(NetAddrFamily::V6))
    }
}

/// The interface an answer entry names.
fn entry_interface(entry: &Entry<'_>) -> Option<[u8; IF_NAME_LEN]> {
    match entry {
        Entry::Answer { interface, .. }
        | Entry::Flush { interface, .. }
        | Entry::Publication { interface, .. } => Some(*interface),
        Entry::Lost { .. } | Entry::Released { .. } => None,
    }
}

/// Where a datagram the decoder built may leave by.
enum Outgoing {
    /// No honest decoder built it: it is from the future.
    Lie,
    /// It is not sent: its engine built it before its link's last edge, or
    /// for a link the front no longer holds.
    Stale,
    /// The link at this index.
    By(usize),
}

/// Build `request`'s metadata request and open its connection, or `None`
/// when either cannot be done. The connection goes to the address the target
/// sent from, whatever name its URL gives in the `Host` field.
fn open_fetch<H: Host>(host: &mut H, now: u64, request: &FetchRequest<'_>) -> Option<Flight> {
    let path = MetadataPath::new(request.path)?;
    let endpoint = Endpoint::new(request.endpoint)?;
    let url_host = match request.name {
        Some(name) => UrlHost::Name(HostName::new(name)?),
        None => UrlHost::Addr(request.addr),
    };
    let mut random = [0u8; 16];
    host.fill_random(&mut random).ok()?;
    let mut bytes = fallible::filled(FETCH_REQUEST_MAX, 0u8)?;
    let at = Authority {
        host: &url_host,
        port: request.port,
    };
    let id = Uuid::from_random(random);
    let len = wsd::write_metadata_request(&mut bytes, at, &path, &endpoint, id).ok()?;
    bytes.truncate(len);
    let (family, addr) = address_parts(request.addr);
    let to = SocketAddr {
        family,
        addr,
        port: request.port,
    };
    let socket = host.fetch_open(request.interface, to).ok()?;
    Some(Flight::Flying {
        socket,
        request: bytes,
        sent: None,
        response: Vec::new(),
        deadline: now.saturating_add(FETCH_DEADLINE_NS),
    })
}

fn status_ok(reply: &mut [u8]) -> Result<usize, Errno> {
    let status = encode_status_reply(Ok(()));
    reply
        .get_mut(..status.len())
        .ok_or(Errno::BufferTooSmall)?
        .copy_from_slice(&status);
    Ok(status.len())
}

#[cfg(test)]
#[path = "front_tests.rs"]
mod tests;
