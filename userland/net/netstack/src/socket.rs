//! The socket service: the origin-keyed socket table and the
//! capability-checked dispatcher that serves the `netsock-v1` control
//! plane (`plans/NETWORK.md` N4b datagrams, N5c streams).
//!
//! Sockets are entirely stack/userland state — the kernel owns no socket
//! object. This module is the pure engine of that service: it owns the
//! socket table (datagram *and* stream sockets in one id space, exactly as
//! a POSIX file-descriptor table holds every kind), decides port
//! assignment and delivery, drives the [`Netstack`] interface table to
//! originate datagrams and TCP segments, and owns each connection's
//! [`Tcb`]. All I/O (the endpoint recv/reply, the delivery `ipc_send`, the
//! CSPRNG draw) is the thin `Run`-binary glue's job; the engine takes its
//! entropy through an injected closure, returns the frames and datagram
//! deliveries for the glue to move, and posts stream events through a post
//! the glue hands it, so it stays host-testable.
//!
//! # Security
//!
//! Every request is capability-checked against the caller's
//! kernel-attested [`tairix_abi::Origin`] **before any state is touched**
//! (`CAP_NET`, fail closed), and every socket is keyed to the creating
//! principal's unforgeable [`ProcId`]: a handle is meaningless — and
//! unusable — to any other principal even if observed. Ports bind
//! globally uniquely (no silent reuse), ephemeral ports are drawn from
//! the kernel CSPRNG, and both the per-principal share and the stack-wide
//! budget are bounded, failing closed with [`Errno::LimitExceeded`] when
//! exhausted. A stream's per-connection send/receive/reassembly buffers
//! are the bounded [`TcpConfig`] capacities, so a hostile peer cannot grow
//! memory.
//!
//! # Budget
//!
//! What bounds the table is **bytes of socket memory**, not a count of
//! sockets. A count cannot bound the resource actually at stake: the same
//! number of sockets is a few kilobytes when they are idle and tens of
//! megabytes when they are fully buffered, so any count is either a
//! refusal while the memory is free or an overrun while it is not. The
//! byte budget carries many idle sockets or few busy ones, according to
//! what the workload really is.
//!
//! The budget is a *capacity*, derived rather than chosen — an eighth of
//! the machine's usable physical RAM, which an administrator may override
//! with `net.sockets.mem` — and each principal may hold a sixteenth share
//! of it, so there is always room for sixteen principals at their full
//! share. Both arrive on the delivered [`NetworkSettings`]: the stack is
//! the network-parsing sandbox and can read neither the machine nor
//! `system.conf` itself.
//!
//! **What a socket is charged is its commitment, not its occupancy.**
//! Charging what a socket holds today would bound nothing: the window
//! ceilings are handed out long before the data that fills them arrives,
//! so a principal could open any number of quiet connections — each
//! already entitled to a quarter of its share — and the stack would have
//! nothing left to refuse when they all filled. Admission therefore
//! *reserves*, and each new connection's send and receive ceilings are
//! sized from what is left of its owner's share **and** of the stack's
//! budget, whichever binds. Both, because a share bounds one principal
//! and sixteen shares come to the budget, but a share does not shrink as
//! others fill. The ceilings handed out consequently cannot sum past
//! either bound and no buffer has to be clawed back later; what stays
//! fixed is the *refusal*, [`Errno::LimitExceeded`] and an audited event.
//!
//! Because every term is a bound rather than a measurement, a socket's
//! charge moves only when its kind or its ceilings do — at open, connect,
//! and `listen` — and each move is applied as a difference, so no decision
//! walks the table.
//!
//! A listener is priced when it starts listening, because only remote
//! peers decide how much it comes to hold: its bounded half-open backlog
//! plus its queue of completed connections at the window its template
//! grants each. The queue's depth is what the budget sets; the backlog is
//! the SYN-flood brake and is *charged* rather than sized, because a
//! defence does not shrink because memory is tight. A share too small to
//! hold it refuses `listen` outright — a stack that can connect but not
//! serve, said plainly rather than by handing back a listener with no
//! brake.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::num::NonZeroU8;

use tairix_abi::ipc::{SendWait, Sent};
use tairix_abi::net::{
    encode_accept_reply, encode_bind_reply, encode_send_reply, encode_socket_reply,
    encode_watch_reply, AcceptedConnection, EchoOutcome, ShutdownHow, SocketAddr, SocketDatagram,
    SocketEcho, SocketId, SocketLinkEvent, SocketRequest, SocketStreamEvent, SocketType,
    StreamCloseReason, WatchedEndpoint, SOCKET_MAX_DATAGRAM, SOCKET_PRIVILEGED_PORT_MAX,
};
use tairix_abi::net_ipc::{
    address_parts, ip_from_parts, is_unicast, DiscoveryPosture, NetAddrFamily, NetSockProto,
    NetSockState, NetSocketRecord, NetStackDefenceCounters, NetworkSettings,
    CONNECTION_BUFFER_SHARE_DIVISOR, IF_NAME_LEN,
};
use tairix_abi::origin::ProcId;
use tairix_abi::reply::write_status_reply;
use tairix_abi::{CapabilityId, Duration64, Errno};
use tairix_collections::HashMap;
use tairix_hash::{BuildSipHash13, HashSeed};
use tairix_log::{log, Doubling, Event, EventId, Field, FieldValue, Level, Sink};
use tairix_net::addr::{zone_of, Ecn, IpAddr, Ipv4Addr};
use tairix_net::checksum::ChecksumCheck;
use tairix_net::checksum::Pseudo;
use tairix_net::icmp::IcmpErrorKind;
use tairix_net::stack::{EchoProbe, StackEvent};
use tairix_net::tcp::conn::{ResetReason, State, Tcb, TcpConfig};
use tairix_net::tcp::listen::{CookieSecret, ListenConfig, Listener, ListenerStats, Peer};
use tairix_net::tcp::TcpSegment;
use tairix_util::fallible::filled;

use crate::events;
use crate::iface::{FrameBatch, Netstack, PublishedLink};
use crate::service::Caller;

/// Largest number of multicast groups one socket may join at once.
pub const MAX_GROUPS_PER_SOCKET: usize = 16;

/// First port of the IANA dynamic/ephemeral range (RFC 6335 §6).
const EPHEMERAL_MIN: u16 = 49_152;
/// Last port of the ephemeral range.
const EPHEMERAL_MAX: u16 = 65_535;
/// Bounded number of CSPRNG draws attempted to find a free ephemeral port
/// before failing closed with [`Errno::AddressInUse`].
const EPHEMERAL_TRIES: u32 = 128;

/// Per-socket state of a connectionless datagram socket.
struct DatagramState {
    /// Connected default peer, if [`SocketRequest::Connect`] was called.
    peer: Option<SocketAddr>,
    /// Multicast groups this socket joined (for leave-on-close).
    groups: Vec<[u8; 16]>,
    /// The links this socket has been told its memberships ride, as of each
    /// one's epoch then.
    told: Vec<PublishedLink>,
    /// Whether it is in the service's `behind` list, so it is listed once.
    listed: bool,
}

/// Per-socket state of an ICMP/`ICMPv6` echo socket (the `ping` path).
///
/// The socket's stack-assigned ICMP *identifier* lives in the entry's
/// `local_port` field (unique in its family's port space, so a reply
/// can never be routed to the wrong socket). Only the connected default
/// peer, if any, is transport-specific state.
struct EchoState {
    /// Connected default peer address, if [`SocketRequest::Connect`] was
    /// called (the port is always zero — ICMP has none).
    peer: Option<SocketAddr>,
}

/// A watch on another socket, whose one event is that socket's end.
struct WatchState {
    /// The socket watched, until it ends.
    target: Option<SocketId>,
    /// Whether its end has been told.
    told: bool,
}

/// Per-socket state of a connection-oriented stream socket, once
/// [`SocketRequest::Connect`] has established a connection. Before that a
/// stream socket carries no connection (`Proto::Stream(None)`).
struct StreamConn {
    /// The connection's transmission control block (the RFC 9293 engine).
    tcb: Tcb,
    /// The fixed peer of the connection.
    peer: SocketAddr,
    /// The egress interface the connection is bound to for its life.
    iface: [u8; IF_NAME_LEN],
    /// Which one-shot client lifecycle events have already been delivered,
    /// so `Connected` and `Closed` are each sent exactly once and no event
    /// follows `Closed`.
    notified: Notified,
    /// Who the connection's events are for.
    holder: Holder,
    /// Whether the client has shut the *receive* direction down. Received
    /// bytes are still drained from the connection — so the advertised
    /// window stays open and a still-sending peer is never stalled — but
    /// they are discarded instead of delivered. TCP has no wire signal for
    /// this, so the peer is not told.
    read_shutdown: bool,
    /// Whether a send the stack took only part of is owed a
    /// [`Room`](SocketStreamEvent::Room).
    room_owed: bool,
}

/// Who a connection's events are for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Produced by a [`Listener`] and not yet claimed with
    /// [`Accept`](SocketRequest::Accept): no event is delivered, so the
    /// client never sees data for a connection it has not taken, and its
    /// received bytes buffer in the bounded [`Tcb`]. Queued on its listener
    /// between the children completed just before and just after it, so an
    /// accept takes the oldest without searching the table.
    Pending {
        earlier: Option<SocketId>,
        later: Option<SocketId>,
    },
    /// The client's, from an active [`Connect`](SocketRequest::Connect) or
    /// an `Accept`.
    Client,
    /// The client closed it, or exited: it is torn down in the background
    /// and reaped once fully closed, and no event follows.
    Closed,
}

/// The one-shot client-facing lifecycle events already delivered for a
/// connection. The lifecycle is monotonic: `Nothing` → `Connected` →
/// `Closed`, so each event is delivered once and none follows `Closed`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Notified {
    /// No lifecycle event delivered yet.
    Nothing,
    /// The one-shot `Connected` has been delivered.
    Connected,
    /// The one-shot `Closed` has been delivered; no event follows.
    Closed,
}

/// The transport-specific state of one socket.
enum Proto {
    /// A connectionless UDP datagram socket.
    Datagram(DatagramState),
    /// A connection-oriented TCP stream socket; `None` until connected.
    /// The connection (which carries the sizeable [`Tcb`]) is boxed so a
    /// datagram socket's table entry stays small.
    Stream(Option<Box<StreamConn>>),
    /// A passive TCP listener demultiplexing inbound connections on the
    /// socket's bound local port. Each completed handshake becomes a
    /// separate child stream socket in the table (`Proto::Stream`), keyed
    /// to the same principal; the [`Listener`] carries the SYN-flood
    /// defence (bounded half-open backlog, stateless SYN cookies on
    /// overflow) and is boxed so a non-listening entry stays small.
    Listen(Box<Listening>),
    /// An ICMP/`ICMPv6` echo socket (the `ping` path).
    Echo(EchoState),
    /// The discovery service's watch on a socket it advertises: it holds no
    /// port, carries no traffic, and is told once, when that socket ends.
    Watch(WatchState),
}

/// A passive listener and the ends of the queue its pending children form,
/// oldest first: the children link each other, so the queue costs the
/// listener two handles however many it holds.
struct Listening {
    listener: Listener,
    oldest: Option<SocketId>,
    newest: Option<SocketId>,
}

/// One open socket, owned by exactly one principal.
struct SocketEntry {
    /// Server-assigned handle, unique among all live sockets.
    id: SocketId,
    /// The unforgeable process instance that opened it.
    owner: ProcId,
    /// The owning process's pid, kept for the socket-listing diagnostic
    /// so a listing names a human process id rather than the opaque
    /// instance token. Never used for authority (that is `owner`).
    owner_pid: u64,
    /// The client async port inbound datagrams/stream events go to.
    deliver_port: u64,
    /// Address family of the socket.
    family: NetAddrFamily,
    /// Bound local address; unspecified (all-zero) means "any".
    local_addr: [u8; 16],
    /// Bound local port; `0` means unbound.
    local_port: u16,
    /// Bytes this socket is charged against its owner's share and the
    /// stack-wide budget, as of the last time its state changed. Held per
    /// socket so a change costs a difference rather than a re-sum of the
    /// table.
    accounted_bytes: u64,
    /// Its position in the service's owed list while its client may be
    /// owed an event.
    owed_at: Option<usize>,
    /// The transport-specific state.
    proto: Proto,
}

/// What one principal holds: how many sockets, and the bytes they account
/// for.
///
/// The count is the row's own refcount — it is what says when the last of
/// a principal's sockets has gone, exactly as [`PortSlot::holders`] does
/// for a port — while the byte total is what the principal's share is
/// checked against.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct OwnerUsage {
    sockets: u32,
    bytes: u64,
}

/// Bytes one socket costs the table and its indices whatever transport it
/// carries: its table slot, plus one row in each of the four indices.
///
/// Derived from the types rather than estimated, so adding a field to an
/// entry or an index changes the charge with it. This is a *per-socket*
/// attribution, which is what a per-principal share needs; the
/// containers' spare capacity is nobody's socket and is measured against
/// the stack as a whole ([`SocketService::structural_slack`]).
pub(crate) const PER_SOCKET_OVERHEAD: u64 = widen_const(
    size_of::<SocketEntry>()
        + index_row::<SocketId, usize>()
        + index_row::<ConnKey, SocketId>()
        + index_row::<u16, PortSlot>()
        + index_row::<ProcId, OwnerUsage>(),
);

/// Bytes one row of a [`HashMap`] occupies: its `(key, value)` slot and
/// its control byte.
const fn index_row<K, V>() -> usize {
    size_of::<(K, V)>() + 1
}

impl SocketEntry {
    /// Derive this socket's read-only [`NetSocketRecord`] for the listing
    /// query. A datagram socket reports `UNCONN` until `connect` sets a
    /// default peer; a stream socket reports its RFC 9293 state and its
    /// connection's peer and queue depths; a listener reports `LISTEN`. A
    /// watch carries no traffic and is not listed.
    fn to_record(&self) -> Option<NetSocketRecord> {
        let (proto, state, peer_addr, peer_port, recv_q, send_q) = match &self.proto {
            Proto::Watch(_) => return None,
            Proto::Datagram(datagram) => match datagram.peer {
                Some(peer) => (
                    NetSockProto::Udp,
                    NetSockState::Established,
                    peer.addr,
                    peer.port,
                    0,
                    0,
                ),
                None => (
                    NetSockProto::Udp,
                    NetSockState::Unconnected,
                    [0u8; 16],
                    0,
                    0,
                    0,
                ),
            },
            Proto::Stream(None) => (NetSockProto::Tcp, NetSockState::Closed, [0u8; 16], 0, 0, 0),
            Proto::Stream(Some(conn)) => (
                NetSockProto::Tcp,
                map_tcp_state(conn.tcb.state()),
                conn.peer.addr,
                conn.peer.port,
                conn.tcb.recv_len() as u64,
                conn.tcb.send_queued() as u64,
            ),
            Proto::Listen(_) => (NetSockProto::Tcp, NetSockState::Listen, [0u8; 16], 0, 0, 0),
            Proto::Echo(echo) => {
                let proto = match self.family {
                    NetAddrFamily::V4 => NetSockProto::Icmp,
                    NetAddrFamily::V6 => NetSockProto::Icmpv6,
                };
                match echo.peer {
                    Some(peer) => (proto, NetSockState::Established, peer.addr, 0, 0, 0),
                    None => (proto, NetSockState::Unconnected, [0u8; 16], 0, 0, 0),
                }
            }
        };
        Some(NetSocketRecord {
            proto,
            state,
            family: self.family,
            local_addr: self.local_addr,
            local_port: self.local_port,
            peer_addr,
            peer_port,
            owner: self.owner_pid,
            recv_q,
            send_q,
        })
    }
}

/// Map an RFC 9293 [`State`] onto the ABI [`NetSockState`] (a 1:1
/// vocabulary; the ABI adds only the UDP `Unconnected` value the state
/// machine has no analogue for).
fn map_tcp_state(state: State) -> NetSockState {
    match state {
        State::Closed => NetSockState::Closed,
        State::Listen => NetSockState::Listen,
        State::SynSent => NetSockState::SynSent,
        State::SynReceived => NetSockState::SynReceived,
        State::Established => NetSockState::Established,
        State::FinWait1 => NetSockState::FinWait1,
        State::FinWait2 => NetSockState::FinWait2,
        State::CloseWait => NetSockState::CloseWait,
        State::Closing => NetSockState::Closing,
        State::LastAck => NetSockState::LastAck,
        State::TimeWait => NetSockState::TimeWait,
    }
}

/// The outcome of serving one control-plane request: the encoded reply
/// (already written into the caller's `response` buffer) and any frames to
/// transmit.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SocketReply {
    /// Number of reply bytes written into `response`.
    pub len: usize,
    /// Frames to queue onto each named interface's TX ring (empty for a
    /// request that transmits nothing).
    pub tx: FrameBatch,
    /// A principal this request gave its first socket. The glue watches it
    /// for exit, so the sockets it leaves behind are reclaimed rather than
    /// held — ports and all — for the rest of the boot.
    pub watch: Option<ProcId>,
}

/// One message to deliver to a socket's client: the async port to
/// `ipc_send` it to, and the encoded [`SocketDatagram`] or
/// [`SocketStreamEvent`] payload.
#[derive(Debug, PartialEq, Eq)]
pub struct Delivery {
    /// The client async port the message is sent to.
    pub deliver_port: u64,
    /// The encoded delivery frame.
    pub datagram: Vec<u8>,
}

/// What became of one echo request, for delivery to the matching echo
/// socket. `peer` is the host the request went to (a reply's source, or an
/// error's quoted destination) and must match a connected socket's peer;
/// `source` is who answered or reported.
struct EchoDelivery<'a> {
    identifier: u16,
    peer: IpAddr,
    source: IpAddr,
    outcome: EchoOutcome,
    sequence: u16,
    reply_hop_limit: Option<NonZeroU8>,
    payload: &'a [u8],
}

/// Frames to transmit and messages to deliver from driving a connection —
/// the outcome of an inbound TCP segment or a stream timer tick.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StreamIo {
    /// Frames to queue onto each named interface's TX ring.
    pub tx: FrameBatch,
    /// Set on the pass where a listener's half-open backlog first
    /// overflowed and it fell back to stateless SYN cookies — the
    /// SYN-flood brake engaging, which the service audits once per
    /// listener. Reported rather than logged here so the engine keeps
    /// returning facts and the caller that holds the audit sink decides,
    /// and set only on the transition so an actual flood cannot turn the
    /// audit log into its own amplifier.
    pub cookies_engaged: bool,
}

/// The four-tuple that identifies an established stream, and the key its
/// demux index is looked up by: with the peer's link when its address is
/// link-local, which names a host on that link alone.
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct ConnKey {
    family: NetAddrFamily,
    local_port: u16,
    peer_addr: [u8; 16],
    peer_port: u16,
    zone: Option<[u8; IF_NAME_LEN]>,
}

/// What holds one local port.
///
/// `holders` counts every socket carrying the port — the one that bound it
/// and any stream children that inherited it from a listener — so the
/// globally-unique-port rule reads the same as a scan of the whole table
/// would. `demux` names the socket inbound traffic for the port goes to,
/// which is never an established stream: those are reached by their full
/// four-tuple instead, so a listener and its children do not contend.
#[derive(Copy, Clone, Default)]
struct PortSlot {
    holders: u32,
    demux: Option<SocketId>,
}

/// A local port in one family's port space. A socket has one family and never
/// receives the other's traffic, so the two spaces are disjoint and a service
/// holds a port in both.
type PortKey = (NetAddrFamily, u16);

/// The socket table and its dispatcher.
///
/// # Lookup
///
/// The table is indexed, not scanned. Its capacity scales with the
/// machine, so every lookup on a path a remote peer can drive has to be
/// independent of how many sockets exist: a scan would let one principal's
/// sockets slow every other principal's traffic, which is a denial of
/// service rather than merely slow. The indices are keyed with the
/// process's `SipHash` key, because a peer chooses the address and port half
/// of a connection key and an unkeyed hash would be collision-floodable —
/// the same O(n) defect by another route.
pub struct SocketService {
    sockets: Vec<SocketEntry>,
    /// Handle to its position in `sockets` — the only index holding a
    /// position, so a `swap_remove` repairs one row rather than many.
    by_id: HashMap<SocketId, usize, BuildSipHash13>,
    /// Established stream four-tuple to its handle.
    by_conn: HashMap<ConnKey, SocketId, BuildSipHash13>,
    /// Local port to what holds it.
    by_port: HashMap<PortKey, PortSlot, BuildSipHash13>,
    /// What each owning principal holds, for the per-principal share.
    owned: HashMap<ProcId, OwnerUsage, BuildSipHash13>,
    /// A watched socket to the watch on it.
    watched: HashMap<SocketId, SocketId, BuildSipHash13>,
    /// Bytes every live socket accounts for, summed. The stack-wide budget
    /// is checked against this plus the containers' own spare capacity.
    bytes_total: u64,
    /// Rolling handle allocator; the next candidate id, advanced past any
    /// live collision so a delivered message can never alias a reused id.
    next_id: SocketId,
    /// Local ports assigned since the table was created — a witness that
    /// the set of bound ports may have changed, so the broadcast-consumer
    /// ports are republished without any operation having to say so.
    port_assignments: u64,
    /// Member sockets whose told links may lag the published ones.
    behind: Vec<SocketId>,
    /// Sockets whose client may be owed an event, each listed once. Its
    /// capacity grows with the table, so listing never allocates.
    owed: Vec<SocketId>,
    /// A delivery pass's payload and frame buffers, kept between passes.
    delivery_scratch: Vec<u8>,
    /// The payload of the segment a connection is handing over, kept between
    /// segments.
    segment: Vec<u8>,
    /// The link epoch every member socket was last marked behind for.
    links_seen: u64,
    /// Connection-defence totals of listeners that have since closed,
    /// folded in as each one is dropped. Without this the stack-wide
    /// counters would fall when a listener closes, so a flood that ended
    /// with the listening socket closing would vanish from the count
    /// instead of staying visible.
    retired_defence: ListenerStats,
    /// A delivery pass had a post refused for want of kernel memory, which no
    /// port's room reports ([`Self::take_starved`]).
    starved: bool,
    /// Deliveries given up on: datagrams a client's port refused, and events
    /// a port refused for good.
    lost: Doubling,
}

impl SocketService {
    /// An empty socket table whose indices hash under `hash_key`.
    ///
    /// The key is the process's published one. It is an argument rather
    /// than read here so the table cannot silently fall back to an
    /// unkeyed hash: a peer picks the address and port half of every
    /// connection key, so the caller states what it is hashing under.
    #[must_use]
    pub fn new(hash_key: HashSeed) -> Self {
        let hasher = BuildSipHash13::with_seed(hash_key);
        Self {
            sockets: Vec::new(),
            by_id: HashMap::with_hasher(hasher),
            by_conn: HashMap::with_hasher(hasher),
            by_port: HashMap::with_hasher(hasher),
            owned: HashMap::with_hasher(hasher),
            watched: HashMap::with_hasher(hasher),
            bytes_total: 0,
            next_id: 0,
            port_assignments: 0,
            behind: Vec::new(),
            owed: Vec::new(),
            delivery_scratch: Vec::new(),
            segment: Vec::new(),
            links_seen: 0,
            retired_defence: ListenerStats::default(),
            starved: false,
            lost: Doubling::new(),
        }
    }

    /// Number of open sockets across all principals.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sockets.len()
    }

    /// The stack-wide TCP connection-defence totals (`stats:net/stack/…`):
    /// every live listener's counters plus those of the listeners that have
    /// closed, so each figure is monotonic over the life of the boot and a
    /// flood stays visible after its target socket goes away.
    #[must_use]
    pub fn defence_counters(&self) -> NetStackDefenceCounters {
        let total = self
            .sockets
            .iter()
            .filter_map(|entry| match &entry.proto {
                Proto::Listen(listening) => Some(listening.listener.stats()),
                _ => None,
            })
            .fold(self.retired_defence, fold_defence);
        NetStackDefenceCounters {
            half_open_started: total.half_open_started,
            syn_cookies_sent: total.cookies_sent,
            syn_cookies_accepted: total.cookies_accepted,
            syn_cookies_rejected: total.cookies_rejected,
            accepted: total.accepted,
            accept_overflow: total.accept_overflow,
            half_open_expired: total.half_open_expired,
            resets_sent: total.resets_sent,
        }
    }

    /// Whether the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sockets.is_empty()
    }

    /// Snapshot the open sockets as wire records for the `ss`/`netstat`
    /// listing query, starting at `offset` and returning at most `limit`.
    ///
    /// A read-only diagnostic: it derives each socket's protocol, state,
    /// local/peer addresses, owning pid, and queue depths without touching
    /// any connection. Serving it is gated on `CAP_SYSINFO_GLOBAL` at the
    /// sysinfo broker; the table order is stable within a page.
    #[must_use]
    pub fn socket_records(&self, offset: u32, limit: u16) -> Vec<NetSocketRecord> {
        self.sockets
            .iter()
            .filter_map(SocketEntry::to_record)
            .skip(offset as usize)
            .take(limit as usize)
            .collect()
    }

    /// Serve one `netsock-v1` control-plane request on behalf of `caller`.
    ///
    /// Enforces `CAP_NET` against the caller's attested origin **before
    /// any state is touched**, decodes the [`SocketRequest`], routes it by
    /// the target socket's transport, writes the encoded reply into
    /// `response`, and returns the reply length plus any frames to
    /// transmit. Fails closed with a typed [`Errno`] on any malformed
    /// frame, missing capability, unowned handle, full quota, or refused
    /// operation.
    ///
    /// # Errors
    ///
    /// See the per-operation helpers; every refusal is typed and audited.
    #[allow(clippy::too_many_arguments)]
    pub fn serve(
        &mut self,
        interfaces: &mut Netstack,
        caller: &Caller,
        audit: &dyn Sink,
        entropy: &mut dyn FnMut() -> u32,
        request: &[u8],
        response: &mut [u8],
        now: Duration64,
    ) -> Result<SocketReply, Errno> {
        let decoded = match SocketRequest::from_bytes(request) {
            Ok(decoded) => decoded,
            Err(err) => {
                emit(
                    audit,
                    Level::Warn,
                    events::SOCKET_MALFORMED,
                    "socket request rejected: frame decode failed",
                    &[],
                );
                return Err(err);
            }
        };
        if !caller.capabilities().holds(CapabilityId::NET) {
            emit(
                audit,
                Level::Warn,
                events::SOCKET_DENIED,
                "socket request denied: caller lacks CAP_NET",
                &[op_field(&decoded)],
            );
            return Err(Errno::PermissionDenied);
        }
        let owner = caller.origin().proc_id();
        // Two structural witnesses of a change to the broadcast-consumer
        // ports, so no operation has to remember to announce one: every port
        // is assigned through `assign_port`, and every socket removal
        // shortens the table. A fresh socket lengthens it with no port yet,
        // which the set comparison below then finds unchanged.
        let assignments = self.port_assignments;
        let population = self.sockets.len();
        let held_any = self.owned.get(&owner).is_some();
        let mut result = self.dispatch(
            interfaces, caller, audit, entropy, decoded, owner, response, now,
        );
        if let Ok(reply) = &mut result {
            if !held_any && self.owned.get(&owner).is_some() {
                reply.watch = Some(owner);
            }
        }
        if self.port_assignments != assignments || self.sockets.len() != population {
            interfaces.publish_datagram_ports(broadcast_consumer_ports(&self.sockets));
        }
        #[cfg(test)]
        self.assert_indices_agree();
        result
    }

    /// Refuse, audited, what the caller may not ask whatever it names: the
    /// discovery ports and groups are the discovery service's, a discovery
    /// datagram goes out only by a link whose posture lets discovery speak,
    /// and a well-known local port needs its own capability, so no process
    /// squats one to impersonate a system service.
    fn gate(
        interfaces: &Netstack,
        caller: &Caller,
        audit: &dyn Sink,
        decoded: &SocketRequest<'_>,
    ) -> Result<(), Errno> {
        let refusal = match *decoded {
            _ if claims_discovery(decoded) && !is_discovery(caller) => Some(
                "socket request denied: the multicast DNS and WS-Discovery ports and groups are reserved to the discovery service",
            ),
            SocketRequest::Send {
                dest: Some(dest),
                interface,
                ..
            } if is_discovery_group(dest)
                && !interface
                    .and_then(|name| interfaces.interface(name))
                    .is_some_and(|iface| iface.discovery() != DiscoveryPosture::Off) =>
            {
                Some("socket send denied: a discovery datagram must name an interface discovery is on for")
            }
            SocketRequest::Bind { local, .. }
                if local.port != 0
                    && local.port <= SOCKET_PRIVILEGED_PORT_MAX
                    && !caller
                        .capabilities()
                        .holds(CapabilityId::NET_BIND_PRIVILEGED) =>
            {
                Some("socket bind denied: privileged port needs CAP_NET_BIND_PRIVILEGED")
            }
            _ => None,
        };
        let Some(message) = refusal else {
            return Ok(());
        };
        emit(
            audit,
            Level::Warn,
            events::SOCKET_DENIED,
            message,
            &[op_field(decoded)],
        );
        Err(Errno::PermissionDenied)
    }

    /// The one dispatch arm per socket operation, once [`Self::gate`] admits
    /// it.
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        interfaces: &mut Netstack,
        caller: &Caller,
        audit: &dyn Sink,
        entropy: &mut dyn FnMut() -> u32,
        decoded: SocketRequest<'_>,
        owner: ProcId,
        response: &mut [u8],
        now: Duration64,
    ) -> Result<SocketReply, Errno> {
        Self::gate(interfaces, caller, audit, &decoded)?;
        match decoded {
            SocketRequest::Socket {
                family,
                sock_type,
                deliver_port,
            } => self.open(
                interfaces,
                caller,
                audit,
                family,
                sock_type,
                deliver_port,
                response,
            ),
            SocketRequest::Bind { socket, local } => {
                self.bind(interfaces, entropy, owner, socket, local, response)
            }
            SocketRequest::Connect {
                socket,
                peer,
                interface,
            } => self.connect(
                interfaces, entropy, owner, socket, peer, interface, now, response,
            ),
            SocketRequest::Send {
                socket,
                dest,
                interface,
                payload,
            } => self.send(
                interfaces, entropy, audit, owner, socket, dest, interface, payload, now, response,
            ),
            SocketRequest::Close { socket } => self.close(interfaces, owner, socket, now, response),
            SocketRequest::Shutdown { socket, how } => {
                self.shutdown(interfaces, owner, socket, how, now, response)
            }
            SocketRequest::JoinMulticast { socket, group } => {
                self.join(interfaces, owner, socket, group, now, response)
            }
            SocketRequest::LeaveMulticast { socket, group } => {
                self.leave(interfaces, owner, socket, group, now, response)
            }
            SocketRequest::Listen { socket } => {
                self.listen(interfaces, audit, owner, socket, response)
            }
            SocketRequest::Accept {
                socket,
                deliver_port,
            } => self.accept_socket(caller, audit, socket, deliver_port, response),
            SocketRequest::SendEcho {
                socket,
                dest,
                interface,
                sequence,
                hop_limit,
                payload,
            } => self.send_echo(
                interfaces, entropy, audit, owner, socket, dest, interface, sequence, hop_limit,
                payload, now, response,
            ),
            SocketRequest::Watch {
                owner: watched,
                endpoint,
                sock_type,
                deliver_port,
            } => self.watch(
                interfaces,
                caller,
                audit,
                watched,
                endpoint,
                sock_type,
                deliver_port,
                response,
            ),
        }
    }

    /// Watch the socket `watched` serves `endpoint`'s port from, as
    /// [`SocketRequest::Watch`] describes; the caller is the discovery
    /// service, checked before this is reached.
    #[allow(
        clippy::too_many_arguments,
        reason = "the dispatcher's shared context plus the request's own fields, each used once"
    )]
    fn watch(
        &mut self,
        interfaces: &Netstack,
        caller: &Caller,
        audit: &dyn Sink,
        watched: ProcId,
        endpoint: SocketAddr,
        sock_type: SocketType,
        deliver_port: u64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let owner = caller.origin().proc_id();
        if deliver_port == 0 {
            return refuse(
                audit,
                "socket watch refused: zero delivery port",
                Errno::OutOfRange,
            );
        }
        if !caller.owns_port(deliver_port) {
            return refuse(
                audit,
                "socket watch denied: delivery port not the caller's",
                Errno::PermissionDenied,
            );
        }
        // Only what the endpoint's port actually reaches, and only the
        // process named: anything else is the same not-found, so the answer
        // says nothing of whose a port is.
        let target = self
            .demux_index(endpoint.family, endpoint.port)
            .map(|index| &self.sockets[index])
            .filter(|target| {
                target.owner == watched
                    && match (&target.proto, sock_type) {
                        (Proto::Listen(_), SocketType::Stream) => true,
                        (Proto::Datagram(dg), SocketType::Datagram) => dg.peer.is_none(),
                        _ => false,
                    }
            })
            .ok_or(Errno::NotFound)?;
        let (target_id, local) = (
            target.id,
            SocketAddr {
                family: target.family,
                addr: target.local_addr,
                port: target.local_port,
            },
        );
        if self.watched.contains_key(&target_id) {
            return Err(Errno::AlreadyExists);
        }
        if self.budget_exhausted(&interfaces.settings(), owner) {
            return refuse(
                audit,
                "socket watch refused: socket memory budget exhausted",
                Errno::LimitExceeded,
            );
        }
        self.watched
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        let id = self.alloc_id();
        self.insert_entry(SocketEntry {
            id,
            owner,
            owner_pid: caller.origin().pid(),
            deliver_port,
            family: endpoint.family,
            local_addr: [0u8; 16],
            local_port: 0,
            accounted_bytes: 0,
            owed_at: None,
            proto: Proto::Watch(WatchState {
                target: Some(target_id),
                told: false,
            }),
        })?;
        // Reserved above, so the row goes in.
        let _ = self.watched.try_insert(target_id, id);
        emit(
            audit,
            Level::Info,
            events::SOCKET_WATCHED,
            "socket watched",
            &[],
        );
        let len = encode_watch_reply(Ok(WatchedEndpoint { watch: id, local }), response)?;
        Ok(SocketReply {
            len,
            tx: Vec::new(),
            watch: None,
        })
    }

    /// Tell the watch `watch` that the socket it watches has ended.
    fn release(&mut self, watch: SocketId) {
        let Some(&index) = self.by_id.get(&watch) else {
            return;
        };
        if let Proto::Watch(state) = &mut self.sockets[index].proto {
            state.target = None;
            self.owe(index);
        }
    }

    /// Open a socket of the requested transport, accounting it against the
    /// caller's quota and the global table. An ICMP-echo (raw) socket is a
    /// further gate beyond `CAP_NET`: forging or observing ICMP is raw-frame
    /// authority, so opening one requires `CAP_NET_RAW` (fail closed, audited).
    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        interfaces: &Netstack,
        caller: &Caller,
        audit: &dyn Sink,
        family: NetAddrFamily,
        sock_type: SocketType,
        deliver_port: u64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        // A family the stack-wide policy has disabled (`net.ipv4.enabled`
        // / `net.ipv6.enabled`) binds no address and answers nothing, so
        // a socket for it can never carry traffic: refuse the open up
        // front (fail closed, audited) rather than hand back a dead
        // handle.
        let settings = interfaces.settings();
        let family_enabled = match family {
            NetAddrFamily::V4 => settings.ipv4_enabled,
            NetAddrFamily::V6 => settings.ipv6_enabled,
        };
        if !family_enabled {
            return refuse(
                audit,
                "socket open denied: address family administratively disabled",
                Errno::NotSupported,
            );
        }
        if sock_type == SocketType::IcmpEcho && !caller.capabilities().holds(CapabilityId::NET_RAW)
        {
            return refuse(
                audit,
                "socket open denied: ICMP echo socket needs CAP_NET_RAW",
                Errno::PermissionDenied,
            );
        }
        let owner = caller.origin().proc_id();
        let owner_pid = caller.origin().pid();
        if deliver_port == 0 {
            return refuse(
                audit,
                "socket open refused: zero delivery port",
                Errno::OutOfRange,
            );
        }
        // Posted with this service's identity, a socket's events must never
        // land in a mailbox its owner cannot drain.
        if !caller.owns_port(deliver_port) {
            return refuse(
                audit,
                "socket open denied: delivery port not the caller's",
                Errno::PermissionDenied,
            );
        }
        if self.budget_exhausted(&settings, owner) {
            return refuse(
                audit,
                "socket open refused: socket memory budget exhausted",
                Errno::LimitExceeded,
            );
        }
        let proto = match sock_type {
            SocketType::IcmpEcho => Proto::Echo(EchoState { peer: None }),
            SocketType::Datagram => Proto::Datagram(DatagramState {
                peer: None,
                groups: Vec::new(),
                told: Vec::new(),
                listed: false,
            }),
            SocketType::Stream => Proto::Stream(None),
        };
        let id = self.alloc_id();
        self.insert_entry(SocketEntry {
            id,
            owner,
            owner_pid,
            deliver_port,
            family,
            local_addr: [0u8; 16],
            local_port: 0,
            accounted_bytes: 0,
            owed_at: None,
            proto,
        })?;
        emit(
            audit,
            Level::Debug,
            events::SOCKET_OPENED,
            "socket opened",
            &[
                Field {
                    key: "type",
                    value: FieldValue::Str(type_name(sock_type)),
                },
                family_field(family),
            ],
        );
        let len = encode_socket_reply(Ok(id), response)?;
        Ok(SocketReply {
            len,
            tx: Vec::new(),
            watch: None,
        })
    }

    /// Bind a socket to a local address and port, drawing an ephemeral
    /// port when the request asks for `0`. Applies to both transports.
    fn bind(
        &mut self,
        interfaces: &Netstack,
        entropy: &mut dyn FnMut() -> u32,
        owner: ProcId,
        socket: SocketId,
        local: SocketAddr,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        // A watch holds no port.
        if local.family != self.sockets[index].family
            || matches!(self.sockets[index].proto, Proto::Watch(_))
        {
            return Err(Errno::OutOfRange);
        }
        // A socket already carrying a local port is not re-bound. Moving
        // one would strand the port it holds and, for a connected socket,
        // silently cut its inbound traffic adrift from the four-tuple it
        // is reached by.
        if self.sockets[index].local_port != 0 {
            return Err(Errno::AlreadyExists);
        }
        if local.addr != [0u8; 16] && !interfaces.has_local_address(local.family, local.addr) {
            return Err(Errno::AddressUnavailable);
        }
        self.reserve_index_rows()?;
        let port = self.assign_port(entropy, local.family, local.port)?;
        self.unindex_entry(index);
        let entry = &mut self.sockets[index];
        entry.local_addr = local.addr;
        entry.local_port = port;
        self.index_entry(index);
        let len = encode_bind_reply(Ok(port), response)?;
        Ok(SocketReply {
            len,
            tx: Vec::new(),
            watch: None,
        })
    }

    /// Set a datagram or echo socket's default peer, or actively open a
    /// stream connection to `peer` over `interface` when one is named.
    ///
    /// A datagram socket's unicast peer that nothing routes to is refused, so
    /// a connect asks whether the machine can reach an address without
    /// sending anything there. An echo socket's is not: a probe waits for the
    /// network to come up, and each send says whether it has.
    #[allow(
        clippy::too_many_arguments,
        reason = "the dispatcher's shared context plus the request's own fields, each used once"
    )]
    fn connect(
        &mut self,
        interfaces: &mut Netstack,
        entropy: &mut dyn FnMut() -> u32,
        owner: ProcId,
        socket: SocketId,
        peer: SocketAddr,
        interface: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        if peer.family != self.sockets[index].family {
            return Err(Errno::OutOfRange);
        }
        // A datagram names its link per send, not once for its peer.
        if interface.is_some() && !matches!(self.sockets[index].proto, Proto::Stream(None)) {
            return Err(Errno::OutOfRange);
        }
        match self.sockets[index].proto {
            Proto::Datagram(_) => {
                let dest = ip_of(peer);
                if is_unicast(dest) && !interfaces.reaches(dest, now) {
                    return Err(Errno::NetworkUnreachable);
                }
                self.ensure_local_port(entropy, index)?;
                if let Proto::Datagram(dg) = &mut self.sockets[index].proto {
                    dg.peer = Some(peer);
                }
                status_reply(response)
            }
            Proto::Stream(Some(_)) => Err(Errno::AlreadyExists),
            // A passive listener cannot actively open a connection: it is
            // in the wrong state for a connect, not a duplicate of one; a
            // watch carries no traffic at all.
            Proto::Listen(_) | Proto::Watch(_) => Err(Errno::OutOfRange),
            Proto::Stream(None) => {
                self.connect_stream(interfaces, entropy, index, peer, interface, now, response)
            }
            Proto::Echo(_) => {
                // An echo socket's default peer is an address only; ICMP has
                // no port, so a non-zero port is a malformed connect.
                if peer.port != 0 {
                    return Err(Errno::OutOfRange);
                }
                // Assign the stack-owned ICMP identifier now (its lifetime
                // is the socket's), so it is stable across every send.
                self.ensure_local_port(entropy, index)?;
                if let Proto::Echo(echo) = &mut self.sockets[index].proto {
                    echo.peer = Some(peer);
                }
                status_reply(response)
            }
        }
    }

    /// Send a datagram, or enqueue bytes onto a stream's send buffer.
    #[allow(clippy::too_many_arguments)]
    fn send(
        &mut self,
        interfaces: &mut Netstack,
        entropy: &mut dyn FnMut() -> u32,
        audit: &dyn Sink,
        owner: ProcId,
        socket: SocketId,
        dest: Option<SocketAddr>,
        interface: Option<[u8; IF_NAME_LEN]>,
        payload: &[u8],
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        match self.sockets[index].proto {
            Proto::Datagram(_) => self.send_datagram(
                interfaces, entropy, audit, index, dest, interface, payload, now, response,
            ),
            Proto::Stream(_) => {
                // A connected stream has no per-datagram destination, and
                // is bound to its egress for life.
                if dest.is_some() || interface.is_some() {
                    return Err(Errno::OutOfRange);
                }
                self.send_stream(interfaces, index, payload, now, response)
            }
            // A listening socket is passive: it originates no data. The
            // client sends on the accepted child sockets instead.
            Proto::Listen(_) => Err(Errno::NotConnected),
            // An echo socket sends only through the dedicated `SendEcho`
            // operation (which carries the sequence number); a plain
            // datagram `send` on it is malformed, as on a watch.
            Proto::Echo(_) | Proto::Watch(_) => Err(Errno::OutOfRange),
        }
    }

    /// Close a socket. A datagram socket is released at once (leaving its
    /// groups); a connected stream begins an orderly teardown (FIN) and is
    /// reaped in the background once fully closed.
    fn close(
        &mut self,
        interfaces: &mut Netstack,
        owner: ProcId,
        socket: SocketId,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        let mut tx = interfaces.batch();
        if matches!(self.sockets[index].proto, Proto::Stream(Some(_))) {
            self.release_holder(index, Holder::Closed);
            if let Proto::Stream(Some(conn)) = &mut self.sockets[index].proto {
                let _ = conn.tcb.close(now);
            }
            self.settle_stream(index);
            // The connection lingers until teardown completes (the FIN is
            // retransmitted and TIME-WAIT observed in the background); it
            // is reaped once fully closed.
            self.pump_stream(interfaces, index, now, &mut tx);
            self.reap_if_done(index);
        } else if matches!(self.sockets[index].proto, Proto::Listen(_)) {
            // Closing a listener drops it and abandons every connection it
            // had completed but the client never accepted — its queue: the
            // client is walking away from the port, so those connections
            // have no owner to serve them.
            let mut abandoned = None;
            // Keep its defence totals: the stack-wide counters must not
            // fall when a listener goes away.
            if let Proto::Listen(listening) = &self.sockets[index].proto {
                abandoned = listening.oldest;
                self.retired_defence =
                    fold_defence(self.retired_defence, listening.listener.stats());
            }
            self.remove_at(index);
            while let Some(child) = abandoned.and_then(|id| self.by_id.get(&id).copied()) {
                abandoned = match &self.sockets[child].proto {
                    Proto::Stream(Some(conn)) => match conn.holder {
                        Holder::Pending { later, .. } => later,
                        Holder::Client | Holder::Closed => None,
                    },
                    _ => None,
                };
                self.remove_at(child);
            }
        } else {
            let family = self.sockets[index].family;
            let groups = match &mut self.sockets[index].proto {
                Proto::Datagram(dg) => core::mem::take(&mut dg.groups),
                _ => Vec::new(),
            };
            for group in &groups {
                let ip = ip_from_parts(family, *group);
                let left = interfaces.leave_multicast_all(ip, now);
                interfaces.merge_batch(&mut tx, left);
            }
            self.remove_at(index);
        }
        let len = status_reply(response)?.len;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Half-close one or both directions of a connected stream socket,
    /// keeping the handle (POSIX `shutdown`).
    ///
    /// Shutting the write direction down queues a FIN behind the buffered
    /// data and flushes it, but — unlike [`close`](Self::close) — leaves the
    /// socket alive and delivering, so the client reads the peer's response
    /// and its eventual end-of-stream. Repeating a direction already shut
    /// down succeeds, as POSIX requires.
    fn shutdown(
        &mut self,
        interfaces: &mut Netstack,
        owner: ProcId,
        socket: SocketId,
        how: ShutdownHow,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        match &mut self.sockets[index].proto {
            Proto::Stream(Some(conn)) => {
                if how.closes_read() {
                    conn.read_shutdown = true;
                }
                // A FIN already queued means the write side is closed: say so
                // rather than letting the engine refuse a repeat.
                if how.closes_write() && !conn.tcb.send_closed() {
                    conn.tcb.close(now).map_err(|_| Errno::NotConnected)?;
                }
            }
            // A listener has no connection to half-close, and an unconnected
            // stream socket has none yet.
            Proto::Stream(None) | Proto::Listen(_) => return Err(Errno::NotConnected),
            // A half-close is a FIN, which only TCP has.
            Proto::Datagram(_) | Proto::Echo(_) | Proto::Watch(_) => return Err(Errno::OutOfRange),
        }
        let discarded = self.settle_stream(index);
        let mut tx = FrameBatch::new();
        if how.closes_write() || discarded {
            tx = interfaces.batch();
            self.pump_stream(interfaces, index, now, &mut tx);
        }
        let len = status_reply(response)?.len;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Make a bound stream socket passive (LISTEN): it accepts inbound
    /// connections on its bound local port instead of originating one.
    ///
    /// The socket must be a bound, not-yet-connected stream socket. The
    /// privileged-port check was applied at [`bind`](Self::bind) time.
    fn listen(
        &mut self,
        interfaces: &Netstack,
        audit: &dyn Sink,
        owner: ProcId,
        socket: SocketId,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        // Only an unconnected stream socket can be made to listen.
        if !matches!(self.sockets[index].proto, Proto::Stream(None)) {
            return refuse(
                audit,
                "socket listen refused: not an unconnected stream socket",
                Errno::OutOfRange,
            );
        }
        if self.sockets[index].local_port == 0 {
            return refuse(
                audit,
                "socket listen refused: socket not bound to a local port",
                Errno::AddressUnavailable,
            );
        }
        let local_port = self.sockets[index].local_port;
        // A listener holds completed connections that only remote peers
        // decide the arrival of, so both the window each is given and how
        // many may wait at once come out of the owner's remaining share. A
        // share with no room for a workable connection is a listener that
        // could not serve one.
        let settings = interfaces.settings();
        // The queue takes a slice of the share rather than all that is
        // left: its slots are memory reserved for connections nobody has
        // accepted yet, and reserving the lot would leave nothing for the
        // ones the client does accept.
        let allowance =
            self.remaining_allowance(&settings, owner) / CONNECTION_BUFFER_SHARE_DIVISOR;
        let Some(config) = listen_config(settings, allowance) else {
            return refuse(
                audit,
                "socket listen refused: socket memory budget exhausted",
                Errno::LimitExceeded,
            );
        };
        self.unindex_entry(index);
        self.sockets[index].proto = Proto::Listen(Box::new(Listening {
            listener: Listener::new(local_port, config),
            oldest: None,
            newest: None,
        }));
        self.index_entry(index);
        self.reaccount(index);
        emit(
            audit,
            Level::Info,
            events::SOCKET_LISTENING,
            "socket listening",
            &[],
        );
        status_reply(response)
    }

    /// Claim the next established connection queued on a listening socket:
    /// find the oldest connection the listener has completed but the client
    /// has not yet taken (an unaccepted child stream socket on the same
    /// port), rebind it to the caller-supplied delivery port, mark it
    /// claimed, and hand back its new [`SocketId`]. What the connection
    /// already holds is owed to that port from now on.
    ///
    /// Replies [`Errno::WouldBlock`] when no connection is ready (the client
    /// waits for the next [`Accepted`](SocketStreamEvent::Accepted) event).
    fn accept_socket(
        &mut self,
        caller: &Caller,
        audit: &dyn Sink,
        socket: SocketId,
        deliver_port: u64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        if deliver_port == 0 {
            return refuse(
                audit,
                "socket accept refused: zero delivery port",
                Errno::OutOfRange,
            );
        }
        if !caller.owns_port(deliver_port) {
            return refuse(
                audit,
                "socket accept denied: delivery port not the caller's",
                Errno::PermissionDenied,
            );
        }
        let owner = caller.origin().proc_id();
        let lindex = self.owned_index(owner, socket)?;
        if !matches!(self.sockets[lindex].proto, Proto::Listen(_)) {
            return refuse(
                audit,
                "socket accept refused: not a listening socket",
                Errno::OutOfRange,
            );
        }
        // The oldest child this listener completed and nobody has accepted.
        let Some(child) = self.oldest_pending(lindex) else {
            // Nothing ready — a non-error "try again" the client waits on.
            return Err(Errno::WouldBlock);
        };
        let child_id = self.sockets[child].id;
        let Proto::Stream(Some(conn)) = &self.sockets[child].proto else {
            return Err(Errno::NotConnected);
        };
        let peer = conn.peer;
        let local = SocketAddr {
            family: self.sockets[child].family,
            addr: self.sockets[child].local_addr,
            port: self.sockets[child].local_port,
        };
        self.sockets[child].deliver_port = deliver_port;
        self.release_holder(child, Holder::Client);
        emit(
            audit,
            Level::Debug,
            events::SOCKET_ACCEPTED,
            "socket connection accepted",
            &[],
        );
        // Whatever the connection already holds (the one-shot Connected,
        // buffered received bytes, a close it already saw) is owed now that
        // it has an owner and a delivery port.
        self.settle_stream(child);
        let accepted = AcceptedConnection {
            socket: child_id,
            peer,
            local,
        };
        let len = encode_accept_reply(Ok(accepted), response)?;
        Ok(SocketReply {
            len,
            tx: FrameBatch::default(),
            watch: None,
        })
    }
}

impl SocketService {
    /// Send one datagram from a datagram socket, implicitly binding an
    /// ephemeral local port on first send.
    #[allow(clippy::too_many_arguments)]
    fn send_datagram(
        &mut self,
        interfaces: &mut Netstack,
        entropy: &mut dyn FnMut() -> u32,
        audit: &dyn Sink,
        index: usize,
        dest: Option<SocketAddr>,
        interface: Option<[u8; IF_NAME_LEN]>,
        payload: &[u8],
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let family = self.sockets[index].family;
        let peer = match &self.sockets[index].proto {
            Proto::Datagram(dg) => dg.peer,
            Proto::Stream(_) | Proto::Listen(_) | Proto::Echo(_) | Proto::Watch(_) => None,
        };
        let Some(target) = dest.or(peer) else {
            return refuse(
                audit,
                "socket send refused: not connected",
                Errno::NotConnected,
            );
        };
        if target.family != family {
            return Err(Errno::OutOfRange);
        }
        let source_port = self.ensure_local_port(entropy, index)?;
        match interfaces.originate(
            ip_of(target),
            source_port,
            target.port,
            payload,
            interface,
            now,
        ) {
            Ok(tx) => {
                let len = status_reply(response)?.len;
                Ok(SocketReply {
                    len,
                    tx,
                    watch: None,
                })
            }
            Err(err) => unsent(audit, "datagram not sent", family, err),
        }
    }

    /// Send one ICMP/`ICMPv6` echo request from an echo socket, assigning
    /// the socket's stack-owned ICMP identifier on first use. The caller
    /// chooses the `sequence`; the identifier is never caller-controlled, so
    /// a socket only ever receives replies to its own requests.
    #[allow(
        clippy::too_many_arguments,
        reason = "the dispatcher's shared context plus the request's own fields, each used once"
    )]
    fn send_echo(
        &mut self,
        interfaces: &mut Netstack,
        entropy: &mut dyn FnMut() -> u32,
        audit: &dyn Sink,
        owner: ProcId,
        socket: SocketId,
        dest: Option<SocketAddr>,
        interface: Option<[u8; IF_NAME_LEN]>,
        sequence: u16,
        hop_limit: Option<core::num::NonZeroU8>,
        payload: &[u8],
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        let family = self.sockets[index].family;
        let peer = match &self.sockets[index].proto {
            Proto::Echo(echo) => echo.peer,
            // A non-echo socket cannot originate an echo request.
            Proto::Datagram(_) | Proto::Stream(_) | Proto::Listen(_) | Proto::Watch(_) => {
                return Err(Errno::OutOfRange)
            }
        };
        let Some(target) = dest.or(peer) else {
            return refuse(
                audit,
                "socket echo refused: not connected",
                Errno::NotConnected,
            );
        };
        if target.family != family {
            return Err(Errno::OutOfRange);
        }
        // The identifier is the socket's globally-unique local id; assign
        // it on first send so replies demux to exactly this socket.
        let identifier = self.ensure_local_port(entropy, index)?;
        let probe = EchoProbe {
            dest: ip_of(target),
            identifier,
            sequence,
            hop_limit,
            payload,
        };
        match interfaces.originate_echo(&probe, interface, now) {
            Ok(tx) => {
                let len = status_reply(response)?.len;
                Ok(SocketReply {
                    len,
                    tx,
                    watch: None,
                })
            }
            Err(err) => unsent(audit, "echo request not sent", family, err),
        }
    }

    /// Actively open a stream connection: draw a CSPRNG ISN, build the
    /// [`Tcb`], choose the egress interface by originating the SYN, and
    /// record the connection. The socket stays unconnected (and the client
    /// may retry) if no interface can reach the peer.
    #[allow(
        clippy::too_many_arguments,
        reason = "the dispatcher's shared context plus the request's own fields, each used once"
    )]
    fn connect_stream(
        &mut self,
        interfaces: &mut Netstack,
        entropy: &mut dyn FnMut() -> u32,
        index: usize,
        peer: SocketAddr,
        interface: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let local_port = self.ensure_local_port(entropy, index)?;
        self.reserve_index_rows()?;
        let dest = ip_of(peer);
        // Bind the egress interface and learn its effective MSS for this
        // family *before* building the TCB, so the SYN advertises — and the
        // connection segments to — a size that fits the link (RFC 6691).
        // The stack stays unconnected (the client may retry) when no
        // interface can reach the peer.
        let (iface, local_mss) = interfaces.egress_mss_for(dest, interface, now)?;
        // The connection keeps the address it opens from for its life: a
        // socket bound to one keeps that, any other takes the interface's
        // choice for the peer now.
        let (family, bound) = (self.sockets[index].family, self.sockets[index].local_addr);
        let source = if bound == [0u8; 16] {
            interfaces
                .source_on(iface, dest)
                .ok_or(Errno::NetworkUnreachable)?
        } else {
            ip_from_parts(family, bound)
        };
        // Size the connection's buffers out of what is left of the owner's
        // share, so the ceilings handed out cannot sum past it. Too little
        // left to carry data is the point at which the stack refuses,
        // rather than admitting a connection it would cripple.
        let owner = self.sockets[index].owner;
        let remaining = self.remaining_allowance(&interfaces.settings(), owner);
        let Some(buffer) = NetworkSettings::connection_buffer_bytes(remaining) else {
            return Err(Errno::LimitExceeded);
        };
        // The ISN and the timestamp offset are CSPRNG draws (the engine makes
        // no randomness).
        let iss = entropy();
        let config = TcpConfig {
            timestamp_offset: entropy(),
            local_mss,
            send_buffer: buffer,
            receive_buffer: buffer,
            // Enable segmentation offload when the egress device negotiated
            // it (0 keeps the connection per-MSS).
            tso_max_payload: interfaces.tso_max_payload_on(iface),
            // Probe an idle peer only when the stack-wide `net.tcp.keepalive`
            // policy is enabled (off by default, RFC 1122 §4.2.3.6).
            enable_keepalive: interfaces.settings().tcp_keepalive,
            // Negotiate RFC 3168 ECN only when the stack-wide `net.tcp.ecn`
            // policy is enabled (off by default; connections stay Not-ECT).
            enable_ecn: interfaces.settings().tcp_ecn,
            ..TcpConfig::default()
        };
        let tcb = Tcb::connect(config, local_port, peer.port, iss, now);
        // The socket becomes reachable by its four-tuple here, so it is
        // re-indexed rather than merely mutated.
        self.unindex_entry(index);
        self.sockets[index].local_addr = address_parts(source).1;
        self.sockets[index].proto = Proto::Stream(Some(Box::new(StreamConn {
            tcb,
            peer,
            iface,
            notified: Notified::Nothing,
            holder: Holder::Client,
            read_shutdown: false,
            room_owed: false,
        })));
        self.index_entry(index);
        self.reaccount(index);
        // The SYN leaves by the path every other stream segment takes.
        let mut tx = interfaces.batch();
        self.pump_stream(interfaces, index, now, &mut tx);
        let len = status_reply(response)?.len;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Enqueue bytes onto a stream's send buffer (accepting as many as the
    /// bounded buffer holds) and pump the resulting segments.
    fn send_stream(
        &mut self,
        interfaces: &mut Netstack,
        index: usize,
        payload: &[u8],
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let accepted = match &mut self.sockets[index].proto {
            Proto::Stream(Some(conn)) => match conn.tcb.send(payload) {
                Ok(n) => {
                    conn.room_owed |= n < payload.len();
                    n
                }
                // The connection has closed or reset: no more may be sent.
                Err(_) => return Err(Errno::NotConnected),
            },
            _ => return Err(Errno::NotConnected),
        };
        let mut tx = interfaces.batch();
        self.pump_stream(interfaces, index, now, &mut tx);
        let accepted = u32::try_from(accepted).unwrap_or(u32::MAX);
        let len = encode_send_reply(Ok(accepted), response)?;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Send a connected stream's outbound segments through its bound
    /// interface, adding their frames to `tx` tagged by the channel they
    /// leave by. Each is built as the connection hands it over, from the
    /// connection's own bytes.
    fn pump_stream(
        &mut self,
        interfaces: &mut Netstack,
        index: usize,
        now: Duration64,
        tx: &mut FrameBatch,
    ) {
        let Self {
            sockets, segment, ..
        } = self;
        let entry = &mut sockets[index];
        let source = ip_from_parts(entry.family, entry.local_addr);
        let Proto::Stream(Some(conn)) = &mut entry.proto else {
            return;
        };
        let (iface, dest) = (conn.iface, ip_of(conn.peer));
        let mut unheld = false;
        conn.tcb.poll_transmit(now, segment, |out| {
            let sent = interfaces.send_tcp_on(
                iface,
                source,
                dest,
                &out.meta,
                out.payload,
                out.gso_size,
                out.ecn,
                now,
                tx,
            );
            unheld |= sent == Err(Errno::AddressUnavailable);
            true
        });
        // An address the interface let go is never held again by this
        // connection: it ends now rather than when its retransmissions lapse.
        if unheld {
            conn.tcb.abort(now);
            self.settle_stream(index);
        }
    }

    /// Feed one inbound TCP segment (already checksum-verified by the
    /// engine) to the socket its four-tuple names, driving the resulting
    /// egress segments and client-visible stream events.
    ///
    /// The segment is routed to, in order: an established connection
    /// (active or an accepted child) matching the full four-tuple; else a
    /// passive listener on the destination port, which demultiplexes it
    /// (SYN handshake, SYN-cookie validation, or RST). `secret`
    /// authenticates SYN cookies. A segment matching neither is dropped.
    /// It never panics and returns bounded output.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn on_tcp_segment(
        &mut self,
        interfaces: &mut Netstack,
        arrival: [u8; IF_NAME_LEN],
        source: IpAddr,
        destination: IpAddr,
        ecn: Ecn,
        segment: &[u8],
        now: Duration64,
        secret: &dyn CookieSecret,
    ) -> StreamIo {
        let pseudo = pseudo_for(source, destination);
        // The engine verified the checksum before surfacing the segment.
        let Some(seg) = TcpSegment::parse_with(pseudo, segment, ChecksumCheck::Validated) else {
            return StreamIo::default();
        };
        let (fam, src_bytes) = address_parts(source);
        let (dst_port, src_port) = (seg.destination_port, seg.source_port);
        // 1. An established connection (active open, or a child accepted off
        //    a listener) claims the segment by its full four-tuple.
        let key = ConnKey {
            family: fam,
            local_port: dst_port,
            peer_addr: src_bytes,
            peer_port: src_port,
            zone: zone_of(source, arrival),
        };
        if let Some(index) = self
            .by_conn
            .get(&key)
            .and_then(|id| self.by_id.get(id))
            .copied()
        {
            if let Proto::Stream(Some(conn)) = &mut self.sockets[index].proto {
                conn.tcb.on_segment(&seg, ecn, now);
            }
            self.settle_stream(index);
            let mut tx = interfaces.batch();
            self.pump_stream(interfaces, index, now, &mut tx);
            self.reap_if_done(index);
            #[cfg(test)]
            self.assert_indices_agree();
            return StreamIo {
                tx,
                cookies_engaged: false,
            };
        }
        // 2. A passive listener on the destination port demultiplexes it.
        if let Some(lindex) = self.demux_index(fam, dst_port) {
            let entry = &self.sockets[lindex];
            if entry.family == fam && matches!(&entry.proto, Proto::Listen(_)) {
                let peer = Peer::arrived(source, src_port, arrival);
                let io =
                    self.drive_listener(interfaces, lindex, peer, destination, &seg, now, secret);
                #[cfg(test)]
                self.assert_indices_agree();
                return io;
            }
        }
        StreamIo::default()
    }

    /// Feed one inbound segment from `peer` to the listener at `lindex`,
    /// route the segments it emits (SYN-ACK, cookie SYN-ACK, RST) back to the
    /// peer, and drain any newly completed connection into a pending child
    /// socket. `destination` is the local address the segment arrived on.
    #[allow(clippy::too_many_arguments)]
    fn drive_listener(
        &mut self,
        interfaces: &mut Netstack,
        lindex: usize,
        peer: Peer,
        destination: IpAddr,
        seg: &TcpSegment<'_>,
        now: Duration64,
        secret: &dyn CookieSecret,
    ) -> StreamIo {
        let mut io = StreamIo {
            tx: interfaces.batch(),
            ..StreamIo::default()
        };
        if let Proto::Listen(listening) = &mut self.sockets[lindex].proto {
            let listener = &mut listening.listener;
            let before = listener.stats().cookies_sent;
            // A peer with no way home is sent nothing: the listener is
            // passive, and `advance` retransmits a SYN-ACK that was lost.
            let mut egress = None;
            listener.on_segment(destination, peer, seg, now, secret, |_peer, out| {
                let route = *egress.get_or_insert_with(|| {
                    interfaces
                        .egress_mss_for(peer.addr, peer.link, now)
                        .ok()
                        .map(|(iface, _mss)| iface)
                });
                if let Some(iface) = route {
                    let _ = interfaces.send_tcp_on(
                        iface,
                        destination,
                        peer.addr,
                        &out.meta,
                        out.payload,
                        out.gso_size,
                        out.ecn,
                        now,
                        &mut io.tx,
                    );
                }
                true
            });
            io.cookies_engaged = before == 0 && listener.stats().cookies_sent > 0;
        }
        self.drain_listener_accepts(interfaces, lindex, now);
        io
    }

    /// Advance a listener's timers (retransmit owed SYN-ACKs, expire stale
    /// half-open handshakes), sending each retransmitted segment back to its
    /// peer into `tx`.
    fn advance_listener(
        &mut self,
        interfaces: &mut Netstack,
        lindex: usize,
        now: Duration64,
        tx: &mut FrameBatch,
    ) {
        if let Proto::Listen(listening) = &mut self.sockets[lindex].proto {
            listening.listener.advance(now, |peer, local, out| {
                if let Ok((iface, _mss)) = interfaces.egress_mss_for(peer.addr, peer.link, now) {
                    let _ = interfaces.send_tcp_on(
                        iface,
                        local,
                        peer.addr,
                        &out.meta,
                        out.payload,
                        out.gso_size,
                        out.ecn,
                        now,
                        tx,
                    );
                }
                true
            });
        }
    }

    /// Drain every connection the listener at `lindex` has completed into a
    /// new **pending** child stream socket (owned by the same principal,
    /// on the same local port), and owe the listener's client an
    /// [`Accepted`](SocketStreamEvent::Accepted) for them. Child creation is bounded by the socket
    /// quota: at the ceiling the completed connections stay queued in the
    /// listener (which itself RSTs further completions once its bounded
    /// accept queue fills) — fail closed, never an unbounded table.
    fn drain_listener_accepts(
        &mut self,
        interfaces: &mut Netstack,
        lindex: usize,
        now: Duration64,
    ) {
        let owner = self.sockets[lindex].owner;
        let owner_pid = self.sockets[lindex].owner_pid;
        let deliver_port = self.sockets[lindex].deliver_port;
        let family = self.sockets[lindex].family;
        let local_port = self.sockets[lindex].local_port;
        let settings = interfaces.settings();
        loop {
            if self.budget_exhausted(&settings, owner) {
                break;
            }
            // Both budget questions are asked before the connection leaves
            // the listener: a child taken and then refused would be a
            // connection dropped, where one left queued is a connection the
            // peer is still holding open.
            let remaining = self.remaining_allowance(&settings, owner);
            let Some(buffer) = NetworkSettings::connection_buffer_bytes(remaining) else {
                break;
            };
            let (conn, earlier) = match &mut self.sockets[lindex].proto {
                Proto::Listen(listening) => (listening.listener.accept(), listening.newest),
                _ => break,
            };
            let Some(conn) = conn else {
                break;
            };
            // Bind the child to its peer's link, or to the interface that
            // reaches its peer; a connection with no way home is dropped (it
            // times out remotely) rather than parked forever.
            let Ok((iface, _mss)) = interfaces.egress_mss_for(conn.peer.addr, conn.peer.link, now)
            else {
                continue;
            };
            let (pfam, paddr) = address_parts(conn.peer.addr);
            let peer = SocketAddr {
                family: pfam,
                addr: paddr,
                port: conn.peer.port,
            };
            let (_, local_addr) = address_parts(conn.local);
            let id = self.alloc_id();
            let child = self.insert_entry(SocketEntry {
                id,
                owner,
                owner_pid,
                // Inherited until `Accept` rebinds it to the client's port.
                deliver_port,
                family,
                local_addr,
                local_port,
                accounted_bytes: 0,
                owed_at: None,
                proto: Proto::Stream(Some(Box::new(StreamConn {
                    tcb: {
                        // A listener template does not know the egress link,
                        // so segmentation offload is enabled here, once the
                        // accepted child is bound to the interface that
                        // reaches its peer.
                        let mut tcb = conn.tcb;
                        tcb.set_tso_max_payload(interfaces.tso_max_payload_on(iface));
                        // Re-ceiling against the share as it stands now: the
                        // listener's template was sized when it began
                        // listening, and its earlier children have since
                        // taken part of the share.
                        tcb.set_buffer_limits(buffer, buffer);
                        tcb
                    },
                    peer,
                    iface,
                    notified: Notified::Nothing,
                    holder: Holder::Pending {
                        earlier,
                        later: None,
                    },
                    read_shutdown: false,
                    room_owed: false,
                }))),
            });
            // A child the table cannot index is a connection nothing could
            // reach, so draining stops and the rest stay queued in the
            // listener, exactly as they do at the capacity bound.
            if child.is_err() {
                break;
            }
            self.queue_newest(lindex, id);
            self.owe(lindex);
        }
    }

    /// Drive every connected stream's timers at `now` (retransmit, delayed
    /// ACK, persist, user timeout, TIME-WAIT), returning the egress frames
    /// and listing each socket a timer left owing its client an event.
    /// Fully-closed client-closed connections are reaped.
    #[must_use]
    pub fn advance_streams(&mut self, interfaces: &mut Netstack, now: Duration64) -> StreamIo {
        let mut io = StreamIo {
            tx: interfaces.batch(),
            ..StreamIo::default()
        };
        let mut i = 0;
        while i < self.sockets.len() {
            match &self.sockets[i].proto {
                Proto::Stream(Some(_)) => {
                    if let Proto::Stream(Some(conn)) = &mut self.sockets[i].proto {
                        conn.tcb.advance(now);
                    }
                    self.settle_stream(i);
                    self.pump_stream(interfaces, i, now, &mut io.tx);
                    if self.reap_if_done(i) {
                        // A reap swap-removed this slot; re-examine it.
                        continue;
                    }
                }
                Proto::Listen(_) => {
                    self.advance_listener(interfaces, i, now, &mut io.tx);
                    self.drain_listener_accepts(interfaces, i, now);
                }
                // A datagram socket, an echo socket, an unconnected stream
                // socket and a watch have no timers to advance.
                Proto::Datagram(_) | Proto::Stream(None) | Proto::Echo(_) | Proto::Watch(_) => {}
            }
            i += 1;
        }
        #[cfg(test)]
        self.assert_indices_agree();
        io
    }

    /// End every connection from an address no interface holds now — the
    /// link moved to another network, or a lease or an address's lifetime ran
    /// out — so its client learns at once that it was reset rather than after
    /// the retransmissions time out.
    #[must_use]
    pub fn abort_unheld(&mut self, interfaces: &mut Netstack, now: Duration64) -> StreamIo {
        let mut io = StreamIo {
            tx: interfaces.batch(),
            ..StreamIo::default()
        };
        let mut i = 0;
        while i < self.sockets.len() {
            let entry = &self.sockets[i];
            // One already ended waits only for its client to close it.
            let unheld = matches!(&entry.proto, Proto::Stream(Some(conn)) if !matches!(conn.tcb.state(), State::Closed))
                && !interfaces.has_local_address(entry.family, entry.local_addr);
            if unheld {
                if let Proto::Stream(Some(conn)) = &mut self.sockets[i].proto {
                    conn.tcb.abort(now);
                }
                self.settle_stream(i);
                self.pump_stream(interfaces, i, now, &mut io.tx);
                if self.reap_if_done(i) {
                    // A reap swap-removed this slot; re-examine it.
                    continue;
                }
            }
            i += 1;
        }
        #[cfg(test)]
        self.assert_indices_agree();
        io
    }

    /// The earliest deadline across every connected stream, folded into
    /// the service's wait-set timeout beside the per-interface deadlines.
    #[must_use]
    pub fn stream_next_deadline(&self) -> Option<Duration64> {
        self.sockets
            .iter()
            .filter_map(|e| match &e.proto {
                Proto::Stream(Some(c)) => c.tcb.next_deadline(),
                Proto::Listen(l) => l.listener.next_deadline(),
                _ => None,
            })
            .min_by_key(|d| (d.secs(), d.subsec_nanos()))
    }

    /// After the connection at `index` moved: discard what its client will
    /// never read, and list it if its client is owed an event. Answers
    /// whether bytes were discarded, which reopens the window.
    fn settle_stream(&mut self, index: usize) -> bool {
        let Proto::Stream(Some(conn)) = &mut self.sockets[index].proto else {
            return false;
        };
        let discarded = discard_unread(conn);
        if stream_event_due(conn) {
            self.owe(index);
        }
        discarded
    }

    /// List the socket at `index` as one whose client may be owed an event.
    fn owe(&mut self, index: usize) {
        if self.sockets[index].owed_at.is_some() {
            return;
        }
        // Within the capacity reserved as the table grew, so no allocation.
        self.sockets[index].owed_at = Some(self.owed.len());
        self.owed.push(self.sockets[index].id);
    }

    /// Take the socket at `index` off the owed list.
    fn unlist(&mut self, index: usize) {
        if let Some(at) = self.sockets[index].owed_at.take() {
            self.unlist_at(at);
        }
    }

    /// Drop the owed list's entry at `at`, repairing the position of the
    /// entry swapped into its place.
    fn unlist_at(&mut self, at: usize) {
        self.owed.swap_remove(at);
        let moved = self.owed.get(at).and_then(|id| self.by_id.get(id)).copied();
        if let Some(position) = moved {
            self.sockets[position].owed_at = Some(at);
        }
    }

    /// Give each socket whose client may be owed an event what it is owed,
    /// through `post`.
    ///
    /// A connection's events go in order — its `Connected`, its received
    /// bytes, a `Room`, its `Closed` — and a listener's is one `Accepted`.
    /// A port with no room, or the stack's own budget spent, takes the rest on
    /// the port's room wake, and a post the kernel had no memory for on the
    /// retry the loop times ([`Self::take_starved`]): received bytes leave the
    /// connection only when a post of them lands, so the window shuts on the
    /// peer rather than the bytes being lost, and the socket stays owed. A
    /// post a port refuses for good gives its event up, counted
    /// ([`Self::lost_to_report`]). Returns the frames the pass owes the wire:
    /// the windows the taken bytes reopened.
    pub fn deliver_owed(
        &mut self,
        interfaces: &mut Netstack,
        now: Duration64,
        post: &mut Post<'_>,
    ) -> FrameBatch {
        if self.owed.is_empty() {
            return FrameBatch::new();
        }
        let mut tx = interfaces.batch();
        let mut scratch = core::mem::take(&mut self.delivery_scratch);
        if scratch.is_empty() {
            // Nothing is taken without it, so a pass refused memory leaves
            // every socket owed for the next.
            let Some(fresh) = filled(SOCKET_MAX_DATAGRAM + SocketStreamEvent::MAX_WIRE_LEN, 0u8)
            else {
                return tx;
            };
            scratch = fresh;
        }
        let (payload, frame) = scratch.split_at_mut(SOCKET_MAX_DATAGRAM);
        let mut at = 0;
        while let Some(&id) = self.owed.get(at) {
            let Some(&index) = self.by_id.get(&id) else {
                self.unlist_at(at);
                continue;
            };
            let (paid, took) = self.pay_one(index, payload, frame, post);
            if took {
                self.pump_stream(interfaces, index, now, &mut tx);
            }
            match paid {
                Paid::InFull => self.unlist(index),
                Paid::Waits(wait) => {
                    self.starved |= wait == SendWait::Memory;
                    at += 1;
                }
            }
        }
        self.delivery_scratch = scratch;
        #[cfg(test)]
        self.assert_indices_agree();
        tx
    }

    /// The delivery ports of every socket still owed an event, each once:
    /// the ports to wait on for room.
    #[must_use]
    pub fn owed_ports(&self) -> Vec<u64> {
        let mut ports: Vec<u64> = self
            .owed
            .iter()
            .filter_map(|id| self.by_id.get(id))
            .map(|&index| self.sockets[index].deliver_port)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Whether a delivery pass since the last call had a post refused for want
    /// of kernel memory. No wake reports memory freeing, so the loop retries
    /// after a pause, and arms no room wake meanwhile, which would fire at once
    /// for a post the kernel would refuse again.
    pub fn take_starved(&mut self) -> bool {
        core::mem::take(&mut self.starved)
    }

    /// Note how a datagram posted to its client's port fared: one a port
    /// still there refused is lost — UDP drops one under congestion, but not
    /// unseen — and one to a port gone with its client lost nobody anything.
    pub fn datagram_posted(&mut self, sent: Result<(), Errno>) {
        if !matches!(Sent::of(sent), Sent::Taken | Sent::Gone) {
            self.lost.note();
        }
    }

    /// How many deliveries have been given up on, once the count has doubled
    /// since it was last reported.
    pub fn lost_to_report(&mut self) -> Option<u64> {
        self.lost.take_due()
    }

    /// Post what the socket at `index` is owed, stopping at the first post
    /// refused for room, budget or memory; also answers whether received
    /// bytes were taken, which reopens the window.
    fn pay_one(
        &mut self,
        index: usize,
        payload: &mut [u8],
        frame: &mut [u8],
        post: &mut Post<'_>,
    ) -> (Paid, bool) {
        let Self { sockets, lost, .. } = self;
        let entry = &mut sockets[index];
        let (to, socket) = (entry.deliver_port, entry.id);
        let mut landed = |event: &SocketStreamEvent<'_>, frame: &mut [u8]| match event.encode(frame)
        {
            Ok(len) => delivered(post(to, &frame[..len]), lost),
            // A bounded event always encodes; one that did not is dropped
            // rather than delivered malformed.
            Err(_) => Ok(()),
        };
        let conn = match &mut entry.proto {
            Proto::Listen(_) => {
                let paid = match landed(&SocketStreamEvent::Accepted { socket }, frame) {
                    Ok(()) => Paid::InFull,
                    Err(wait) => Paid::Waits(wait),
                };
                return (paid, false);
            }
            Proto::Watch(watch) => {
                if watch.target.is_some() || watch.told {
                    return (Paid::InFull, false);
                }
                let paid = match landed(&SocketStreamEvent::Released { socket }, frame) {
                    Ok(()) => {
                        watch.told = true;
                        Paid::InFull
                    }
                    Err(wait) => Paid::Waits(wait),
                };
                return (paid, false);
            }
            Proto::Stream(Some(conn)) => conn,
            _ => return (Paid::InFull, false),
        };
        let mut took = discard_unread(conn);
        if conn.holder != Holder::Client || conn.notified == Notified::Closed {
            return (Paid::InFull, took);
        }
        if conn.tcb.is_established() && conn.notified == Notified::Nothing {
            if let Err(wait) = landed(&SocketStreamEvent::Connected { socket }, frame) {
                return (Paid::Waits(wait), took);
            }
            conn.notified = Notified::Connected;
        }
        loop {
            let n = conn.tcb.peek(payload);
            if n == 0 {
                break;
            }
            let data = SocketStreamEvent::Data {
                socket,
                payload: &payload[..n],
            };
            if let Err(wait) = landed(&data, frame) {
                return (Paid::Waits(wait), took);
            }
            conn.tcb.consume(n);
            took = true;
        }
        if conn.room_owed && has_room(&conn.tcb) {
            if let Err(wait) = landed(&SocketStreamEvent::Room { socket }, frame) {
                return (Paid::Waits(wait), took);
            }
            conn.room_owed = false;
        }
        if let Some(reason) = close_reason(&conn.tcb) {
            if let Err(wait) = landed(&SocketStreamEvent::Closed { socket, reason }, frame) {
                return (Paid::Waits(wait), took);
            }
            conn.notified = Notified::Closed;
            conn.room_owed = false;
        }
        (Paid::InFull, took)
    }

    /// Reap a client-closed stream once its teardown has fully completed
    /// (RFC 9293 CLOSED). Returns whether the slot was removed.
    fn reap_if_done(&mut self, index: usize) -> bool {
        let done = matches!(&self.sockets[index].proto,
            Proto::Stream(Some(c)) if c.holder == Holder::Closed && matches!(c.tcb.state(), State::Closed));
        if done {
            self.remove_at(index);
        }
        done
    }

    /// Join a multicast group on a datagram socket, refcounted per
    /// membership.
    fn join(
        &mut self,
        interfaces: &mut Netstack,
        owner: ProcId,
        socket: SocketId,
        group: SocketAddr,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        // Multicast is a datagram-only concept.
        let Proto::Datagram(_) = &self.sockets[index].proto else {
            return Err(Errno::OutOfRange);
        };
        if group.family != self.sockets[index].family || !is_multicast_addr(group) {
            return Err(Errno::OutOfRange);
        }
        if let Proto::Datagram(dg) = &self.sockets[index].proto {
            if dg.groups.contains(&group.addr) {
                return status_reply(response);
            }
            if dg.groups.len() >= MAX_GROUPS_PER_SOCKET {
                return Err(Errno::LimitExceeded);
            }
        }
        self.behind.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let tx = interfaces.join_multicast_all(ip_of(group), now)?;
        // A first membership is owed every link it already rides.
        let mut enlist = false;
        if let Proto::Datagram(dg) = &mut self.sockets[index].proto {
            enlist = dg.groups.is_empty() && !dg.listed;
            dg.listed |= enlist;
            dg.groups.push(group.addr);
        }
        if enlist {
            self.behind.push(socket);
        }
        let len = status_reply(response)?.len;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Leave a multicast group a datagram socket had joined.
    fn leave(
        &mut self,
        interfaces: &mut Netstack,
        owner: ProcId,
        socket: SocketId,
        group: SocketAddr,
        now: Duration64,
        response: &mut [u8],
    ) -> Result<SocketReply, Errno> {
        let index = self.owned_index(owner, socket)?;
        let Proto::Datagram(_) = &self.sockets[index].proto else {
            return Err(Errno::OutOfRange);
        };
        let removed = if let Proto::Datagram(dg) = &mut self.sockets[index].proto {
            if let Some(pos) = dg.groups.iter().position(|g| *g == group.addr) {
                dg.groups.swap_remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !removed {
            // Leaving a group never joined is a no-op success.
            return status_reply(response);
        }
        let tx = interfaces.leave_multicast_all(ip_of(group), now);
        let len = status_reply(response)?.len;
        Ok(SocketReply {
            len,
            tx,
            watch: None,
        })
    }

    /// Tell each member socket what moved on the links its memberships
    /// ride since it was last told, through `send`, and return the delivery
    /// ports that had no room, or the stack no budget: each is owed the rest,
    /// which the next call delivers once the port's room wake comes. One the
    /// kernel had no memory for is owed the retry [`Self::take_starved`] asks
    /// for.
    ///
    /// A socket is told the difference between its view and `links`: a link
    /// that came up, one that went down or left, and one whose epoch moved
    /// while its state did not, which is a flap told as down then up so the
    /// reader discards what it learned before. Only a socket marked behind is
    /// visited, and every member is marked when `epoch` moves.
    pub fn tell_links(
        &mut self,
        links: &[PublishedLink],
        epoch: u64,
        send: &mut Post<'_>,
    ) -> Vec<u64> {
        if epoch != self.links_seen && self.mark_members_behind() {
            self.links_seen = epoch;
        }
        let mut blocked: Vec<u64> = Vec::new();
        let mut position = 0;
        while position < self.behind.len() {
            let socket = self.behind[position];
            let Some(&index) = self.by_id.get(&socket) else {
                self.behind.swap_remove(position);
                continue;
            };
            let entry = &mut self.sockets[index];
            let port = entry.deliver_port;
            if blocked.contains(&port) {
                position += 1;
                continue;
            }
            let told = tell_one(
                entry.id,
                entry.family,
                port,
                &mut entry.proto,
                links,
                send,
                &mut self.lost,
            );
            match told {
                Told::Caught => {
                    self.behind.swap_remove(position);
                }
                Told::Waits(SendWait::Room) => {
                    if blocked.try_reserve(1).is_ok() {
                        blocked.push(port);
                    }
                    position += 1;
                }
                Told::Waits(SendWait::Memory) => {
                    self.starved = true;
                    position += 1;
                }
                Told::Short => position += 1,
            }
        }
        blocked
    }

    /// Mark every socket holding a membership behind, reporting whether all
    /// of them could be.
    fn mark_members_behind(&mut self) -> bool {
        let Self {
            sockets, behind, ..
        } = self;
        for entry in sockets.iter_mut() {
            let Proto::Datagram(dg) = &mut entry.proto else {
                continue;
            };
            if dg.groups.is_empty() || dg.listed {
                continue;
            }
            if behind.try_reserve(1).is_err() {
                return false;
            }
            dg.listed = true;
            behind.push(entry.id);
        }
        true
    }

    /// Release everything `owner` held, because it has exited: its groups
    /// are left, its connections aborted, its listeners and their unclaimed
    /// connections dropped, and every port freed. Returns the frames that
    /// takes to say so on the wire.
    ///
    /// A scan of the table, as the listener close is: an exit is driven by
    /// the owner, never by a remote peer, and a principal the table holds no
    /// row for costs one lookup.
    pub fn reclaim_owner(
        &mut self,
        interfaces: &mut Netstack,
        owner: ProcId,
        now: Duration64,
    ) -> FrameBatch {
        let mut tx = FrameBatch::new();
        if self.owned.get(&owner).is_none() {
            return tx;
        }
        // Highest position first, so each removal only moves an entry from
        // beyond the ones still to visit.
        let mut position = self.sockets.len();
        while position > 0 {
            position -= 1;
            if self
                .sockets
                .get(position)
                .is_none_or(|entry| entry.owner != owner)
            {
                continue;
            }
            let abandoned = self.abandon_at(interfaces, position, now);
            interfaces.merge_batch(&mut tx, abandoned);
        }
        interfaces.publish_datagram_ports(broadcast_consumer_ports(&self.sockets));
        #[cfg(test)]
        self.assert_indices_agree();
        tx
    }

    /// Drop the socket at `position` whose owner is gone: nothing remains to
    /// be told, so a stream is reset rather than closed gracefully.
    fn abandon_at(
        &mut self,
        interfaces: &mut Netstack,
        position: usize,
        now: Duration64,
    ) -> FrameBatch {
        let family = self.sockets[position].family;
        let mut tx = FrameBatch::new();
        match &mut self.sockets[position].proto {
            Proto::Datagram(dg) => {
                for group in core::mem::take(&mut dg.groups) {
                    let left = interfaces.leave_multicast_all(ip_from_parts(family, group), now);
                    interfaces.merge_batch(&mut tx, left);
                }
            }
            Proto::Stream(Some(_)) => {
                self.release_holder(position, Holder::Closed);
                if let Proto::Stream(Some(conn)) = &mut self.sockets[position].proto {
                    conn.tcb.abort(now);
                }
                self.pump_stream(interfaces, position, now, &mut tx);
            }
            Proto::Listen(listening) => {
                self.retired_defence =
                    fold_defence(self.retired_defence, listening.listener.stats());
            }
            Proto::Stream(None) | Proto::Echo(_) | Proto::Watch(_) => {}
        }
        self.remove_at(position);
        tx
    }

    /// Route one engine receive [`StackEvent`] the logical interface
    /// `arrival` raised to the sockets that should receive it, returning an
    /// encoded delivery per matching socket: a [`SocketDatagram`] for a
    /// [`StackEvent::UdpDatagram`], stamped as taken from its interface at
    /// monotonic `received`, or a [`SocketEcho`] for a
    /// [`StackEvent::EchoReply`] or [`StackEvent::EchoError`]. Any other event
    /// yields nothing.
    #[must_use]
    pub fn deliver(
        &self,
        event: &StackEvent,
        arrival: [u8; IF_NAME_LEN],
        received: Duration64,
    ) -> Vec<Delivery> {
        match event {
            StackEvent::UdpDatagram { .. } => self.deliver_datagram(event, arrival, received),
            StackEvent::EchoReply {
                source,
                identifier,
                sequence,
                hop_limit,
                payload,
            } => self
                .deliver_echo(&EchoDelivery {
                    identifier: *identifier,
                    peer: *source,
                    source: *source,
                    outcome: EchoOutcome::Reply,
                    sequence: *sequence,
                    reply_hop_limit: NonZeroU8::new(*hop_limit),
                    payload,
                })
                .into_iter()
                .collect(),
            StackEvent::EchoError {
                reporter,
                destination,
                identifier,
                sequence,
                kind,
            } => echo_outcome(*kind)
                .and_then(|outcome| {
                    self.deliver_echo(&EchoDelivery {
                        identifier: *identifier,
                        peer: *destination,
                        source: *reporter,
                        outcome,
                        sequence: *sequence,
                        reply_hop_limit: None,
                        payload: &[],
                    })
                })
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Deliver what became of one echo request to the echo socket whose
    /// stack-assigned identifier it carries: at most one socket, because the
    /// identifier is unique in its family.
    fn deliver_echo(&self, answer: &EchoDelivery<'_>) -> Option<Delivery> {
        let (peer_family, peer_bytes) = address_parts(answer.peer);
        let (src_family, src_bytes) = address_parts(answer.source);
        if peer_family != src_family {
            return None;
        }
        let entry = &self.sockets[self.demux_index(src_family, answer.identifier)?];
        let Proto::Echo(echo) = &entry.proto else {
            return None;
        };
        if entry.family != src_family {
            return None;
        }
        if echo.peer.is_some_and(|connected| {
            connected.family != peer_family || connected.addr != peer_bytes
        }) {
            return None;
        }
        let echo_msg = SocketEcho {
            socket: entry.id,
            outcome: answer.outcome,
            source: SocketAddr {
                family: src_family,
                addr: src_bytes,
                port: 0,
            },
            sequence: answer.sequence,
            reply_hop_limit: answer.reply_hop_limit,
            payload: answer.payload,
        };
        let mut buf = alloc::vec![0u8; SocketEcho::HEADER_LEN + answer.payload.len()];
        let len = echo_msg.encode(&mut buf).ok()?;
        buf.truncate(len);
        Some(Delivery {
            deliver_port: entry.deliver_port,
            datagram: buf,
        })
    }

    /// Route one [`StackEvent::UdpDatagram`] to the datagram sockets that
    /// should receive it, returning an encoded [`SocketDatagram`] delivery
    /// per matching socket.
    fn deliver_datagram(
        &self,
        event: &StackEvent,
        arrival: [u8; IF_NAME_LEN],
        received: Duration64,
    ) -> Vec<Delivery> {
        let StackEvent::UdpDatagram {
            source,
            destination,
            source_port,
            destination_port,
            source_on_link,
            payload,
        } = event
        else {
            return Vec::new();
        };
        let (dest_family, dest_bytes) = address_parts(*destination);
        let (src_family, src_bytes) = address_parts(*source);
        let dest_multicast = is_multicast_ip(*destination);
        let mut out = Vec::new();
        // A port is bound by at most one socket of a family, so the
        // destination port names the one candidate rather than a scan.
        if let Some(entry) = self
            .demux_index(dest_family, *destination_port)
            .map(|index| &self.sockets[index])
        {
            let Proto::Datagram(dg) = &entry.proto else {
                return out;
            };
            if entry.family != dest_family {
                return out;
            }
            let dest_ok = if dest_multicast {
                dg.groups.contains(&dest_bytes)
            } else {
                entry.local_addr == [0u8; 16] || entry.local_addr == dest_bytes
            };
            if !dest_ok {
                return out;
            }
            if let Some(peer) = dg.peer {
                if peer.family != src_family || peer.addr != src_bytes || peer.port != *source_port
                {
                    return out;
                }
            }
            let datagram = SocketDatagram {
                socket: entry.id,
                interface: arrival,
                source: SocketAddr {
                    family: src_family,
                    addr: src_bytes,
                    port: *source_port,
                },
                source_on_link: *source_on_link,
                to_group: dest_multicast,
                received_at: received,
                payload,
            };
            let mut buf = alloc::vec![0u8; SocketDatagram::HEADER_LEN + payload.len()];
            if let Ok(len) = datagram.encode(&mut buf) {
                buf.truncate(len);
                out.push(Delivery {
                    deliver_port: entry.deliver_port,
                    datagram: buf,
                });
            }
        }
        out
    }

    /// Whether a further socket for `owner` would take that principal past
    /// its share, or the stack past the delivered budget.
    ///
    /// The share is what stops one principal taking the stack's memory;
    /// the budget is what stops every principal together taking it. A
    /// socket costs at least its structural overhead however idle it is,
    /// so that is the figure which must still fit.
    fn budget_exhausted(&self, settings: &NetworkSettings, owner: ProcId) -> bool {
        if self.owner_bytes(owner).saturating_add(PER_SOCKET_OVERHEAD)
            > settings.socket_bytes_per_principal()
        {
            return true;
        }
        self.committed_bytes().saturating_add(PER_SOCKET_OVERHEAD) > settings.socket_budget_bytes
    }

    /// Bytes of socket state `owner` currently holds.
    fn owner_bytes(&self, owner: ProcId) -> u64 {
        self.owned.get(&owner).map_or(0, |usage| usage.bytes)
    }

    /// Bytes a new commitment of `owner`'s may take: whichever of the
    /// principal's remaining share and the stack's remaining budget is
    /// smaller.
    ///
    /// Both, because neither alone bounds the stack. A share bounds one
    /// principal, and sixteen of them come to the budget — but a
    /// principal's share does not shrink as *others* fill, so enough
    /// principals each taking their own share would together pass the
    /// budget. Sizing every ceiling against what the stack has left as
    /// well is what makes the reservation hold in aggregate.
    fn remaining_allowance(&self, settings: &NetworkSettings, owner: ProcId) -> u64 {
        let share = settings
            .socket_bytes_per_principal()
            .saturating_sub(self.owner_bytes(owner));
        share.min(
            settings
                .socket_budget_bytes
                .saturating_sub(self.committed_bytes()),
        )
    }

    /// Bytes of socket state the stack holds across every principal: what
    /// each socket is committed to, plus the spare capacity its table and
    /// indices carry.
    ///
    /// The figure `net.sockets.mem` bounds. Constant time.
    #[must_use]
    pub fn committed_bytes(&self) -> u64 {
        self.bytes_total.saturating_add(self.structural_slack())
    }

    /// Bytes the table and its indices hold beyond the rows they are
    /// charged for: a container's spare slots and its growth headroom.
    ///
    /// Charged to the stack rather than to a socket, because no socket
    /// asked for it. Constant time — each figure is a container's own — so
    /// the budget stays honest about what is really allocated without any
    /// decision walking the table.
    fn structural_slack(&self) -> u64 {
        let allocated = widen(self.sockets.capacity())
            .saturating_mul(widen(size_of::<SocketEntry>()))
            .saturating_add(widen(self.by_id.allocated_bytes()))
            .saturating_add(widen(self.by_conn.allocated_bytes()))
            .saturating_add(widen(self.by_port.allocated_bytes()))
            .saturating_add(widen(self.owned.allocated_bytes()));
        allocated.saturating_sub(widen(self.sockets.len()).saturating_mul(PER_SOCKET_OVERHEAD))
    }

    /// Bytes the socket at `index` is charged: its structural share, plus
    /// what its transport is committed to.
    ///
    /// The **commitment**, never the occupancy. Charging what a socket
    /// holds today would admit any number of quiet connections and then
    /// leave the stack unable to refuse the data that filled them — the
    /// ceilings were handed out long before, so there would be nothing
    /// left to refuse. Charging what each may grow to makes admission a
    /// reservation, which is what lets the ceilings be sized from the share
    /// and never need clawing back.
    ///
    /// Every term is therefore a bound rather than a measurement, so a
    /// socket's charge moves only when its kind or its ceilings do.
    fn committed_of(&self, index: usize) -> u64 {
        let transport = match &self.sockets[index].proto {
            Proto::Datagram(_) => MAX_GROUPS_PER_SOCKET * size_of::<[u8; 16]>(),
            // An echo socket, an unconnected stream socket and a watch hold
            // nothing beyond their table slot.
            Proto::Echo(_) | Proto::Stream(None) | Proto::Watch(_) => 0,
            // The boxed allocation, then the connection's own buffers,
            // which `committed_bytes` deliberately excludes it from.
            Proto::Stream(Some(conn)) => size_of::<StreamConn>() + conn.tcb.committed_bytes(),
            Proto::Listen(listening) => {
                size_of::<Listening>() + listening.listener.committed_bytes()
            }
        };
        PER_SOCKET_OVERHEAD.saturating_add(widen(transport))
    }

    /// Bring the socket at `index`'s charge up to date, applying the
    /// difference to its owner's share and to the stack total.
    ///
    /// A difference, never a re-sum: a recount would walk the table, which
    /// is exactly the cost the indices exist to avoid. Called at the three
    /// points a commitment can move — a socket appearing, connecting, or
    /// beginning to listen; the test-build invariant check recomputes every
    /// figure from scratch, so a site that forgets has nowhere to hide.
    fn reaccount(&mut self, index: usize) {
        let now = self.committed_of(index);
        let was = self.sockets[index].accounted_bytes;
        if now == was {
            return;
        }
        self.sockets[index].accounted_bytes = now;
        let owner = self.sockets[index].owner;
        self.bytes_total = self.bytes_total.saturating_sub(was).saturating_add(now);
        if let Some(usage) = self.owned.get_mut(&owner) {
            usage.bytes = usage.bytes.saturating_sub(was).saturating_add(now);
        }
    }

    /// The table index of the socket `owner` owns bearing `id`, or
    /// [`Errno::NotFound`] — a handle another principal owns is reported as
    /// absent, never distinguished (existence is not leaked).
    fn owned_index(&self, owner: ProcId, id: SocketId) -> Result<usize, Errno> {
        let index = *self.by_id.get(&id).ok_or(Errno::NotFound)?;
        if self.sockets[index].owner == owner {
            Ok(index)
        } else {
            Err(Errno::NotFound)
        }
    }

    /// The connection key of the entry at `index`, when it is an
    /// established stream (the only kind reached by four-tuple).
    fn conn_key_at(&self, index: usize) -> Option<ConnKey> {
        let entry = &self.sockets[index];
        let Proto::Stream(Some(conn)) = &entry.proto else {
            return None;
        };
        Some(ConnKey {
            family: entry.family,
            local_port: entry.local_port,
            peer_addr: conn.peer.addr,
            peer_port: conn.peer.port,
            zone: zone_of(ip_from_parts(conn.peer.family, conn.peer.addr), conn.iface),
        })
    }

    /// Add every index row the entry at `index` implies, from its current
    /// state. Paired with [`Self::unindex_entry`]: a field the indices are
    /// keyed on is changed between the two, never under them.
    ///
    /// An index row is dropped on an allocation failure rather than the
    /// operation failing: the table is still correct, only slower to
    /// search, and refusing a socket the caller is entitled to because a
    /// cache could not grow would be the worse answer.
    fn index_entry(&mut self, index: usize) {
        let id = self.sockets[index].id;
        let owner = self.sockets[index].owner;
        let port = self.sockets[index].local_port;
        let accounted = self.sockets[index].accounted_bytes;
        let conn = self.conn_key_at(index);
        let _ = self.by_id.try_insert(id, index);
        // The socket's charge travels with its owner row, so the bracket a
        // key change is made inside puts back exactly what it took even
        // when this is the principal's only socket and the row went with it.
        if let Some(usage) = self.owned.get_mut(&owner) {
            usage.sockets = usage.sockets.saturating_add(1);
            usage.bytes = usage.bytes.saturating_add(accounted);
        } else {
            let _ = self.owned.try_insert(
                owner,
                OwnerUsage {
                    sockets: 1,
                    bytes: accounted,
                },
            );
        }
        if port != 0 {
            let key = (self.sockets[index].family, port);
            let mut slot = self.by_port.get(&key).copied().unwrap_or_default();
            slot.holders = slot.holders.saturating_add(1);
            if conn.is_none() {
                slot.demux = Some(id);
            }
            let _ = self.by_port.try_insert(key, slot);
        }
        if let Some(key) = conn {
            let _ = self.by_conn.try_insert(key, id);
        }
    }

    /// Remove every index row the entry at `index` implies.
    fn unindex_entry(&mut self, index: usize) {
        let id = self.sockets[index].id;
        let owner = self.sockets[index].owner;
        let port = self.sockets[index].local_port;
        let accounted = self.sockets[index].accounted_bytes;
        let conn = self.conn_key_at(index);
        self.by_id.remove(&id);
        if let Some(usage) = self.owned.get_mut(&owner) {
            usage.sockets = usage.sockets.saturating_sub(1);
            usage.bytes = usage.bytes.saturating_sub(accounted);
            if usage.sockets == 0 {
                self.owned.remove(&owner);
            }
        }
        if port != 0 {
            let key = (self.sockets[index].family, port);
            if let Some(mut slot) = self.by_port.get(&key).copied() {
                slot.holders = slot.holders.saturating_sub(1);
                if slot.demux == Some(id) {
                    slot.demux = None;
                }
                if slot.holders == 0 {
                    self.by_port.remove(&key);
                } else {
                    let _ = self.by_port.try_insert(key, slot);
                }
            }
        }
        if let Some(key) = conn {
            // Only if it is still this socket's row: a stale key can never
            // evict a live socket's.
            if self.by_conn.get(&key) == Some(&id) {
                self.by_conn.remove(&key);
            }
        }
    }

    /// Whether any live socket holds local `port` — the port index as the
    /// tests see it, so a release can be asserted rather than inferred.
    #[cfg(test)]
    pub(crate) fn port_is_held(&self, port: u16) -> bool {
        [NetAddrFamily::V4, NetAddrFamily::V6]
            .into_iter()
            .any(|family| self.port_in_use(family, port))
    }

    /// How many member sockets are listed behind, so the tests can see each
    /// is listed once.
    #[cfg(test)]
    pub(crate) fn behind_len(&self) -> usize {
        self.behind.len()
    }

    /// Bytes charged to `owner`, so the tests can assert the share is
    /// respected rather than infer it from a refusal.
    #[cfg(test)]
    pub(crate) fn charged_to(&self, owner: ProcId) -> u64 {
        self.owner_bytes(owner)
    }

    /// The send ceiling the connection behind `id` was given, so the tests
    /// can assert what the budget handed out rather than infer it.
    #[cfg(test)]
    pub(crate) fn send_window_of(&self, id: SocketId) -> Option<usize> {
        let index = *self.by_id.get(&id)?;
        match &self.sockets[index].proto {
            Proto::Stream(Some(conn)) => Some(conn.tcb.send_buffer_limit()),
            _ => None,
        }
    }

    /// Assert every index row, and every byte charged, agrees with the
    /// table it describes.
    ///
    /// Both the indices and the byte accounting are maintained
    /// incrementally, so an update missed beside a mutation is the one
    /// failure this structure has. Rebuilding what the table implies and
    /// comparing leaves nowhere for such a miss to hide; the whole suite
    /// drives it, because every served request, inbound segment, and timer
    /// pass ends here in the test build.
    #[cfg(test)]
    fn assert_indices_agree(&self) {
        assert_eq!(self.by_id.len(), self.sockets.len(), "by_id row count");
        let mut conns = 0usize;
        let mut total = 0u64;
        for (index, entry) in self.sockets.iter().enumerate() {
            assert_eq!(self.by_id.get(&entry.id), Some(&index), "by_id row");
            let charge = self.committed_of(index);
            assert_eq!(
                entry.accounted_bytes, charge,
                "socket {} charge is stale",
                entry.id
            );
            total = total.saturating_add(charge);
            assert!(self.owned.contains_key(&entry.owner), "owner row");
            if let Some(key) = self.conn_key_at(index) {
                assert_eq!(self.by_conn.get(&key), Some(&entry.id), "by_conn row");
                conns += 1;
            }
            if entry.local_port != 0 {
                let key = (entry.family, entry.local_port);
                assert!(self.by_port.contains_key(&key), "port {key:?} row");
            }
        }
        assert_eq!(self.by_conn.len(), conns, "by_conn row count");
        let mut watches = 0usize;
        for entry in &self.sockets {
            if let Proto::Watch(WatchState {
                target: Some(target),
                ..
            }) = entry.proto
            {
                assert!(self.by_id.contains_key(&target), "a watch on a gone socket");
                assert_eq!(self.watched.get(&target), Some(&entry.id), "watched row");
                watches += 1;
            }
        }
        assert_eq!(self.watched.len(), watches, "watched row count");
        // Every socket's rows exist (above); each row holds exactly what its
        // sockets add up to, and at least one, so the rows are the sockets'.
        for (&key, got) in &self.by_port {
            let mut want = PortSlot::default();
            for (index, entry) in self.sockets.iter().enumerate() {
                if (entry.family, entry.local_port) != key {
                    continue;
                }
                want.holders += 1;
                if self.conn_key_at(index).is_none() {
                    assert!(want.demux.is_none(), "two binders on one port");
                    want.demux = Some(entry.id);
                }
            }
            assert!(want.holders > 0, "port {key:?} row holds no socket");
            assert_eq!(got.holders, want.holders, "port {key:?} holders");
            assert_eq!(got.demux, want.demux, "port {key:?} demux");
        }
        for (who, got) in &self.owned {
            let mut want = OwnerUsage::default();
            for (index, entry) in self.sockets.iter().enumerate() {
                if entry.owner == *who {
                    want.sockets += 1;
                    want.bytes += self.committed_of(index);
                }
            }
            assert!(want.sockets > 0, "owner row holds no socket");
            assert_eq!(got, &want, "owner usage");
        }
        assert_eq!(self.bytes_total, total, "stack byte total");
        self.assert_queues_agree();
    }

    /// Every listener's queue runs from its oldest to its newest through
    /// pending children of that listener alone, linked both ways, and every
    /// pending child is on exactly one queue.
    #[cfg(test)]
    fn assert_queues_agree(&self) {
        let pending = |entry: &SocketEntry| match &entry.proto {
            Proto::Stream(Some(conn)) => match conn.holder {
                Holder::Pending { earlier, later } => Some((earlier, later)),
                Holder::Client | Holder::Closed => None,
            },
            _ => None,
        };
        let mut queued = 0usize;
        for listener in &self.sockets {
            let Proto::Listen(listening) = &listener.proto else {
                continue;
            };
            let (mut previous, mut next) = (None, listening.oldest);
            while let Some(id) = next {
                let child = &self.sockets[*self.by_id.get(&id).expect("queued child indexed")];
                let (earlier, later) = pending(child).expect("a queued child is pending");
                assert_eq!(earlier, previous, "queue back link");
                assert_eq!(
                    (child.owner, child.family, child.local_port),
                    (listener.owner, listener.family, listener.local_port),
                    "a queued child belongs to its listener"
                );
                queued += 1;
                assert!(queued <= self.sockets.len(), "queue cycle");
                (previous, next) = (Some(id), later);
            }
            assert_eq!(previous, listening.newest, "queue newest");
        }
        let pending_children = self.sockets.iter().filter(|e| pending(e).is_some()).count();
        assert_eq!(
            queued, pending_children,
            "every pending child is queued once"
        );
    }

    /// Push `entry` onto the table and index it, returning its position.
    ///
    /// Every index row is reserved before the table gains the socket. A
    /// row that could not be added afterwards would leave a socket that
    /// nothing can address, close, or demultiplex to while it still
    /// counts against its owner's share — so the open fails closed
    /// instead, which is the answer an exhausted heap should give.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the table or an index cannot grow.
    fn insert_entry(&mut self, entry: SocketEntry) -> Result<usize, Errno> {
        self.reserve_index_rows()?;
        self.sockets
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        let listable = self.sockets.len() + 1;
        self.owed
            .try_reserve(listable.saturating_sub(self.owed.len()))
            .map_err(|_| Errno::OutOfMemory)?;
        self.sockets.push(entry);
        let index = self.sockets.len() - 1;
        self.index_entry(index);
        self.reaccount(index);
        Ok(index)
    }

    /// Reserve room for one further row in each index.
    ///
    /// Removal never shrinks a table, so a bracketed
    /// [`unindex_entry`](Self::unindex_entry) →  mutate →
    /// [`index_entry`](Self::index_entry) can always put back what it
    /// took; only a mutation that adds a *new* kind of row (a first port,
    /// a first connection) can need to grow, and it reserves here first.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when an index cannot grow.
    fn reserve_index_rows(&mut self) -> Result<(), Errno> {
        self.by_id.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        self.owned.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        self.by_port
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.by_conn.try_reserve(1).map_err(|_| Errno::OutOfMemory)
    }

    /// Drop the socket at `index`, keeping every index row in step.
    ///
    /// `swap_remove` moves the last entry into the hole, so exactly one
    /// other socket changes position and only its `by_id` row is repaired
    /// — every other index is keyed to a handle, not a position.
    fn remove_at(&mut self, index: usize) {
        let id = self.sockets[index].id;
        if let Proto::Watch(watch) = &self.sockets[index].proto {
            if let Some(target) = watch.target {
                self.watched.remove(&target);
            }
        } else if let Some(watch) = self.watched.remove(&id) {
            self.release(watch);
        }
        self.unqueue(index);
        self.unlist(index);
        self.unindex_entry(index);
        self.bytes_total = self
            .bytes_total
            .saturating_sub(self.sockets[index].accounted_bytes);
        self.sockets.swap_remove(index);
        if index < self.sockets.len() {
            let moved = self.sockets[index].id;
            let _ = self.by_id.try_insert(moved, index);
        }
    }

    /// Give this socket an ephemeral local port if it has none, keeping
    /// the port index in step, and return the port it now holds.
    ///
    /// Idempotent: a socket that already bound one keeps it. Datagram,
    /// echo, and actively-opening stream sockets all reach a port this
    /// way on their first use, so the drawing and the indexing live here
    /// rather than once per transport.
    fn ensure_local_port(
        &mut self,
        entropy: &mut dyn FnMut() -> u32,
        index: usize,
    ) -> Result<u16, Errno> {
        if self.sockets[index].local_port == 0 {
            self.reserve_index_rows()?;
            let port = self.assign_port(entropy, self.sockets[index].family, 0)?;
            self.unindex_entry(index);
            self.sockets[index].local_port = port;
            self.index_entry(index);
        }
        Ok(self.sockets[index].local_port)
    }

    /// Assign a local port: the requested port if free, or a CSPRNG-drawn
    /// ephemeral one when `requested` is `0`. A port is unique in its
    /// family's space across every socket (no silent reuse); fail closed
    /// with [`Errno::AddressInUse`].
    fn assign_port(
        &mut self,
        entropy: &mut dyn FnMut() -> u32,
        family: NetAddrFamily,
        requested: u16,
    ) -> Result<u16, Errno> {
        self.port_assignments = self.port_assignments.wrapping_add(1);
        if requested != 0 {
            if self.port_in_use(family, requested) {
                return Err(Errno::AddressInUse);
            }
            return Ok(requested);
        }
        let span = u32::from(EPHEMERAL_MAX - EPHEMERAL_MIN) + 1;
        for _ in 0..EPHEMERAL_TRIES {
            // `entropy() % span` is < span <= 16384, so the u16 cast never
            // truncates a meaningful bit.
            #[allow(clippy::cast_possible_truncation)]
            let candidate = EPHEMERAL_MIN + (entropy() % span) as u16;
            if !self.port_in_use(family, candidate) {
                return Ok(candidate);
            }
        }
        Err(Errno::AddressInUse)
    }

    /// Queue the pending child `id`, created behind the newest of the
    /// listener at `lindex`, as that listener's newest.
    fn queue_newest(&mut self, lindex: usize, id: SocketId) {
        let Proto::Listen(listening) = &mut self.sockets[lindex].proto else {
            return;
        };
        let earlier = listening.newest.replace(id);
        listening.oldest.get_or_insert(id);
        if let Some(earlier) = earlier {
            self.link_pending(earlier, |links| links.1 = Some(id));
        }
    }

    /// The table position of the oldest pending child of the listener at
    /// `lindex`.
    fn oldest_pending(&self, lindex: usize) -> Option<usize> {
        let Proto::Listen(listening) = &self.sockets[lindex].proto else {
            return None;
        };
        self.by_id.get(&listening.oldest?).copied()
    }

    /// Hand the stream at `index` to `holder`, taking it off its listener's
    /// queue first if it was waiting there.
    fn release_holder(&mut self, index: usize, holder: Holder) {
        self.unqueue(index);
        if let Proto::Stream(Some(conn)) = &mut self.sockets[index].proto {
            conn.holder = holder;
        }
    }

    /// Take the socket at `index` off its listener's queue if it is a pending
    /// child, joining the children either side of it.
    fn unqueue(&mut self, index: usize) {
        let (earlier, later) = match &mut self.sockets[index].proto {
            Proto::Stream(Some(conn)) => match &mut conn.holder {
                Holder::Pending { earlier, later } => (earlier.take(), later.take()),
                Holder::Client | Holder::Closed => return,
            },
            _ => return,
        };
        if let Some(earlier) = earlier {
            self.link_pending(earlier, |links| links.1 = later);
        }
        if let Some(later) = later {
            self.link_pending(later, |links| links.0 = earlier);
        }
        let (family, port) = (self.sockets[index].family, self.sockets[index].local_port);
        let Some(listener) = self.demux_index(family, port) else {
            return;
        };
        if let Proto::Listen(listening) = &mut self.sockets[listener].proto {
            if earlier.is_none() {
                listening.oldest = later;
            }
            if later.is_none() {
                listening.newest = earlier;
            }
        }
    }

    /// Apply `relink` to the `(earlier, later)` neighbours of the pending
    /// child `id`.
    fn link_pending(
        &mut self,
        id: SocketId,
        relink: impl FnOnce(&mut (Option<SocketId>, Option<SocketId>)),
    ) {
        let Some(&at) = self.by_id.get(&id) else {
            return;
        };
        if let Proto::Stream(Some(conn)) = &mut self.sockets[at].proto {
            if let Holder::Pending { earlier, later } = &mut conn.holder {
                let mut links = (*earlier, *later);
                relink(&mut links);
                (*earlier, *later) = links;
            }
        }
    }

    /// The table position of the socket inbound traffic for local `port`
    /// goes to, if any. Never an established stream: those are reached by
    /// their four-tuple, so a listener and its accepted children on one
    /// port do not contend for this row.
    fn demux_index(&self, family: NetAddrFamily, port: u16) -> Option<usize> {
        let id = self.by_port.get(&(family, port))?.demux?;
        self.by_id.get(&id).copied()
    }

    /// Whether any live socket already holds local `port`.
    fn port_in_use(&self, family: NetAddrFamily, port: u16) -> bool {
        self.by_port
            .get(&(family, port))
            .is_some_and(|slot| slot.holders > 0)
    }

    /// Allocate a socket handle not currently held by any live socket.
    fn alloc_id(&mut self) -> SocketId {
        loop {
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id;
            if id != 0 && !self.by_id.contains_key(&id) {
                return id;
            }
        }
    }
}

/// The local ports a broadcast IPv4 datagram could be delivered to: every
/// bound IPv4 datagram socket's port.
///
/// Deliberately not narrowed by the socket's bound local address. A socket
/// bound to a specific unicast address cannot in fact match a broadcast
/// destination, so including its port costs at most one wasted parse; but a
/// socket bound to the broadcast address itself *can*, and excluding that
/// would lose datagrams. The safe direction is to admit.
fn broadcast_consumer_ports(sockets: &[SocketEntry]) -> impl Iterator<Item = u16> + '_ {
    sockets.iter().filter_map(|entry| {
        let bound = entry.local_port != 0;
        let datagram = matches!(entry.proto, Proto::Datagram(_));
        (bound && datagram && entry.family == NetAddrFamily::V4).then_some(entry.local_port)
    })
}

/// How far one socket's client was brought to what it is owed.
enum Paid {
    /// It holds everything it is owed.
    InFull,
    /// A post was refused; the rest waits for what refused it.
    Waits(SendWait),
}

/// What a post's outcome leaves: `Ok` once its event is answered for —
/// taken, its port gone with its client, or refused for good, given up on
/// and counted in `lost` — else what the rest of the socket's events wait
/// for.
fn delivered(posted: Result<(), Errno>, lost: &mut Doubling) -> Result<(), SendWait> {
    match Sent::of(posted) {
        Sent::Waits(wait) => Err(wait),
        Sent::Refused(_) => {
            lost.note();
            Ok(())
        }
        Sent::Taken | Sent::Gone => Ok(()),
    }
}

/// Whether the connection's client is owed an event it can be given now.
fn stream_event_due(conn: &StreamConn) -> bool {
    if conn.holder != Holder::Client || conn.notified == Notified::Closed {
        return false;
    }
    (conn.tcb.is_established() && conn.notified == Notified::Nothing)
        || conn.tcb.recv_len() > 0
        || (conn.room_owed && has_room(&conn.tcb))
        || close_reason(&conn.tcb).is_some()
}

/// Why the connection ended, once it has.
fn close_reason(tcb: &Tcb) -> Option<StreamCloseReason> {
    if let Some(reason) = tcb.reset_reason() {
        Some(map_reset(reason))
    } else if peer_closed(tcb.state()) {
        Some(StreamCloseReason::PeerClosed)
    } else {
        None
    }
}

/// Whether a sender waiting for room may be told of it: at least half the
/// send buffer is free, so one wake carries a useful amount and an ACK
/// freeing a few bytes wakes no one.
fn has_room(tcb: &Tcb) -> bool {
    tcb.send_available() >= tcb.send_buffer_limit() / 2
}

/// Take the received bytes of a connection whose client will never read
/// them — it closed, or shut its receive side — so a still-sending peer is
/// never stalled; answers whether any were taken.
fn discard_unread(conn: &mut StreamConn) -> bool {
    if !(conn.holder == Holder::Closed || conn.read_shutdown) {
        return false;
    }
    let held = conn.tcb.recv_len();
    conn.tcb.consume(held) > 0
}

/// The pseudo-header context for a segment received from `source` to our
/// `destination`.
fn pseudo_for(source: IpAddr, destination: IpAddr) -> Pseudo {
    match (source, destination) {
        (IpAddr::V4(s), IpAddr::V4(d)) => Pseudo::V4 {
            source: s,
            destination: d,
        },
        (IpAddr::V6(s), IpAddr::V6(d)) => Pseudo::V6 {
            source: s,
            destination: d,
        },
        // Mixed families never arrive together from one IP packet; fold a
        // v4 context (the checksum will simply not verify).
        _ => Pseudo::V4 {
            source: Ipv4Addr::UNSPECIFIED,
            destination: Ipv4Addr::UNSPECIFIED,
        },
    }
}

/// Map a connection's abort reason onto the client-visible close reason.
fn map_reset(reason: ResetReason) -> StreamCloseReason {
    match reason {
        ResetReason::ConnectionRefused => StreamCloseReason::Refused,
        ResetReason::TimedOut => StreamCloseReason::TimedOut,
        ResetReason::ConnectionReset | ResetReason::Aborted => StreamCloseReason::Reset,
    }
}

/// Whether the peer has closed its send direction (a FIN was received and
/// every byte before it delivered): the client's `recv` now sees
/// end-of-stream.
fn peer_closed(state: State) -> bool {
    matches!(
        state,
        State::CloseWait | State::Closing | State::LastAck | State::TimeWait | State::Closed
    )
}

/// Posts one message to a delivery port.
pub type Post<'a> = dyn FnMut(u64, &[u8]) -> Result<(), Errno> + 'a;

/// How far one socket's view was brought to the published links.
enum Told {
    /// It holds exactly what is published.
    Caught,
    /// A post was refused; the rest waits for what refused it.
    Waits(SendWait),
    /// Its view could not grow for want of memory; the next call resumes.
    Short,
}

/// Bring one socket's told view to `links`, one event at a time: a link's
/// view changes only once its event has landed, so an interrupted pass
/// resumes exactly where it stopped. A port that refuses for good takes
/// nothing further and reads as caught up, the refusal counted in `lost`.
fn tell_one(
    socket: SocketId,
    family: NetAddrFamily,
    port: u64,
    proto: &mut Proto,
    links: &[PublishedLink],
    send: &mut Post<'_>,
    lost: &mut Doubling,
) -> Told {
    let Proto::Datagram(dg) = proto else {
        return Told::Caught;
    };
    if dg.groups.is_empty() {
        dg.told.clear();
        dg.listed = false;
        return Told::Caught;
    }
    let mut landed = |interface, up| {
        let Ok(frame) = (SocketLinkEvent {
            socket,
            interface,
            up,
        })
        .encode() else {
            return Ok(());
        };
        delivered(send(port, &frame), lost)
    };
    let mut at = 0;
    while at < dg.told.len() {
        let told = dg.told[at];
        if links
            .iter()
            .any(|link| link.family == family && link.name == told.name)
        {
            at += 1;
            continue;
        }
        if told.up {
            if let Err(wait) = landed(told.name, false) {
                return Told::Waits(wait);
            }
        }
        dg.told.swap_remove(at);
    }
    for link in links.iter().filter(|link| link.family == family) {
        let Some(at) = told_index(&dg.told, link.name) else {
            if dg.told.try_reserve(1).is_err() {
                return Told::Short;
            }
            if link.up {
                if let Err(wait) = landed(link.name, true) {
                    return Told::Waits(wait);
                }
            }
            dg.told.push(*link);
            continue;
        };
        if dg.told[at].epoch == link.epoch {
            continue;
        }
        // Up then up again under a new epoch is a flap: said as down first,
        // so the reader drops what it learned before it.
        if dg.told[at].up {
            if let Err(wait) = landed(link.name, false) {
                return Told::Waits(wait);
            }
            dg.told[at].up = false;
        }
        if link.up {
            if let Err(wait) = landed(link.name, true) {
                return Told::Waits(wait);
            }
        }
        dg.told[at] = *link;
    }
    dg.listed = false;
    Told::Caught
}

fn told_index(told: &[PublishedLink], name: [u8; IF_NAME_LEN]) -> Option<usize> {
    told.iter().position(|link| link.name == name)
}

/// Whether `request` binds a link-local discovery port — multicast DNS's or
/// WS-Discovery's, in any transport, since they share one port space — or
/// addresses one of their groups. Both are the discovery service's alone: a
/// query sent to a group from any other port is answered by every responder
/// on the segment, a second listener on the port would hear the segment's
/// answers without the service's checks, and an announcement from anyone
/// else would publish around them.
fn claims_discovery(request: &SocketRequest<'_>) -> bool {
    match *request {
        SocketRequest::Bind { local, .. } => {
            local.port == tairix_net::mdns::PORT || local.port == tairix_net::wsd::PORT
        }
        SocketRequest::Connect { peer, .. } => is_discovery_group(peer),
        SocketRequest::Send { dest, .. } => dest.is_some_and(is_discovery_group),
        SocketRequest::Watch { .. } => true,
        _ => false,
    }
}

/// Whether `peer` is a discovery group on its protocol's port.
fn is_discovery_group(peer: SocketAddr) -> bool {
    tairix_net::discovery_group_port(ip_of(peer)) == Some(peer.port)
}

/// Whether the caller is the discovery service's account, the one principal
/// the discovery ports and groups are reserved to.
fn is_discovery(caller: &Caller) -> bool {
    tairix_abi::discovery_ipc::from_discovery_service(caller.origin())
}

fn status_reply(response: &mut [u8]) -> Result<SocketReply, Errno> {
    let len = write_status_reply(Ok(()), response);
    if len == 0 {
        return Err(Errno::BufferTooSmall);
    }
    Ok(SocketReply {
        len,
        tx: Vec::new(),
        watch: None,
    })
}

/// Build a new listener's [`ListenConfig`] from the stack-wide policy.
///
/// `net.tcp.syncookies always` sets `max_half_open = 0`, so the listener
/// holds no half-open state and answers every SYN with a stateless RFC
/// 4987 cookie (the unconditional-defence mode); `auto` keeps the bounded
/// default backlog, falling back to cookies only once it overflows.
/// `net.tcp.keepalive` sets the accepted-connection template's
/// `enable_keepalive`, so an inbound connection is probed on an idle link
/// exactly as an outbound one is. `net.tcp.ecn` likewise sets the
/// template's `enable_ecn`, so an accepted connection negotiates RFC 3168
/// ECN exactly as an outbound one does.
pub(crate) fn listen_config(settings: NetworkSettings, allowance: u64) -> Option<ListenConfig> {
    let default = ListenConfig::default();
    // Each connection the listener completes is given a window out of the
    // allowance, exactly as an actively-opened one is.
    let buffer = NetworkSettings::connection_buffer_bytes(allowance)?;
    let mut config = ListenConfig {
        // The half-open backlog is the SYN-flood brake, charged to the
        // budget but never sized by it: a defence does not shrink because
        // memory is tight. `syncookies_always` is the one policy that sets
        // it aside, in favour of answering statelessly.
        max_half_open: if settings.syncookies_always {
            0
        } else {
            default.max_half_open
        },
        template: TcpConfig {
            send_buffer: buffer,
            receive_buffer: buffer,
            enable_keepalive: settings.tcp_keepalive,
            enable_ecn: settings.tcp_ecn,
            ..TcpConfig::default()
        },
        ..default
    };
    // How many completed connections may wait at once is the one part of a
    // listener only remote peers decide, so it is what the allowance sets.
    // `lib/net` owns the arithmetic, because it knows what its own backlog
    // and queue entries cost.
    if !config.fit_within(usize::try_from(allowance).unwrap_or(usize::MAX)) {
        return None;
    }
    Some(config)
}

/// Widen a byte count to the budget's width, saturating rather than
/// wrapping where a 32-bit target's `usize` is the narrower of the two.
fn widen(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// [`widen`] for a `const` context, where `TryFrom` is not available.
const fn widen_const(bytes: usize) -> u64 {
    // `usize` is never wider than `u64` on any target TAIRiX builds for, so
    // this is a widening on every one of them.
    bytes as u64
}

/// Audit an after-capability refusal and return it as the typed error.
fn refuse(audit: &dyn Sink, message: &str, err: Errno) -> Result<SocketReply, Errno> {
    emit(
        audit,
        Level::Warn,
        events::SOCKET_REFUSED,
        message,
        &[error_field(err)],
    );
    Err(err)
}

/// Record a send the network could not carry and return it as the typed
/// error.
fn unsent(
    audit: &dyn Sink,
    message: &str,
    family: NetAddrFamily,
    err: Errno,
) -> Result<SocketReply, Errno> {
    emit(
        audit,
        Level::Debug,
        events::SOCKET_UNSENT,
        message,
        &[family_field(family), error_field(err)],
    );
    Err(err)
}

/// What an ICMP error about an echo request means to the socket that sent
/// it. A reassembly timeout is about fragments, not a probe in transit, so it
/// is no answer to one.
fn echo_outcome(kind: IcmpErrorKind) -> Option<EchoOutcome> {
    match kind {
        IcmpErrorKind::TimeExceeded { code: 0 } => Some(EchoOutcome::HopLimitExceeded),
        IcmpErrorKind::TimeExceeded { .. } => None,
        IcmpErrorKind::DestinationUnreachable { code } => Some(EchoOutcome::Unreachable { code }),
        IcmpErrorKind::PacketTooBig { mtu } => Some(EchoOutcome::PacketTooBig { mtu }),
        IcmpErrorKind::ParameterProblem { code, pointer } => {
            Some(EchoOutcome::ParameterProblem { code, pointer })
        }
    }
}

/// The IP address a [`SocketAddr`] denotes.
fn ip_of(addr: SocketAddr) -> IpAddr {
    ip_from_parts(addr.family, addr.addr)
}

/// Whether a [`SocketAddr`] names a multicast group.
fn is_multicast_addr(addr: SocketAddr) -> bool {
    is_multicast_ip(ip_of(addr))
}

/// Whether an [`IpAddr`] is a multicast address.
fn is_multicast_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_multicast(),
        IpAddr::V6(a) => a.is_multicast(),
    }
}

/// Add every counter of `b` into `a`, saturating rather than wrapping so a
/// long-lived stack cannot roll a defence total back to zero.
fn fold_defence(a: ListenerStats, b: ListenerStats) -> ListenerStats {
    ListenerStats {
        half_open_started: a.half_open_started.saturating_add(b.half_open_started),
        cookies_sent: a.cookies_sent.saturating_add(b.cookies_sent),
        cookies_accepted: a.cookies_accepted.saturating_add(b.cookies_accepted),
        cookies_rejected: a.cookies_rejected.saturating_add(b.cookies_rejected),
        accepted: a.accepted.saturating_add(b.accepted),
        accept_overflow: a.accept_overflow.saturating_add(b.accept_overflow),
        half_open_expired: a.half_open_expired.saturating_add(b.half_open_expired),
        resets_sent: a.resets_sent.saturating_add(b.resets_sent),
    }
}

/// The operation name an audit record carries.
fn op_field(request: &SocketRequest<'_>) -> Field<'static> {
    let op = match request {
        SocketRequest::Socket { .. } => "socket",
        SocketRequest::Bind { .. } => "bind",
        SocketRequest::Connect { .. } => "connect",
        SocketRequest::Send { .. } => "send",
        SocketRequest::Close { .. } => "close",
        SocketRequest::Shutdown { .. } => "shutdown",
        SocketRequest::JoinMulticast { .. } => "join",
        SocketRequest::LeaveMulticast { .. } => "leave",
        SocketRequest::Listen { .. } => "listen",
        SocketRequest::Accept { .. } => "accept",
        SocketRequest::SendEcho { .. } => "send_echo",
        SocketRequest::Watch { .. } => "watch",
    };
    Field {
        key: "op",
        value: FieldValue::Str(op),
    }
}

/// The socket type's name in an audit record.
const fn type_name(sock_type: SocketType) -> &'static str {
    match sock_type {
        SocketType::Datagram => "datagram",
        SocketType::Stream => "stream",
        SocketType::IcmpEcho => "echo",
    }
}

/// The address family an audit record carries.
fn family_field(family: NetAddrFamily) -> Field<'static> {
    Field {
        key: "family",
        value: FieldValue::Str(match family {
            NetAddrFamily::V4 => "ipv4",
            NetAddrFamily::V6 => "ipv6",
        }),
    }
}

/// The error the caller was given, as an audit record carries it.
fn error_field(err: Errno) -> Field<'static> {
    Field {
        key: "error",
        value: FieldValue::Error(err),
    }
}

/// Emit one structured audit record.
fn emit(audit: &dyn Sink, level: Level, id: EventId, message: &str, fields: &[Field<'_>]) {
    log(
        audit,
        &Event {
            level,
            id,
            message,
            fields,
        },
    );
}

#[cfg(test)]
#[path = "socket_queue_tests.rs"]
mod queue_tests;
