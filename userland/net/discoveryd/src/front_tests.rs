//! Unit tests for the front, over in-process decoder workers: a scripted
//! one, a doomed one, one that lies, and — end to end — the real decoder.

use super::{
    open_fetch, Caller, Fatal, Flight, Front, Host, Protocol, Sockets, ACK_DEADLINE_NS,
    ASKER_WINDOW_NS, FETCH_DEADLINE_NS, FRESH_ACCOUNT_BURST, FRESH_ACCOUNT_RATE,
    MIN_TICK_INTERVAL_NS, OUTBOUND_QUEUE, RELAY_SOURCE_BURST, REPLAY_ACCOUNT_BURST,
    REPLAY_ACCOUNT_RATE, WSD_SOURCE_BURST,
};
use crate::decoder::Decoder;
use crate::events::{
    DECODER_STARTED, DOORBELLS_LOST, HOST_CONFLICTED, PUBLICATION_WITHDRAWN, PUBLISHED,
    REQUEST_DENIED,
};
use crate::grants::Grants;
use crate::query::QUESTIONS_PER_REQUEST;
use crate::questions::FLOOR_RESERVE;
use crate::wire::{
    Edge, FetchRequest, FromDecoder, FromWsd, Reported, ToDecoder, ToWsd, DATAGRAM_HEADER_LEN,
    GROUP_BURST, GROUP_RATE, MAX_FROM_DECODER, WSD_BURST,
};
use crate::wsd_fixtures;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use tairix_abi::discovery_ipc::{
    decode_doorbell, decode_id_reply, Answer, Change, CollectReply, DiscoveryRequest, Entry,
    Families, Query, ServiceTypeField, Standing, Transport, DISCOVERY_MAX_REPLY,
    REQUESTS_PER_ACCOUNT, SESSION_QUEUE_BYTES,
};
use tairix_abi::ipc::IPC_MEMORY_RETRY_NS;
use tairix_abi::net::{
    SocketAddr, SocketDatagram, SocketDelivery, SocketId, SocketLinkEvent, SocketStreamEvent,
    SocketType, StreamCloseReason, WatchedEndpoint,
};
use tairix_abi::net_ipc::{
    DiscoveryPosture, NetAddrFamily, NetAddrState, NetIfAddr, NetIfKind, NetInterfaceStateRecord,
    IF_NAME_LEN, NET_IF_MAX_ADDRS,
};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::time::NANOS_PER_MILLI as MS;
use tairix_abi::time::NANOS_PER_SEC_U64 as SEC;
use tairix_abi::{
    AppIdentity, CapabilityId, CapabilitySummary, Errno, Origin, ProcId, PublisherId, TrustDomain,
};
use tairix_log::{Event, EventId, Sink};
use tairix_net::dns::Name;
use tairix_net::mdns::{Destination, MessageWriter, RData, Record, Section, MAX_QUESTIONS};
use tairix_net::rate::BucketLevel;
use tairix_net::wsd::vectors::{
    probe_id, qnap_probe_matches, QNAP_METADATA, QNAP_NAME, QNAP_PATH, QNAP_PORT, QNAP_SOURCE_PORT,
};
use tairix_net::wsd::{Uuid, MAX_ENDPOINT, MAX_METADATA, MAX_PATH};
use tairix_net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tairix_sandbox::host::EVENT_WORKER_CRASHED;
use tairix_sandbox::loopback::{LoopbackSession, LoopbackSessionLauncher};
use tairix_sandbox::proto::FRAME_HEADER_LEN;
use tairix_sandbox::session::{
    FrameOut, SessionDescriptors, SessionService, SessionStep, SessionTransport,
};
use tairix_sandbox::supervise::SessionLauncher;

const V4: u32 = 1;
const V6: u32 = 2;
const WSD_V4: u32 = 3;
const WSD_V6: u32 = 4;
const PORT: u64 = 0x77;

/// Captures the id of every logged event.
#[derive(Clone, Default)]
struct RecordingSink {
    ids: Rc<RefCell<Vec<EventId>>>,
}

impl RecordingSink {
    fn count(&self, id: EventId) -> usize {
        self.ids.borrow().iter().filter(|seen| **seen == id).count()
    }
}

impl Sink for RecordingSink {
    fn write_event(&self, event: &Event<'_>) {
        self.ids.borrow_mut().push(event.id);
    }
}

/// What the front did to the world, and how the world answers it.
#[derive(Default)]
struct World {
    draws: u8,
    entropy_dead: bool,
    sent: Vec<([u8; IF_NAME_LEN], SocketAddr, Vec<u8>)>,
    wsd_sent: Vec<([u8; IF_NAME_LEN], SocketAddr, Vec<u8>)>,
    rings: Vec<(u64, u32)>,
    /// What refuses every doorbell post, if anything does.
    ring_refusal: Option<Errno>,
    watched: Vec<ProcId>,
    /// Fetch connections opened, by socket.
    opened: Vec<(SocketId, [u8; IF_NAME_LEN], SocketAddr)>,
    open_refused: bool,
    /// What each fetch connection was sent, by socket.
    fetch_sent: Vec<(SocketId, Vec<u8>)>,
    /// The most one send takes, when the stack's buffer is short.
    send_limit: Option<usize>,
    closed: Vec<SocketId>,
    /// The sockets the world's processes serve, as (owner, family, port,
    /// type, bound address).
    serving: Vec<(ProcId, NetAddrFamily, u16, SocketType, [u8; 16])>,
    /// Watches open, by socket, on (owner, family, port).
    watches: Vec<(SocketId, ProcId, NetAddrFamily, u16)>,
    /// Watches ended.
    unwatched: Vec<SocketId>,
    /// The interfaces the stack reports.
    interfaces: Vec<NetInterfaceStateRecord>,
    /// What refuses a reading of the interfaces, if anything does.
    interfaces_refusal: Option<Errno>,
    /// What refuses every watch, if anything does.
    watch_refusal: Option<Errno>,
    /// This computer's host name.
    hostname: Vec<u8>,
}

/// The front's view of the world, shared with the test.
#[derive(Clone, Default)]
struct FakeHost(Rc<RefCell<World>>);

impl Host for FakeHost {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Errno> {
        let mut world = self.0.borrow_mut();
        if world.entropy_dead {
            return Err(Errno::EntropyNotReady);
        }
        world.draws = world.draws.wrapping_add(1);
        out.fill(world.draws);
        Ok(())
    }

    fn transmit(
        &mut self,
        protocol: Protocol,
        interface: [u8; IF_NAME_LEN],
        to: SocketAddr,
        payload: &[u8],
    ) -> Result<(), Errno> {
        let mut world = self.0.borrow_mut();
        let sent = match protocol {
            Protocol::MulticastDns => &mut world.sent,
            Protocol::WsDiscovery => &mut world.wsd_sent,
        };
        sent.push((interface, to, payload.to_vec()));
        Ok(())
    }

    fn fetch_open(
        &mut self,
        interface: [u8; IF_NAME_LEN],
        to: SocketAddr,
    ) -> Result<SocketId, Errno> {
        let mut world = self.0.borrow_mut();
        if world.open_refused {
            return Err(Errno::NetworkUnreachable);
        }
        let socket = 100 + u32::try_from(world.opened.len()).unwrap();
        world.opened.push((socket, interface, to));
        Ok(socket)
    }

    fn fetch_send(&mut self, socket: SocketId, bytes: &[u8]) -> Result<usize, Errno> {
        let mut world = self.0.borrow_mut();
        let taken = world
            .send_limit
            .map_or(bytes.len(), |limit| limit.min(bytes.len()));
        world.fetch_sent.push((socket, bytes[..taken].to_vec()));
        Ok(taken)
    }

    fn fetch_close(&mut self, socket: SocketId) {
        self.0.borrow_mut().closed.push(socket);
    }

    fn ring(&mut self, port: u64, doorbell: &[u8]) -> Result<(), Errno> {
        let mut world = self.0.borrow_mut();
        if let Some(refused) = world.ring_refusal {
            return Err(refused);
        }
        let session = decode_doorbell(doorbell).expect("a doorbell");
        world.rings.push((port, session));
        Ok(())
    }

    fn watch(&mut self, peer: ProcId) -> Result<(), Errno> {
        self.0.borrow_mut().watched.push(peer);
        Ok(())
    }

    fn watch_endpoint(
        &mut self,
        owner: ProcId,
        family: NetAddrFamily,
        port: u16,
        sock_type: SocketType,
    ) -> Result<WatchedEndpoint, Errno> {
        let mut world = self.0.borrow_mut();
        if let Some(refused) = world.watch_refusal {
            return Err(refused);
        }
        let addr = world
            .serving
            .iter()
            .find(|&&(o, f, p, t, _)| o == owner && f == family && p == port && t == sock_type)
            .map(|&(.., addr)| addr)
            .ok_or(Errno::NotFound)?;
        let watch = 500 + u32::try_from(world.watches.len() + world.unwatched.len()).unwrap();
        world.watches.push((watch, owner, family, port));
        Ok(WatchedEndpoint {
            watch,
            local: SocketAddr { family, addr, port },
        })
    }

    fn unwatch(&mut self, watch: SocketId) {
        let mut world = self.0.borrow_mut();
        assert!(
            world.watches.iter().any(|&(open, ..)| open == watch),
            "a watch ended that was not open"
        );
        world.watches.retain(|&(open, ..)| open != watch);
        world.unwatched.push(watch);
    }

    fn discovery_interfaces(&mut self) -> Result<Vec<NetInterfaceStateRecord>, Errno> {
        let world = self.0.borrow();
        world
            .interfaces_refusal
            .map_or_else(|| Ok(world.interfaces.clone()), Err)
    }

    fn hostname(&mut self) -> Result<Vec<u8>, Errno> {
        Ok(self.0.borrow().hostname.clone())
    }
}

/// How a scripted worker answers a relayed datagram.
#[derive(Clone, Copy)]
enum Script {
    Nothing,
    Deadline(Option<u64>),
    Garbage,
    /// An answer to a question no front ever asked.
    Unasked,
    /// A datagram straight back to this peer.
    Reply(IpAddr, u16),
    /// Never acknowledge a stop or a replay.
    Withhold,
    /// End a replay that was never asked for.
    Forge,
    /// Send this many group datagrams, at the instant each datagram came.
    Multicast(u32),
    /// Send this many WS-Discovery group datagrams for each WS-Discovery
    /// datagram, at the instant it came.
    WsdMulticast(u32),
    /// Ask these fetches, by id and address, for each WS-Discovery datagram.
    Fetches(&'static [(u32, [u8; 4])]),
    /// Report every publication asked for live under a wire id the front
    /// never issued.
    ForgePublication,
    /// Report the host record given up on the link of every publication
    /// asked for.
    HostTaken,
    /// Claim every publication asked for under its own label, and answer a
    /// relayed datagram with a frame no decoder sends.
    Claim,
    /// Say a retirement's goodbyes are gone for each relayed datagram.
    Retired,
    /// Give up every publication asked for to conflicting claims.
    Refute,
    /// Name every host record `<label>-2`, as a conflict moves it, and claim
    /// every publication asked for.
    Rename,
    /// Name every host record with a label it could never be moved to.
    ForgeName,
    /// Claim every publication asked for; asked again for one, first give
    /// up the claim it was asked for before, as a report sent before the
    /// withdrawal would arrive.
    Stale,
    /// Answer every host frame that withdraws the record, or moves its
    /// addresses, by giving up the claim before it, as a give-up sent before
    /// that frame was read would arrive.
    HostTakenLate,
}

/// A worker that records every frame, acknowledges every link, stop and
/// replay as a decoder does, and answers ticks with "no deadline".
struct Scripted {
    log: Rc<RefCell<Vec<Vec<u8>>>>,
    script: Script,
    /// The last host frame that left a record, by link.
    hosts: Vec<([u8; IF_NAME_LEN], u64)>,
    /// The publish frame each publication was last asked for under, by link.
    asked: Vec<([u8; IF_NAME_LEN], u32, u64)>,
}

fn encoded(frame: &FromDecoder<'_>) -> Vec<u8> {
    let mut out = vec![0u8; MAX_FROM_DECODER];
    let len = frame.encode(&mut out).expect("fits");
    out.truncate(len);
    out
}

impl Scripted {
    /// Answer a relayed datagram as the script says.
    fn on_datagram(&self, now: u64, interface: [u8; IF_NAME_LEN], out: &mut dyn FrameOut) {
        match self.script {
            Script::Nothing
            | Script::Withhold
            | Script::WsdMulticast(_)
            | Script::Fetches(_)
            | Script::ForgePublication
            | Script::HostTaken
            | Script::Refute
            | Script::Rename
            | Script::ForgeName
            | Script::Stale
            | Script::HostTakenLate => {}
            Script::Garbage | Script::Claim => {
                let _ = out.frame(b"\x09nonsense");
            }
            Script::Retired => {
                let _ = out.frame(&encoded(&FromDecoder::Retired));
            }
            Script::Forge => {
                let _ = out.frame(&encoded(&FromDecoder::Replayed { token: 0 }));
            }
            Script::Deadline(at) => {
                let _ = out.frame(&encoded(&FromDecoder::Deadline(at)));
            }
            Script::Unasked => {
                let _ = out.frame(&encoded(&FromDecoder::Answer(Entry::Answer {
                    request: 999,
                    interface,
                    change: Change::Added,
                    ttl: 1,
                    answer: Answer::Instance { label: b"x" },
                })));
            }
            Script::Reply(addr, port) => {
                let _ = out.frame(&encoded(&FromDecoder::Transmit {
                    interface,
                    at: now,
                    to: Destination::Peer { addr, port },
                    payload: b"reply",
                }));
            }
            Script::Multicast(count) => {
                for _ in 0..count {
                    let _ = out.frame(&encoded(&FromDecoder::Transmit {
                        interface,
                        at: now,
                        to: Destination::Group,
                        payload: b"query",
                    }));
                }
            }
        }
    }

    /// Answer a host frame as the script says.
    fn on_host(
        &mut self,
        interface: [u8; IF_NAME_LEN],
        claim: u64,
        label: &[u8],
        out: &mut dyn FrameOut,
    ) {
        let before = self
            .hosts
            .iter()
            .find(|&&(link, _)| link == interface)
            .map(|&(_, claim)| claim);
        self.hosts.retain(|&(link, _)| link != interface);
        if !label.is_empty() {
            self.hosts.push((interface, claim));
        }
        let renamed = [label, b"-2"].concat();
        let said = match self.script {
            Script::Rename if !label.is_empty() => FromDecoder::HostNamed {
                interface,
                claim,
                label: &renamed,
            },
            Script::ForgeName if !label.is_empty() => FromDecoder::HostNamed {
                interface,
                claim,
                label: b"stranger",
            },
            Script::HostTakenLate => match before {
                Some(claim) => FromDecoder::HostConflicted { interface, claim },
                None => return,
            },
            _ => return,
        };
        let _ = out.frame(&encoded(&said));
    }

    /// Answer a publication as the script says.
    fn on_publish(
        &mut self,
        interface: [u8; IF_NAME_LEN],
        (publication, claim): (u32, u64),
        instance: &[u8],
        out: &mut dyn FrameOut,
    ) {
        let before = self
            .asked
            .iter()
            .find(|&&(link, asked, _)| link == interface && asked == publication)
            .map(|&(.., claim)| claim);
        self.asked
            .retain(|&(link, asked, _)| link != interface || asked != publication);
        self.asked.push((interface, publication, claim));
        let live = FromDecoder::Publication {
            interface,
            publication,
            claim,
            reported: Reported::Live { label: instance },
        };
        let said = match self.script {
            Script::Claim | Script::Rename => live,
            Script::Stale => {
                if let Some(before) = before {
                    let _ = out.frame(&encoded(&FromDecoder::Publication {
                        interface,
                        publication,
                        claim: before,
                        reported: Reported::Conflicted,
                    }));
                }
                live
            }
            Script::ForgePublication => FromDecoder::Publication {
                interface,
                publication: publication + 100,
                claim,
                reported: Reported::Live { label: b"x" },
            },
            Script::HostTaken => {
                let Some(&(_, claim)) = self.hosts.iter().find(|&&(link, _)| link == interface)
                else {
                    return;
                };
                FromDecoder::HostConflicted { interface, claim }
            }
            Script::Refute => FromDecoder::Publication {
                interface,
                publication,
                claim,
                reported: Reported::Conflicted,
            },
            _ => return,
        };
        let _ = out.frame(&encoded(&said));
    }
}

impl SessionService for Scripted {
    fn handle(&mut self, request: &[u8], out: &mut dyn FrameOut) -> SessionStep {
        self.log.borrow_mut().push(request.to_vec());
        match ToDecoder::decode(request) {
            Ok(ToDecoder::Tick { .. }) => {
                let _ = out.frame(&encoded(&FromDecoder::Deadline(None)));
            }
            Ok(ToDecoder::Link {
                interface, edge, ..
            }) => {
                let up = matches!(edge, Edge::Up(_));
                let _ = out.frame(&encoded(&FromDecoder::Linked { interface, up }));
            }
            Ok(ToDecoder::Stop { question }) if !matches!(self.script, Script::Withhold) => {
                let _ = out.frame(&encoded(&FromDecoder::Stopped { question }));
            }
            Ok(ToDecoder::Replay { token, .. }) if !matches!(self.script, Script::Withhold) => {
                let _ = out.frame(&encoded(&FromDecoder::Replayed { token }));
            }
            Ok(ToDecoder::Retire { .. }) if !matches!(self.script, Script::Withhold) => {
                let _ = out.frame(&encoded(&FromDecoder::Retired));
            }
            Ok(ToDecoder::Host {
                interface,
                claim,
                label,
                ..
            }) => self.on_host(interface, claim, label, out),
            Ok(ToDecoder::Publish {
                interface,
                publication,
                claim,
                instance,
                ..
            }) => self.on_publish(interface, (publication, claim), instance, out),
            Ok(ToDecoder::Datagram { now, interface, .. }) => {
                self.on_datagram(now, interface, out);
            }
            Ok(ToDecoder::Wsd(ToWsd::Datagram { now, interface, .. })) => match self.script {
                Script::WsdMulticast(count) => {
                    for _ in 0..count {
                        let _ = out.frame(&encoded(&FromDecoder::Wsd(FromWsd::Transmit {
                            interface,
                            at: now,
                            payload: b"probe",
                        })));
                    }
                }
                Script::Fetches(fetches) => {
                    for &(fetch, octets) in fetches {
                        let _ =
                            out.frame(&encoded(&FromDecoder::Wsd(FromWsd::Fetch(FetchRequest {
                                interface,
                                fetch,
                                addr: IpAddr::V4(Ipv4Addr::from(octets)),
                                port: 5357,
                                path: "/meta",
                                endpoint: "urn:uuid:0001",
                                name: None,
                            }))));
                    }
                }
                _ => {}
            },
            _ => {}
        }
        SessionStep::Continue
    }
}

/// A launched worker: a scripted one, or one whose transport has died.
enum Worker {
    Healthy(LoopbackSession<Scripted>),
    Doomed,
}

impl SessionTransport for Worker {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        match self {
            Self::Healthy(session) => session.read(buf),
            Self::Doomed => Err(Errno::BrokenPipe),
        }
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        match self {
            Self::Healthy(session) => session.write(buf),
            Self::Doomed => Ok(buf.len()),
        }
    }

    fn descriptors(&self) -> Option<SessionDescriptors> {
        None
    }

    fn dispose(self) -> Option<i32> {
        None
    }
}

/// Launches scripted workers, except where the script says a launch is
/// doomed.
struct Workers {
    doomed: VecDeque<bool>,
    log: Rc<RefCell<Vec<Vec<u8>>>>,
    launches: Rc<RefCell<usize>>,
    script: Script,
}

impl SessionLauncher for Workers {
    type Transport = Worker;

    fn launch(&mut self) -> Result<Worker, Errno> {
        *self.launches.borrow_mut() += 1;
        if self.doomed.pop_front().unwrap_or(false) {
            return Ok(Worker::Doomed);
        }
        Ok(Worker::Healthy(LoopbackSession::new(Scripted {
            log: self.log.clone(),
            script: self.script,
            hosts: Vec::new(),
            asked: Vec::new(),
        })))
    }
}

struct Harness {
    front: Front<Workers, RecordingSink, FakeHost>,
    sink: RecordingSink,
    world: FakeHost,
    log: Rc<RefCell<Vec<Vec<u8>>>>,
    launches: Rc<RefCell<usize>>,
}

fn sockets() -> Sockets {
    Sockets {
        v4: Some(V4),
        v6: Some(V6),
        wsd_v4: Some(WSD_V4),
        wsd_v6: Some(WSD_V6),
    }
}

fn harness_with(world: FakeHost, doomed: &[bool], script: Script) -> Harness {
    {
        let mut world = world.0.borrow_mut();
        if world.interfaces.is_empty() {
            world.interfaces.push(eth0(DiscoveryPosture::Browse));
        }
    }
    let sink = RecordingSink::default();
    let log = Rc::new(RefCell::new(Vec::new()));
    let launches = Rc::new(RefCell::new(0));
    let workers = Workers {
        doomed: doomed.iter().copied().collect(),
        log: log.clone(),
        launches: launches.clone(),
        script,
    };
    Harness {
        front: Front::new(
            workers,
            sink.clone(),
            world.clone(),
            sockets(),
            Grants::default(),
        )
        .expect("the buffers commit"),
        sink,
        world,
        log,
        launches,
    }
}

fn harness(script: Script) -> Harness {
    harness_with(FakeHost::default(), &[], script)
}

/// One turn of each direction, as a wait-set would give.
fn turn<L: SessionLauncher>(front: &mut Front<L, RecordingSink, FakeHost>, now: u64) {
    for _ in 0..8 {
        while front.wants_write() {
            front.on_decoder_writable(now);
        }
        if !front.wants_read() {
            break;
        }
        front.on_decoder_readable(now);
    }
}

/// Start the first decoder at `now`, flush its configuration, and bring
/// `eth0` up on the IPv4 socket.
fn started(h: &mut Harness, now: u64) {
    h.front.on_wake(now).expect("keys draw");
    turn(&mut h.front, now);
    link(&mut h.front, now, V4, b"eth0", true);
}

fn link<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    socket: u32,
    name: &[u8],
    up: bool,
) {
    // Discovery runs on an interface only once its posture is read.
    if up {
        front.on_interfaces(now);
    }
    front.on_delivery(
        now,
        &SocketDelivery::Link(SocketLinkEvent {
            socket,
            interface: iface(name),
            up,
        }),
    );
    turn(front, now);
}

fn iface(name: &[u8]) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out
}

fn from(last: u8, on_link: bool, payload: &[u8]) -> SocketDatagram<'_> {
    from_on(b"eth0", last, on_link, payload)
}

fn from_on<'a>(name: &[u8], last: u8, on_link: bool, payload: &'a [u8]) -> SocketDatagram<'a> {
    let mut addr = [0u8; 16];
    addr[..4].copy_from_slice(&[192, 168, 1, last]);
    SocketDatagram {
        socket: V4,
        interface: iface(name),
        source: SocketAddr {
            family: NetAddrFamily::V4,
            addr,
            port: 5353,
        },
        source_on_link: on_link,
        to_group: true,
        received_at: tairix_abi::time::Duration64::ZERO,
        payload,
    }
}

/// A WS-Discovery datagram from `192.168.1.<last>` on `eth0`.
fn wsd_from(last: u8, on_link: bool, payload: &[u8]) -> SocketDatagram<'_> {
    let mut datagram = from(last, on_link, payload);
    datagram.socket = WSD_V4;
    datagram.source.port = 3702;
    datagram
}

fn deliver<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    datagram: &SocketDatagram<'_>,
) {
    front.on_delivery(now, &SocketDelivery::Datagram(*datagram));
}

/// The frames the workers saw.
fn seen(log: &Rc<RefCell<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
    log.borrow().clone()
}

fn relayed_payloads(log: &Rc<RefCell<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
    seen(log)
        .iter()
        .filter_map(|frame| match ToDecoder::decode(frame) {
            Ok(ToDecoder::Datagram { payload, .. }) => Some(payload.to_vec()),
            _ => None,
        })
        .collect()
}

fn told(log: &Rc<RefCell<Vec<Vec<u8>>>>) -> Vec<&'static str> {
    seen(log)
        .iter()
        .map(|frame| match ToDecoder::decode(frame) {
            Ok(ToDecoder::Configure { .. }) => "configure",
            Ok(ToDecoder::Datagram { .. }) => "datagram",
            Ok(ToDecoder::Tick { .. }) => "tick",
            Ok(ToDecoder::Link {
                edge: Edge::Up(_), ..
            }) => "up",
            Ok(ToDecoder::Link {
                edge: Edge::Down, ..
            }) => "down",
            Ok(ToDecoder::Ask { .. }) => "ask",
            Ok(ToDecoder::Stop { .. }) => "stop",
            Ok(ToDecoder::Replay { .. }) => "replay",
            Ok(ToDecoder::Wsd(_)) => "wsd",
            Ok(ToDecoder::Host { addresses, .. }) if addresses.is_empty() => "unhost",
            Ok(ToDecoder::Host { .. }) => "host",
            Ok(ToDecoder::Publish { .. }) => "publish",
            Ok(ToDecoder::Withdraw { .. }) => "withdraw",
            Ok(ToDecoder::Retire { .. }) => "retire",
            Err(_) => "?",
        })
        .collect()
}

/// A caller of the discovery endpoint.
fn origin(proc_byte: u8, caps: &[CapabilityId], app: Option<AppIdentity>) -> Origin {
    let mut summary = CapabilitySummary::EMPTY;
    for &cap in caps {
        summary.insert(cap);
    }
    let origin = Origin::new(
        TrustDomain::User,
        1000 + u32::from(proc_byte),
        100,
        u64::from(proc_byte),
        ProcId::from_raw([proc_byte; 16]),
        summary,
        tairix_abi::ORIGIN_CONSOLE_NONE,
    );
    match app {
        Some(app) => origin.with_app(app),
        None => origin,
    }
}

fn printer_app() -> AppIdentity {
    AppIdentity::new("os.example.printing", PublisherId::from_raw([7; 32])).unwrap()
}

/// A caller owning exactly the ports listed.
struct Owning<'a> {
    origin: &'a Origin,
    ports: &'a [u64],
}

impl Caller for Owning<'_> {
    fn origin(&self) -> &Origin {
        self.origin
    }

    fn owns_port(&self, port: u64) -> bool {
        self.ports.contains(&port)
    }
}

fn call<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    who: &Origin,
    request: &DiscoveryRequest<'_>,
) -> Vec<u8> {
    call_as(
        front,
        now,
        &Owning {
            origin: who,
            ports: &[PORT],
        },
        request,
    )
}

fn call_as<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    caller: &dyn Caller,
    request: &DiscoveryRequest<'_>,
) -> Vec<u8> {
    let mut bytes = vec![0u8; 512];
    let len = request.encode(&mut bytes).expect("encodes");
    let mut reply = vec![0u8; DISCOVERY_MAX_REPLY];
    let len = front.serve(now, caller, &bytes[..len], &mut reply);
    reply.truncate(len);
    turn(front, now);
    reply
}

fn ipp() -> ServiceTypeField<'static> {
    ServiceTypeField {
        name: b"ipp",
        transport: Transport::Tcp,
    }
}

/// Open a session for `who` and browse `_ipp._tcp` in it.
fn browse<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    who: &Origin,
) -> Result<(u32, u32), Errno> {
    let session = decode_id_reply(&call(
        front,
        now,
        who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))?;
    let request = decode_id_reply(&call(
        front,
        now,
        who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Browse { service: ipp() },
        },
    ))?;
    Ok((session, request))
}

/// Collect a session, returning each entry as `(request, kind, text)`.
fn collected<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    who: &Origin,
    session: u32,
) -> Vec<(u32, &'static str, Vec<u8>)> {
    let reply = call(
        front,
        0,
        who,
        &DiscoveryRequest::Collect {
            session,
            capacity: u32::try_from(DISCOVERY_MAX_REPLY).unwrap(),
        },
    );
    let parsed = CollectReply::parse(&reply).expect("a collect reply");
    parsed
        .entries()
        .map(|entry| match entry {
            Entry::Answer {
                request,
                change,
                answer: Answer::Instance { label },
                ..
            } => (
                request,
                match change {
                    Change::Added => "added",
                    Change::Refreshed => "refreshed",
                    Change::Retired => "retired",
                },
                label.to_vec(),
            ),
            Entry::Answer {
                request,
                answer: Answer::Computer { name, .. },
                ..
            } => (request, "computer", name.as_bytes().to_vec()),
            Entry::Answer { request, .. } => (request, "answer", Vec::new()),
            Entry::Flush { request, .. } => (request, "flush", Vec::new()),
            Entry::Lost { request } => (request, "lost", Vec::new()),
            Entry::Publication {
                request,
                standing: Standing::Live { label, host },
                ..
            } => (request, "live", [label, b"@", host].concat()),
            Entry::Publication {
                request,
                standing: Standing::Lapsed,
                ..
            } => (request, "lapsed", Vec::new()),
            Entry::Publication {
                request,
                standing: Standing::Conflicted,
                ..
            } => (request, "conflicted", Vec::new()),
            Entry::Released { request } => (request, "released", Vec::new()),
        })
        .collect()
}

#[test]
fn the_first_decoder_is_due_at_once_and_is_keyed_before_anything_else() {
    let mut h = harness(Script::Nothing);
    assert_eq!(h.front.wake_at(), Some(0));
    h.front.on_wake(0).expect("keys draw");
    turn(&mut h.front, 0);
    match ToDecoder::decode(&seen(&h.log)[0]) {
        Ok(ToDecoder::Configure { cache_key, rng_key }) => {
            // The first draw keyed the answer fingerprints.
            assert!(cache_key.iter().all(|byte| *byte == 2));
            assert!(rng_key.iter().all(|byte| *byte == 3));
        }
        other => panic!("the first frame configures, not {other:?}"),
    }
    assert_eq!(h.sink.count(DECODER_STARTED), 1);
    assert_eq!(
        h.front.wake_at(),
        None,
        "a live, quiet decoder needs no wake"
    );
}

#[test]
fn a_link_is_told_the_decoder_once_and_only_then_is_relayed_from() {
    let mut h = harness(Script::Nothing);
    h.front.on_wake(0).expect("keys draw");
    turn(&mut h.front, 0);
    deliver(&mut h.front, MS, &from(9, true, b"before"));
    link(&mut h.front, MS, V4, b"eth0", true);
    // The IPv6 socket rides the same link: nothing more to tell.
    link(&mut h.front, MS, V6, b"eth0", true);
    deliver(&mut h.front, MS, &from(9, true, b"after"));
    turn(&mut h.front, MS);
    assert_eq!(told(&h.log), ["configure", "up", "datagram"]);
    assert_eq!(relayed_payloads(&h.log), [b"after".to_vec()]);
}

#[test]
fn an_on_link_datagram_is_relayed_unread_and_an_off_link_one_never() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"\x00\x01anything at all"));
    deliver(&mut h.front, MS, &from(10, false, b"off link"));
    turn(&mut h.front, MS);
    assert_eq!(
        relayed_payloads(&h.log),
        [b"\x00\x01anything at all".to_vec()]
    );
}

#[test]
fn a_flooding_sender_is_held_to_its_budget_and_a_neighbour_still_relayed() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    for _ in 0..500 {
        deliver(&mut h.front, MS, &from(9, true, b"flood"));
        turn(&mut h.front, MS);
    }
    deliver(&mut h.front, MS, &from(10, true, b"neighbour"));
    turn(&mut h.front, MS);
    let payloads = relayed_payloads(&h.log);
    let flood = payloads.iter().filter(|p| p.as_slice() == b"flood").count();
    assert_eq!(flood, RELAY_SOURCE_BURST as usize);
    assert_eq!(payloads.last().map(Vec::as_slice), Some(&b"neighbour"[..]));
}

#[test]
fn a_full_queue_holds_one_datagram_and_stops_the_drain_until_it_has_room() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let large = vec![0xC3u8; 8_000];
    let mut accepted = 0usize;
    while h.front.wants_deliveries() {
        deliver(&mut h.front, MS, &from(9, true, &large));
        accepted += 1;
        assert!(accepted < 64, "the queue is bounded");
    }
    deliver(&mut h.front, MS, &from(9, true, b"ignored"));
    turn(&mut h.front, MS);
    assert!(h.front.wants_deliveries(), "room made, the drain resumes");
    let payloads = relayed_payloads(&h.log);
    assert_eq!(payloads.len(), accepted, "the held datagram arrived too");
    assert!(payloads.iter().all(|p| p.as_slice() != b"ignored"));
}

#[test]
fn a_deadline_is_answered_by_one_tick_no_sooner_than_the_floor() {
    let mut h = harness(Script::Deadline(Some(5 * MS)));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.front.wake_at(), Some(MIN_TICK_INTERVAL_NS));
    h.front.on_wake(5 * MS).expect("no start due");
    turn(&mut h.front, 5 * MS);
    assert!(!told(&h.log).contains(&"tick"));
    h.front.on_wake(MIN_TICK_INTERVAL_NS).expect("no start due");
    assert_eq!(h.front.wake_at(), None, "one tick outstanding");
    turn(&mut h.front, MIN_TICK_INTERVAL_NS);
    assert_eq!(told(&h.log).iter().filter(|&&t| t == "tick").count(), 1);
    assert_eq!(h.front.wake_at(), None);
}

#[test]
fn a_tick_with_no_room_waits_for_the_queue_to_drain_rather_than_a_timer() {
    let mut h = harness(Script::Deadline(Some(5 * MS)));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    let exact = vec![0x3Cu8; OUTBOUND_QUEUE / 32 - FRAME_HEADER_LEN - DATAGRAM_HEADER_LEN];
    while h.front.wants_deliveries() {
        deliver(&mut h.front, MS, &from(10, true, &exact));
    }
    let now = 20 * MS;
    h.front.on_wake(now).expect("no start due");
    assert_eq!(h.front.wake_at(), None, "an owed tick is not a timer");
    turn(&mut h.front, now);
    let frames = told(&h.log);
    let tick = frames
        .iter()
        .position(|&t| t == "tick")
        .expect("sent once drained");
    let last = frames
        .iter()
        .rposition(|&t| t == "datagram")
        .expect("relayed");
    assert!(tick > last, "the held datagram went first");
}

#[test]
fn a_session_needs_cap_net_and_its_owner_is_watched_once() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let stranger = origin(3, &[], None);
    assert_eq!(
        decode_id_reply(&call(
            &mut h.front,
            0,
            &stranger,
            &DiscoveryRequest::Open { deliver_port: PORT }
        )),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(h.sink.count(REQUEST_DENIED), 1);
    let who = origin(4, &[CapabilityId::NET], None);
    for _ in 0..2 {
        assert!(decode_id_reply(&call(
            &mut h.front,
            0,
            &who,
            &DiscoveryRequest::Open { deliver_port: PORT }
        ))
        .is_ok());
    }
    assert_eq!(h.world.0.borrow().watched, [ProcId::from_raw([4; 16])]);
}

/// A doorbell rings with this service's identity, so it may only name a
/// port its caller drains; a refusal changes nothing and is audited.
#[test]
fn a_doorbell_may_only_name_a_port_its_caller_owns() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let who = origin(4, &[CapabilityId::NET], None);
    let elsewhere = Owning {
        origin: &who,
        ports: &[],
    };
    assert_eq!(
        decode_id_reply(&call_as(
            &mut h.front,
            0,
            &elsewhere,
            &DiscoveryRequest::Open { deliver_port: PORT }
        )),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(h.sink.count(REQUEST_DENIED), 1);
    assert!(h.world.0.borrow().watched.is_empty(), "nothing was held");
    assert!(decode_id_reply(&call(
        &mut h.front,
        0,
        &who,
        &DiscoveryRequest::Open { deliver_port: PORT }
    ))
    .is_ok());
}

#[test]
fn a_browse_is_admitted_by_a_grant_or_by_discover_all_and_refused_otherwise() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let plain = origin(5, &[CapabilityId::NET], Some(printer_app()));
    assert_eq!(
        browse(&mut h.front, 0, &plain),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(h.sink.count(REQUEST_DENIED), 1);
    let all = origin(
        6,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    assert!(browse(&mut h.front, 0, &all).is_ok());

    let publisher = "0707070707070707070707070707070707070707070707070707070707070707";
    let store = alloc::format!("browse os.example.printing {publisher} _ipp._tcp\n");
    let world = FakeHost::default();
    let mut granted = harness_with(world, &[], Script::Nothing);
    granted.front.grants = Grants::load(store.as_bytes()).expect("a well-formed store");
    started(&mut granted, 0);
    assert!(browse(&mut granted.front, 0, &plain).is_ok());
    // The grant is the bundle's: the same bundle under another publisher,
    // or another bundle, holds nothing.
    let impostor = AppIdentity::new("os.example.printing", PublisherId::from_raw([8; 32])).unwrap();
    let other = origin(7, &[CapabilityId::NET], Some(impostor));
    assert_eq!(
        browse(&mut granted.front, 0, &other),
        Err(Errno::PermissionDenied)
    );
    let ungranted = origin(8, &[CapabilityId::NET], None);
    assert_eq!(
        browse(&mut granted.front, 0, &ungranted),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn the_type_enumeration_needs_discover_all_and_a_host_lookup_only_cap_net() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let plain = origin(9, &[CapabilityId::NET], None);
    let session = decode_id_reply(&call(
        &mut h.front,
        0,
        &plain,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap();
    assert_eq!(
        decode_id_reply(&call(
            &mut h.front,
            0,
            &plain,
            &DiscoveryRequest::Start {
                session,
                query: Query::Types
            }
        )),
        Err(Errno::PermissionDenied)
    );
    let host = Name::encode("printer.local").unwrap();
    assert!(decode_id_reply(&call(
        &mut h.front,
        0,
        &plain,
        &DiscoveryRequest::Start {
            session,
            query: Query::Host {
                name: host.as_wire(),
                families: Families::BOTH
            }
        }
    ))
    .is_ok());
    assert!(told(&h.log).contains(&"ask"));
}

#[test]
fn a_session_is_its_owners_alone() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    let owner = origin(
        10,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut h.front, 0, &owner).unwrap();
    let thief = origin(
        11,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    for stolen in [
        DiscoveryRequest::Collect {
            session,
            capacity: 8192,
        },
        DiscoveryRequest::Stop { session, request },
        DiscoveryRequest::Close { session },
    ] {
        assert_eq!(
            decode_status_reply(&call(&mut h.front, 0, &thief, &stolen)),
            Err(Errno::NotFound)
        );
    }
}

#[test]
fn a_decoder_that_answers_a_question_never_asked_is_condemned() {
    let mut h = harness(Script::Unasked);
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert!(!h.front.wants_deliveries());
}

/// An acknowledgement withheld holds question slots and charges hostage,
/// so it condemns the decoder once its deadline passes — and not before.
#[test]
fn a_withheld_acknowledgement_condemns_the_decoder_at_its_deadline() {
    let mut h = harness(Script::Withhold);
    started(&mut h, 0);
    let who = origin(
        4,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut h.front, 0, &who).expect("browsing");
    let stopped = call(
        &mut h.front,
        MS,
        &who,
        &DiscoveryRequest::Stop { session, request },
    );
    assert!(decode_status_reply(&stopped).is_ok());
    assert!(h
        .front
        .wake_at()
        .is_some_and(|at| at <= MS + ACK_DEADLINE_NS));
    h.front.on_wake(MS + ACK_DEADLINE_NS - 1).expect("wakes");
    turn(&mut h.front, MS + ACK_DEADLINE_NS - 1);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    h.front.on_wake(MS + ACK_DEADLINE_NS).expect("wakes");
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert!(!h.front.wants_deliveries());
}

/// The end of a replay nobody asked for is a lie.
#[test]
fn an_unprompted_replay_end_condemns_the_decoder() {
    let mut h = harness(Script::Forge);
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
}

#[test]
fn a_decoder_that_sends_a_frame_no_decoder_sends_is_condemned() {
    let mut h = harness(Script::Garbage);
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert!(!h.front.wants_deliveries());
    assert!(h.front.wake_at().is_some_and(|at| at > MS));
}

/// Every group datagram the budget holds is sent.
#[test]
fn group_datagrams_within_the_budget_are_sent() {
    let mut h = harness(Script::Multicast(GROUP_BURST));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert_eq!(h.world.0.borrow().sent.len(), GROUP_BURST as usize);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
}

/// A decoder spends the group budget exactly as the front charges it, so one
/// datagram past it is no datagram an honest decoder sends.
#[test]
fn a_decoder_sending_past_its_group_budget_is_condemned() {
    let mut h = harness(Script::Multicast(GROUP_BURST + 1));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert_eq!(h.world.0.borrow().sent.len(), GROUP_BURST as usize);
}

/// A replacement decoder is handed the budget its predecessor left, so a
/// restart buys no fresh burst.
#[test]
fn a_replacement_decoder_spends_what_its_predecessor_left() {
    let mut h = harness(Script::Multicast(GROUP_BURST + 1));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    let at = h.front.wake_at().expect("a replacement is due");
    h.front.on_wake(at).expect("keys draw");
    turn(&mut h.front, at);
    let handed: Vec<BucketLevel> = seen(&h.log)
        .iter()
        .filter_map(|frame| match ToDecoder::decode(frame) {
            Ok(ToDecoder::Link {
                edge: Edge::Up(budgets),
                ..
            }) => Some(budgets.group),
            _ => None,
        })
        .collect();
    assert_eq!(
        handed,
        [
            BucketLevel {
                scaled: u64::from(GROUP_BURST) * SEC,
                at: 0
            },
            BucketLevel { scaled: 0, at: MS }
        ]
    );
    let refilled = tairix_net::rate::TokenBucket::with_level(GROUP_BURST, GROUP_RATE, handed[1]);
    assert!(!refilled.ready(tairix_abi::time::Duration64::from_nanos(MS), 0));
}

#[test]
fn a_direct_reply_goes_only_to_a_peer_just_relayed_from() {
    let asker = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));
    let mut h = harness(Script::Reply(asker, 5353));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert_eq!(h.world.0.borrow().sent.len(), 1, "answered the asker");
    let stranger = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
    let mut h = harness(Script::Reply(stranger, 5353));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert!(
        h.world.0.borrow().sent.is_empty(),
        "never a peer it did not hear"
    );
}

#[test]
fn a_direct_reply_is_owed_only_for_a_while_after_the_asker_was_heard() {
    let asker = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));
    let mut h = harness(Script::Reply(asker, 5353));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert_eq!(h.world.0.borrow().sent.len(), 1);
    // The scripted reply to a second datagram from someone else, long after,
    // names the first asker, whose window has closed.
    let late = MS + ASKER_WINDOW_NS + MS;
    deliver(&mut h.front, late, &from(10, true, b"q"));
    turn(&mut h.front, late);
    assert_eq!(h.world.0.borrow().sent.len(), 1, "the window closed");
}

#[test]
fn a_crashed_decoder_is_replaced_after_the_pace_and_told_everything_again() {
    let mut h = harness_with(FakeHost::default(), &[true], Script::Nothing);
    h.front.on_wake(0).expect("keys draw");
    link(&mut h.front, 0, V4, b"eth0", true);
    h.front.on_decoder_readable(10 * MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert!(!h.front.wants_deliveries(), "nothing is relayed to no one");
    let due = h.front.wake_at().expect("a replacement is scheduled");
    assert!(due > 10 * MS);
    h.front.on_wake(due - 1).expect("keys draw");
    assert_eq!(*h.launches.borrow(), 1, "not before its time");
    h.front.on_wake(due).expect("keys draw");
    turn(&mut h.front, due);
    assert_eq!(*h.launches.borrow(), 2);
    assert_eq!(h.sink.count(DECODER_STARTED), 2);
    // The replacement is keyed afresh and told the link its predecessor had.
    let frames = seen(&h.log);
    match ToDecoder::decode(&frames[0]) {
        Ok(ToDecoder::Configure { cache_key, .. }) => {
            assert!(cache_key.iter().all(|byte| *byte == 4));
        }
        other => panic!("the replacement is configured first, not {other:?}"),
    }
    assert_eq!(told(&h.log), ["configure", "up"]);
    assert!(h.front.wants_deliveries());
}

#[test]
fn without_entropy_no_decoder_is_started_and_the_front_stops() {
    let world = FakeHost::default();
    let mut h = harness_with(world.clone(), &[], Script::Nothing);
    world.0.borrow_mut().entropy_dead = true;
    assert_eq!(
        h.front.on_wake(0),
        Err(Fatal::Entropy(Errno::EntropyNotReady))
    );
    assert_eq!(*h.launches.borrow(), 0);
    assert!(!h.front.wants_deliveries());
}

/// A multicast DNS response carrying `records`.
fn response(records: &[Record]) -> Vec<u8> {
    let mut out = vec![0u8; 1200];
    let mut writer = MessageWriter::new(&mut out, 0, true).expect("room for a header");
    for record in records {
        assert!(writer.push_record(Section::Answer, record));
    }
    let len = writer.finish();
    out.truncate(len);
    out
}

fn printer(label: &[u8], ttl: u32) -> Record {
    let instance =
        Name::from_labels(&[label, b"_ipp", b"_tcp", b"local"]).expect("an instance name");
    let mut record = Record::shared(
        Name::encode("_ipp._tcp.local").unwrap(),
        RData::Ptr(instance),
    );
    record.ttl = ttl;
    record
}

type RealFront = Front<LoopbackSessionLauncher<fn() -> Decoder>, RecordingSink, FakeHost>;

fn real() -> (RealFront, RecordingSink, FakeHost) {
    let sink = RecordingSink::default();
    let world = FakeHost::default();
    world
        .0
        .borrow_mut()
        .interfaces
        .push(eth0(DiscoveryPosture::Browse));
    let mut front = Front::new(
        LoopbackSessionLauncher::new(Decoder::new as fn() -> Decoder),
        sink.clone(),
        world.clone(),
        sockets(),
        Grants::default(),
    )
    .expect("the buffers commit");
    front.on_wake(0).expect("keys draw");
    turn(&mut front, 0);
    link(&mut front, 0, V4, b"eth0", true);
    (front, sink, world)
}

#[test]
fn end_to_end_a_browse_asks_the_segment_and_is_rung_for_what_it_hears() {
    let (mut front, sink, world) = real();
    let who = origin(
        20,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut front, 0, &who).unwrap();
    // The query goes out on the next tick, to the group, on IPv4 alone.
    let due = front.wake_at().expect("the question is due");
    front.on_wake(due).expect("no start due");
    turn(&mut front, due);
    let sent = world.0.borrow().sent.clone();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|(interface, to, _)| {
        *interface == iface(b"eth0") && to.port == 5353 && to.family == NetAddrFamily::V4
    }));

    deliver(
        &mut front,
        due + MS,
        &from(9, true, &response(&[printer(b"Hall Printer", 4500)])),
    );
    turn(&mut front, due + MS);
    assert_eq!(world.0.borrow().rings, [(PORT, session)], "rung once");
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "added", b"Hall Printer".to_vec())]
    );
    assert_eq!(sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn end_to_end_a_link_that_goes_down_flushes_what_was_learned_on_it() {
    let (mut front, _, world) = real();
    let who = origin(
        21,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut front, 0, &who).unwrap();
    deliver(
        &mut front,
        MS,
        &from(9, true, &response(&[printer(b"Lobby", 4500)])),
    );
    turn(&mut front, MS);
    assert_eq!(collected(&mut front, &who, session).len(), 1);
    link(&mut front, 2 * MS, V4, b"eth0", false);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "flush", Vec::new())]
    );
    assert_eq!(world.0.borrow().rings.len(), 2);
}

/// Hear the hall printer announced at `now`: an answer to a browse of
/// `_ipp._tcp`, which rings its session.
fn hear_printer(front: &mut RealFront, now: u64) {
    deliver(
        front,
        now,
        &from(9, true, &response(&[printer(b"Hall", 4500)])),
    );
    turn(front, now);
}

/// What one sync of the room watches did: the ports watched and unwatched.
fn room_watches(front: &mut RealFront) -> (Vec<u64>, Vec<u64>) {
    let (mut watched, mut unwatched) = (Vec::new(), Vec::new());
    front.sync_room_watches(
        &mut |port| {
            watched.push(port);
            true
        },
        &mut |port| unwatched.push(port),
    );
    (watched, unwatched)
}

/// A doorbell the service's own IPC budget refused is owed, its port watched
/// for room, and posted on the room wake. Regression: a `LimitExceeded` was
/// taken as rung, so the client was never told its answers waited.
#[test]
fn end_to_end_a_doorbell_the_budget_refused_is_posted_on_the_room_wake() {
    let (mut front, _, world) = real();
    let who = origin(
        25,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut front, 0, &who).unwrap();
    world.0.borrow_mut().ring_refusal = Some(Errno::LimitExceeded);
    hear_printer(&mut front, MS);
    assert!(world.0.borrow().rings.is_empty(), "refused");
    assert_eq!(room_watches(&mut front), (vec![PORT], vec![]));
    world.0.borrow_mut().ring_refusal = None;
    front.retry_rings();
    assert_eq!(world.0.borrow().rings, [(PORT, session)]);
    assert_eq!(room_watches(&mut front), (vec![], vec![PORT]));
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "added", b"Hall".to_vec())]
    );
}

/// A doorbell the kernel had no memory for is owed with no port watched, its
/// retry timed into the front's wake, and posted once the retry falls due.
/// Regression: an `OutOfMemory` was taken as rung, so the client was never
/// told its answers waited.
#[test]
fn end_to_end_a_doorbell_refused_for_memory_is_posted_once_its_retry_falls_due() {
    let (mut front, _, world) = real();
    let who = origin(
        26,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, _) = browse(&mut front, 0, &who).unwrap();
    world.0.borrow_mut().ring_refusal = Some(Errno::OutOfMemory);
    hear_printer(&mut front, MS);
    assert_eq!(
        room_watches(&mut front),
        (vec![], vec![]),
        "no room is watched"
    );
    front.on_wake(MS).expect("keys draw");
    let due = MS + IPC_MEMORY_RETRY_NS;
    assert!(front.wake_at().is_some_and(|at| at <= due));
    world.0.borrow_mut().ring_refusal = None;
    front.on_wake(due - 1).expect("keys draw");
    assert!(world.0.borrow().rings.is_empty(), "not yet due");
    front.on_wake(due).expect("keys draw");
    assert_eq!(world.0.borrow().rings, [(PORT, session)]);
}

/// A doorbell refused for good is given up on: recorded once, offered again
/// on neither a room wake nor a retry, and its answers left for a collect.
#[test]
fn end_to_end_a_doorbell_refused_for_good_is_recorded_once_and_never_offered_again() {
    let (mut front, sink, world) = real();
    let who = origin(
        27,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut front, 0, &who).unwrap();
    world.0.borrow_mut().ring_refusal = Some(Errno::MessageTooLarge);
    hear_printer(&mut front, MS);
    front.on_wake(MS).expect("keys draw");
    assert_eq!(sink.count(DOORBELLS_LOST), 1);
    assert_eq!(room_watches(&mut front), (vec![], vec![]));
    world.0.borrow_mut().ring_refusal = None;
    front.retry_rings();
    let later = MS + IPC_MEMORY_RETRY_NS;
    front.on_wake(later).expect("keys draw");
    assert!(world.0.borrow().rings.is_empty(), "never offered again");
    assert_eq!(sink.count(DOORBELLS_LOST), 1, "recorded once");
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "added", b"Hall".to_vec())]
    );
}

/// Copies of one record renew it once a second however many arrive, so a
/// peer repeating itself cannot fan out once per copy.
#[test]
fn end_to_end_copies_of_one_record_renew_it_at_most_once_a_second() {
    let (mut front, _, _) = real();
    let who = origin(
        24,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, request) = browse(&mut front, 0, &who).unwrap();
    let copy = response(&[printer(b"Hall", 4500)]);
    for n in 1..=40 {
        deliver(&mut front, n * MS, &from(9, true, &copy));
        turn(&mut front, n * MS);
    }
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "added", b"Hall".to_vec())],
        "forty copies inside a second are told once"
    );
    let later = 2 * SEC;
    deliver(&mut front, later, &from(9, true, &copy));
    turn(&mut front, later);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "refreshed", b"Hall".to_vec())]
    );
}

/// A client starting and stopping a request others share replays the
/// decoder's cache no faster than its account's budget, and is told so.
#[test]
fn a_request_started_and_stopped_in_a_loop_replays_no_faster_than_its_budget() {
    let (mut front, _, _) = real();
    let holder = origin(
        25,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    browse(&mut front, 0, &holder).unwrap();
    let churner = origin(
        26,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let session = decode_id_reply(&call(
        &mut front,
        0,
        &churner,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap();
    let churn = |front: &mut RealFront, now: u64, times: usize| {
        let mut busy = 0;
        for _ in 0..times {
            let started = decode_id_reply(&call(
                front,
                now,
                &churner,
                &DiscoveryRequest::Start {
                    session,
                    query: Query::Browse { service: ipp() },
                },
            ));
            match started {
                Ok(request) => {
                    call(
                        front,
                        now,
                        &churner,
                        &DiscoveryRequest::Stop { session, request },
                    );
                }
                Err(err) => {
                    assert_eq!(err, Errno::Busy);
                    busy += 1;
                }
            }
            turn(front, now);
        }
        busy
    };
    let burst = REPLAY_ACCOUNT_BURST as usize;
    assert_eq!(
        churn(&mut front, 0, burst + 8),
        8,
        "the burst, then refused"
    );
    let rate = REPLAY_ACCOUNT_RATE as usize;
    assert_eq!(
        churn(&mut front, SEC, rate + 1),
        1,
        "a second refills the rate"
    );
}

/// A session may hold two requests asking one question — a replacement and
/// the request it replaces — and is refused a third.
#[test]
fn a_session_is_refused_a_third_copy_of_one_request() {
    let (mut front, _, _) = real();
    let who = origin(
        27,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (session, _) = browse(&mut front, 0, &who).unwrap();
    let start = DiscoveryRequest::Start {
        session,
        query: Query::Browse { service: ipp() },
    };
    assert!(decode_id_reply(&call(&mut front, 0, &who, &start)).is_ok());
    assert_eq!(
        decode_id_reply(&call(&mut front, 0, &who, &start)),
        Err(Errno::LimitExceeded)
    );
}

/// A host lookup asks two questions, and holds an answer to each on the link
/// that goes down; its request is told the flush once.
#[test]
fn end_to_end_a_request_asking_two_questions_is_told_a_link_flush_once() {
    let (mut front, _, _) = real();
    let who = origin(23, &[CapabilityId::NET], None);
    let session = decode_id_reply(&call(
        &mut front,
        0,
        &who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap();
    let host = Name::encode("printer.local").unwrap();
    let request = decode_id_reply(&call(
        &mut front,
        0,
        &who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Host {
                name: host.as_wire(),
                families: Families::BOTH,
            },
        },
    ))
    .unwrap();
    let mut v4 = Record::unique(host, RData::A(Ipv4Addr::new(192, 168, 1, 9)));
    v4.ttl = 120;
    let mut v6 = Record::unique(
        host,
        RData::Aaaa(tairix_net::Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 9)),
    );
    v6.ttl = 120;
    deliver(&mut front, MS, &from(9, true, &response(&[v4, v6])));
    turn(&mut front, MS);
    let learned = collected(&mut front, &who, session);
    assert_eq!(learned.len(), 2, "an answer to each question: {learned:?}");
    link(&mut front, 2 * MS, V4, b"eth0", false);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "flush", Vec::new())]
    );
}

#[test]
fn end_to_end_a_second_browse_of_the_same_type_is_replayed_what_is_held() {
    let (mut front, _, _) = real();
    let first = origin(
        22,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (one, _) = browse(&mut front, 0, &first).unwrap();
    deliver(
        &mut front,
        MS,
        &from(9, true, &response(&[printer(b"Lobby", 4500)])),
    );
    turn(&mut front, MS);
    let second = origin(
        23,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let (two, request) = browse(&mut front, 2 * MS, &second).unwrap();
    assert_eq!(
        collected(&mut front, &second, two),
        [(request, "added", b"Lobby".to_vec())]
    );
    assert_eq!(collected(&mut front, &first, one).len(), 1, "told once");
}

/// How far apart a client's host lookups must start for its fresh-question
/// budget to keep up: each asks two questions.
const LOOKUP_PACE: u64 = 2 * SEC / FRESH_ACCOUNT_RATE as u64;

/// Start the `n`th lookup of a client pacing them as its budget allows: of
/// `hostN.local`, in `session`.
fn look_up<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    who: &Origin,
    session: u32,
    n: usize,
) -> Result<u32, Errno> {
    look_up_named(
        front,
        n as u64 * LOOKUP_PACE,
        who,
        session,
        &alloc::format!("host{n}"),
    )
}

/// Start a lookup of `label.local` in `session` at `now`.
fn look_up_named<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    who: &Origin,
    session: u32,
    label: &str,
) -> Result<u32, Errno> {
    let name = Name::encode(&alloc::format!("{label}.local")).unwrap();
    decode_id_reply(&call(
        front,
        now,
        who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Host {
                name: name.as_wire(),
                families: Families::BOTH,
            },
        },
    ))
}

fn open<L: SessionLauncher>(front: &mut Front<L, RecordingSink, FakeHost>, who: &Origin) -> u32 {
    decode_id_reply(&call(
        front,
        0,
        who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap()
}

/// One client churning fresh names spends its own fresh-question budget, not
/// the group budget every client's first query is paid from: another
/// client's new question is still asked of the segment at once.
#[test]
fn a_client_churning_fresh_names_cannot_starve_anothers_first_query() {
    let (mut front, _, world) = real();
    let churner = origin(28, &[CapabilityId::NET], None);
    let session = open(&mut front, &churner);
    let host = |n: usize| Name::encode(&alloc::format!("churn{n}.local")).unwrap();
    let mut refused = 0;
    for n in 0..200 {
        let name = host(n);
        let started = decode_id_reply(&call(
            &mut front,
            0,
            &churner,
            &DiscoveryRequest::Start {
                session,
                query: Query::Host {
                    name: name.as_wire(),
                    families: Families::BOTH,
                },
            },
        ));
        match started {
            Ok(request) => {
                call(
                    &mut front,
                    0,
                    &churner,
                    &DiscoveryRequest::Stop { session, request },
                );
            }
            Err(err) => {
                assert_eq!(err, Errno::Busy);
                refused += 1;
            }
        }
    }
    assert_eq!(
        refused,
        200 - FRESH_ACCOUNT_BURST as usize / 2,
        "its own budget, two questions a lookup"
    );
    let other = origin(29, &[CapabilityId::NET], None);
    let theirs = open(&mut front, &other);
    let wanted = Name::encode("printer.local").unwrap();
    let asked = decode_id_reply(&call(
        &mut front,
        0,
        &other,
        &DiscoveryRequest::Start {
            session: theirs,
            query: Query::Host {
                name: wanted.as_wire(),
                families: Families::BOTH,
            },
        },
    ));
    assert!(asked.is_ok(), "another account is not refused");
    world.0.borrow_mut().sent.clear();
    let due = front.wake_at().expect("its query is due");
    assert!(
        due <= 125 * MS,
        "within the first-query delay and one refill"
    );
    front.on_wake(due).expect("no start due");
    turn(&mut front, due);
    let sent = world.0.borrow().sent.clone();
    assert!(
        sent.iter().any(|(_, _, payload)| {
            tairix_net::mdns::Message::parse(payload)
                .is_some_and(|message| message.questions().any(|question| question.name == wanted))
        }),
        "the other client's question went out"
    );
}

/// Two accounts asking all they may cannot take every question the decoder
/// can hold: a third account's new lookup still fits.
#[test]
fn two_accounts_asking_all_they_may_leave_room_for_a_third() {
    let (mut front, _, _) = real();
    let heavy = [
        origin(30, &[CapabilityId::NET], None),
        origin(31, &[CapabilityId::NET], None),
    ];
    let sessions = heavy.map(|who| open(&mut front, &who));
    let mut asked = 0;
    for step in 0..REQUESTS_PER_ACCOUNT {
        let now = step as u64 * LOOKUP_PACE;
        for (which, who) in heavy.iter().enumerate() {
            let label = alloc::format!("heavy{which}-{step}");
            match look_up_named(&mut front, now, who, sessions[which], &label) {
                Ok(_) => asked += QUESTIONS_PER_REQUEST,
                Err(err) => assert_eq!(err, Errno::LimitExceeded),
            }
        }
    }
    assert_eq!(asked, MAX_QUESTIONS - FLOOR_RESERVE);
    let light = origin(32, &[CapabilityId::NET], None);
    let session = open(&mut front, &light);
    let now = REQUESTS_PER_ACCOUNT as u64 * LOOKUP_PACE;
    assert!(look_up_named(&mut front, now, &light, session, "light").is_ok());
}

#[test]
fn end_to_end_one_session_holds_an_inventorys_worth_of_requests() {
    // What a map of a busy segment keeps open: well past what one session
    // once held, two questions apiece.
    let (mut front, sink, _) = real();
    let who = origin(25, &[CapabilityId::NET], None);
    let session = open(&mut front, &who);
    for n in 0..600 {
        assert!(look_up(&mut front, &who, session, n).is_ok(), "lookup {n}");
    }
    assert_eq!(
        sink.count(EVENT_WORKER_CRASHED),
        0,
        "the decoder holds them all"
    );
}

#[test]
fn a_caller_at_its_bound_asking_what_it_may_not_is_refused_as_unauthorised() {
    let (mut front, sink, _) = real();
    let who = origin(27, &[CapabilityId::NET], None);
    let session = open(&mut front, &who);
    for n in 0..REQUESTS_PER_ACCOUNT {
        assert!(look_up(&mut front, &who, session, n).is_ok(), "lookup {n}");
    }
    assert_eq!(
        look_up(&mut front, &who, session, REQUESTS_PER_ACCOUNT),
        Err(Errno::LimitExceeded)
    );
    let browsed = decode_id_reply(&call(
        &mut front,
        0,
        &who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Browse { service: ipp() },
        },
    ));
    assert_eq!(
        browsed,
        Err(Errno::PermissionDenied),
        "authority before room"
    );
    assert_eq!(sink.count(REQUEST_DENIED), 1, "and audited as such");
}

#[test]
fn end_to_end_ids_freed_by_the_decoders_word_never_run_out() {
    // More distinct questions than the table holds, each stopped as soon as
    // it is asked: only the decoder's word that it stopped frees an id.
    let (mut front, sink, _) = real();
    let who = origin(26, &[CapabilityId::NET], None);
    let session = open(&mut front, &who);
    for n in 0..MAX_QUESTIONS {
        let request = look_up(&mut front, &who, session, n).expect("an id is free");
        let stopped = call(
            &mut front,
            0,
            &who,
            &DiscoveryRequest::Stop { session, request },
        );
        assert_eq!(decode_status_reply(&stopped), Ok(()));
    }
    assert_eq!(sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn end_to_end_an_exited_client_stops_being_asked_for() {
    let (mut front, _, _) = real();
    let who = origin(
        24,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    browse(&mut front, 0, &who).unwrap();
    let before = front.wake_at();
    assert!(before.is_some(), "a question is due");
    front.on_peer_exit(MS, who.proc_id());
    turn(&mut front, MS);
    // The only question is stopped, so nothing further is asked of the segment.
    front.on_wake(10 * SEC).expect("no start due");
    turn(&mut front, 10 * SEC);
    assert_eq!(front.wake_at(), None);
}

/// Fetch outcomes as `(fetch, response)`, a failure's response `None`.
type Outcomes = Vec<(u32, Option<Vec<u8>>)>;

/// The WS-Discovery frames the workers saw: datagrams by payload, and fetch
/// outcomes.
fn wsd_seen(log: &Rc<RefCell<Vec<Vec<u8>>>>) -> (Vec<Vec<u8>>, Outcomes) {
    let (mut datagrams, mut outcomes) = (Vec::new(), Vec::new());
    for frame in seen(log) {
        match ToDecoder::decode(&frame) {
            Ok(ToDecoder::Wsd(ToWsd::Datagram { payload, .. })) => datagrams.push(payload.to_vec()),
            Ok(ToDecoder::Wsd(ToWsd::Fetched {
                fetch, response, ..
            })) => outcomes.push((fetch, Some(response.to_vec()))),
            Ok(ToDecoder::Wsd(ToWsd::FetchFailed { fetch, .. })) => outcomes.push((fetch, None)),
            _ => {}
        }
    }
    (datagrams, outcomes)
}

fn stream(
    front: &mut Front<Workers, RecordingSink, FakeHost>,
    now: u64,
    event: &SocketStreamEvent<'_>,
) {
    front.on_stream(now, event);
    turn(front, now);
}

/// A harness asking `fetches` of the first WS-Discovery datagram from
/// `192.168.1.9`, which it has been sent.
fn fetching(fetches: &'static [(u32, [u8; 4])]) -> Harness {
    let mut h = harness(Script::Fetches(fetches));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &wsd_from(9, true, b"hello"));
    turn(&mut h.front, MS);
    h
}

const NINE: [u8; 4] = [192, 168, 1, 9];

#[test]
fn ws_discovery_is_relayed_within_its_own_budget_beside_multicast_dns() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    for _ in 0..100 {
        deliver(&mut h.front, MS, &wsd_from(9, true, b"flood"));
        turn(&mut h.front, MS);
    }
    deliver(&mut h.front, MS, &wsd_from(9, false, b"off link"));
    deliver(&mut h.front, MS, &from(9, true, b"mdns"));
    turn(&mut h.front, MS);
    let (datagrams, _) = wsd_seen(&h.log);
    assert_eq!(
        datagrams.len(),
        WSD_SOURCE_BURST as usize,
        "held to its budget, never off-link"
    );
    assert_eq!(
        relayed_payloads(&h.log),
        [b"mdns".to_vec()],
        "its own budget untouched"
    );
}

#[test]
fn ws_discovery_sends_go_to_its_groups_within_its_budget() {
    let mut h = harness(Script::WsdMulticast(WSD_BURST));
    started(&mut h, 0);
    link(&mut h.front, 0, V6, b"eth0", true);
    deliver(&mut h.front, MS, &wsd_from(9, true, b"q"));
    turn(&mut h.front, MS);
    let sent = h.world.0.borrow().wsd_sent.clone();
    assert_eq!(
        sent.len(),
        2 * WSD_BURST as usize,
        "each datagram to both families' groups"
    );
    let v4 = sent
        .iter()
        .filter(|(_, to, _)| to.family == NetAddrFamily::V4);
    assert!(v4
        .clone()
        .all(|(_, to, _)| to.port == 3702 && to.addr[..4] == [239, 255, 255, 250]));
    assert_eq!(v4.count(), WSD_BURST as usize);
    assert!(
        h.world.0.borrow().sent.is_empty(),
        "nothing through multicast DNS"
    );
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn a_decoder_sending_past_its_ws_discovery_budget_is_condemned() {
    let mut h = harness(Script::WsdMulticast(WSD_BURST + 1));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &wsd_from(9, true, b"q"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert_eq!(h.world.0.borrow().wsd_sent.len(), WSD_BURST as usize);
}

#[test]
fn a_fetch_goes_only_to_a_sender_heard_on_its_link() {
    let h = fetching(&[(1, NINE), (2, [192, 168, 1, 77])]);
    let world = h.world.0.borrow();
    assert_eq!(world.opened.len(), 1);
    let (_, interface, to) = world.opened[0];
    assert_eq!(
        (interface, to.port, &to.addr[..4]),
        (iface(b"eth0"), 5357, &NINE[..])
    );
    assert_eq!(
        wsd_seen(&h.log).1,
        [(2, None)],
        "the stranger's fetch fails at once"
    );
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn a_fetch_sends_the_request_the_front_builds_and_returns_the_whole_response() {
    let mut h = fetching(&[(1, NINE)]);
    let socket = h.world.0.borrow().opened[0].0;
    stream(
        &mut h.front,
        2 * MS,
        &SocketStreamEvent::Connected { socket },
    );
    let request = sent_on(&h.world, socket);
    let text = core::str::from_utf8(&request).expect("text");
    assert!(
        text.starts_with("POST /meta HTTP/1.1\r\nHost: 192.168.1.9:5357\r\n"),
        "{text}"
    );
    assert!(text.contains("<wsa:To>urn:uuid:0001</wsa:To>"));
    stream(
        &mut h.front,
        3 * MS,
        &SocketStreamEvent::Data {
            socket,
            payload: b"HTTP/1.1 200 OK\r\n",
        },
    );
    stream(
        &mut h.front,
        3 * MS,
        &SocketStreamEvent::Data {
            socket,
            payload: b"\r\nbody",
        },
    );
    assert!(wsd_seen(&h.log).1.is_empty(), "nothing until it closes");
    stream(
        &mut h.front,
        4 * MS,
        &SocketStreamEvent::Closed {
            socket,
            reason: StreamCloseReason::PeerClosed,
        },
    );
    assert_eq!(
        wsd_seen(&h.log).1,
        [(1, Some(b"HTTP/1.1 200 OK\r\n\r\nbody".to_vec()))]
    );
    assert_eq!(
        h.world.0.borrow().closed,
        [socket],
        "the connection is released"
    );
    assert_eq!(h.front.wake_at(), None, "no deadline left");
}

/// What the stack took of `socket`'s sends, in order.
fn sent_on(world: &FakeHost, socket: SocketId) -> Vec<u8> {
    let world = world.0.borrow();
    let sends = world.fetch_sent.iter().filter(|(on, _)| *on == socket);
    sends.flat_map(|(_, bytes)| bytes.iter().copied()).collect()
}

#[test]
fn a_short_send_is_finished_on_room_and_a_close_before_it_is_a_failure() {
    let mut h = fetching(&[(1, NINE), (2, NINE)]);
    h.world.0.borrow_mut().send_limit = Some(40);
    let (first, second) = {
        let world = h.world.0.borrow();
        (world.opened[0].0, world.opened[1].0)
    };
    stream(
        &mut h.front,
        2 * MS,
        &SocketStreamEvent::Connected { socket: first },
    );
    for _ in 0..200 {
        stream(
            &mut h.front,
            2 * MS,
            &SocketStreamEvent::Room { socket: first },
        );
    }
    let whole = sent_on(&h.world, first);
    assert!(core::str::from_utf8(&whole).is_ok_and(|text| text.ends_with("</soap:Envelope>")));
    stream(
        &mut h.front,
        2 * MS,
        &SocketStreamEvent::Connected { socket: second },
    );
    stream(
        &mut h.front,
        3 * MS,
        &SocketStreamEvent::Closed {
            socket: second,
            reason: StreamCloseReason::PeerClosed,
        },
    );
    assert_eq!(
        wsd_seen(&h.log).1,
        [(2, None)],
        "closed before the request was whole"
    );
}

#[test]
fn a_slow_oversized_or_reset_fetch_fails_and_its_connection_is_closed() {
    let mut h = fetching(&[(1, NINE), (2, NINE)]);
    let (slow, big) = {
        let world = h.world.0.borrow();
        (world.opened[0].0, world.opened[1].0)
    };
    assert_eq!(h.front.wake_at(), Some(MS + FETCH_DEADLINE_NS));
    let chunk = vec![b'x'; 1024];
    for _ in 0..=MAX_METADATA / chunk.len() {
        stream(
            &mut h.front,
            2 * MS,
            &SocketStreamEvent::Data {
                socket: big,
                payload: &chunk,
            },
        );
    }
    assert_eq!(wsd_seen(&h.log).1, [(2, None)], "past the bound");
    h.front.on_wake(MS + FETCH_DEADLINE_NS - 1).expect("wakes");
    turn(&mut h.front, MS + FETCH_DEADLINE_NS - 1);
    assert_eq!(wsd_seen(&h.log).1.len(), 1, "not before its deadline");
    h.front.on_wake(MS + FETCH_DEADLINE_NS).expect("wakes");
    turn(&mut h.front, MS + FETCH_DEADLINE_NS);
    assert_eq!(wsd_seen(&h.log).1, [(2, None), (1, None)]);
    assert_eq!(h.world.0.borrow().closed, [big, slow]);

    let mut h = fetching(&[(1, NINE)]);
    let socket = h.world.0.borrow().opened[0].0;
    stream(
        &mut h.front,
        2 * MS,
        &SocketStreamEvent::Connected { socket },
    );
    stream(
        &mut h.front,
        3 * MS,
        &SocketStreamEvent::Closed {
            socket,
            reason: StreamCloseReason::Reset,
        },
    );
    assert_eq!(wsd_seen(&h.log).1, [(1, None)]);
    assert_eq!(h.world.0.borrow().closed, [socket]);
}

#[test]
fn a_fetch_whose_connection_cannot_open_fails_at_once() {
    let world = FakeHost::default();
    world.0.borrow_mut().open_refused = true;
    let mut h = harness_with(world, &[], Script::Fetches(&[(1, NINE)]));
    started(&mut h, 0);
    deliver(&mut h.front, MS, &wsd_from(9, true, b"hello"));
    turn(&mut h.front, MS);
    assert_eq!(wsd_seen(&h.log).1, [(1, None)]);
}

#[test]
fn a_decoder_asking_past_its_fetches_or_reusing_an_id_is_condemned() {
    let h = fetching(&[(1, NINE), (2, NINE), (3, NINE)]);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    let world = h.world.0.borrow();
    let opened: Vec<SocketId> = world.opened.iter().map(|&(socket, ..)| socket).collect();
    assert_eq!(world.closed, opened, "its fetches die with it");
    drop(world);
    let h = fetching(&[(1, NINE), (1, NINE)]);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
}

#[test]
fn a_link_going_down_closes_its_fetches_and_owes_nothing_of_them() {
    let mut h = fetching(&[(1, NINE)]);
    let socket = h.world.0.borrow().opened[0].0;
    link(&mut h.front, 2 * MS, V4, b"eth0", false);
    assert_eq!(h.world.0.borrow().closed, [socket]);
    stream(
        &mut h.front,
        3 * MS,
        &SocketStreamEvent::Closed {
            socket,
            reason: StreamCloseReason::PeerClosed,
        },
    );
    assert!(
        wsd_seen(&h.log).1.is_empty(),
        "the decoder dropped the engine that asked"
    );
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn end_to_end_a_computer_announcing_itself_is_fetched_named_and_answered() {
    let (mut front, sink, world) = real();
    let who = origin(
        30,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let session = open(&mut front, &who);
    let request = decode_id_reply(&call(
        &mut front,
        0,
        &who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Computers,
        },
    ))
    .expect("browsing computers");
    let due = front.wake_at().expect("a probe is due");
    front.on_wake(due).expect("no start due");
    turn(&mut front, due);
    assert!(
        !world.0.borrow().wsd_sent.is_empty(),
        "a probe went to the group"
    );
    let hello = wsd_fixtures::hello(1, 1);
    deliver(&mut front, due + MS, &wsd_from(9, true, &hello));
    turn(&mut front, due + MS);
    let socket = {
        let world = world.0.borrow();
        assert_eq!(world.opened.len(), 1, "its metadata is fetched");
        world.opened[0].0
    };
    front.on_stream(due + 2 * MS, &SocketStreamEvent::Connected { socket });
    let metadata = wsd_fixtures::metadata("STUDY/Workgroup:HOME");
    front.on_stream(
        due + 2 * MS,
        &SocketStreamEvent::Data {
            socket,
            payload: &metadata,
        },
    );
    front.on_stream(
        due + 3 * MS,
        &SocketStreamEvent::Closed {
            socket,
            reason: StreamCloseReason::PeerClosed,
        },
    );
    turn(&mut front, due + 3 * MS);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "computer", b"STUDY".to_vec())]
    );
    assert_eq!(sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn end_to_end_a_qnap_naming_its_host_is_fetched_where_it_answered_and_answered() {
    let (mut front, sink, world) = real();
    let who = origin(
        30,
        &[CapabilityId::NET, CapabilityId::NET_DISCOVER_ALL],
        None,
    );
    let session = open(&mut front, &who);
    let request = decode_id_reply(&call(
        &mut front,
        0,
        &who,
        &DiscoveryRequest::Start {
            session,
            query: Query::Computers,
        },
    ))
    .expect("browsing computers");
    let due = front.wake_at().expect("a probe is due");
    front.on_wake(due).expect("no start due");
    turn(&mut front, due);
    let asked = world
        .0
        .borrow()
        .wsd_sent
        .iter()
        .find_map(|(_, _, payload)| probe_id(payload))
        .expect("a probe went to the group");
    let answer = qnap_probe_matches(Uuid::from_random([4; 16]), asked, 2_801_352_027);
    let mut datagram = wsd_from(9, true, answer.as_bytes());
    datagram.source.port = QNAP_SOURCE_PORT;
    deliver(&mut front, due + MS, &datagram);
    turn(&mut front, due + MS);
    let (socket, to) = {
        let world = world.0.borrow();
        assert_eq!(world.opened.len(), 1, "its metadata is fetched");
        let (socket, _, to) = world.opened[0];
        (socket, to)
    };
    assert_eq!(
        (to.port, &to.addr[..4]),
        (QNAP_PORT, &NINE[..]),
        "at the address it answered from, never at a name"
    );
    front.on_stream(due + 2 * MS, &SocketStreamEvent::Connected { socket });
    let sent = sent_on(&world, socket);
    let head = alloc::format!("POST {QNAP_PATH} HTTP/1.1\r\nHost: {QNAP_NAME}:{QNAP_PORT}\r\n");
    assert!(
        sent.starts_with(head.as_bytes()),
        "{:?}",
        core::str::from_utf8(&sent)
    );
    front.on_stream(
        due + 2 * MS,
        &SocketStreamEvent::Data {
            socket,
            payload: QNAP_METADATA,
        },
    );
    front.on_stream(
        due + 3 * MS,
        &SocketStreamEvent::Closed {
            socket,
            reason: StreamCloseReason::PeerClosed,
        },
    );
    turn(&mut front, due + 3 * MS);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "computer", QNAP_NAME.as_bytes().to_vec())]
    );
    assert_eq!(sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn the_longest_fetch_a_decoder_may_ask_for_is_built_whole() {
    let mut world = FakeHost::default();
    let path = alloc::format!("/{}", "p".repeat(MAX_PATH - 1));
    let endpoint = "e".repeat(MAX_ENDPOINT);
    let name = wsd_fixtures::longest_host_name();
    let request = FetchRequest {
        interface: iface(b"eth0"),
        fetch: 1,
        addr: IpAddr::V6(Ipv6Addr::new(
            0xfe80, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0xffff,
        )),
        port: u16::MAX,
        path: &path,
        endpoint: &endpoint,
        name: Some(&name),
    };
    let Some(Flight::Flying { request: built, .. }) = open_fetch(&mut world, 0, &request) else {
        panic!("built within its bound");
    };
    let text = core::str::from_utf8(&built).expect("text");
    assert!(text.starts_with(&alloc::format!(
        "POST {path} HTTP/1.1\r\nHost: {name}:65535\r\n"
    )));
    assert!(text.ends_with("</soap:Envelope>"), "{text}");
}

// Publication: who may announce what, where, and for how long.

/// The printing application may publish `_ipp._tcp`.
fn publish_grants() -> Grants {
    let publisher = "07".repeat(32);
    let store = alloc::format!(
        "publish os.example.printing {publisher} _ipp._tcp\n\
         publish os.example.printing {publisher} _ipps._tcp\n"
    );
    Grants::load(store.as_bytes()).unwrap()
}

/// `eth0` as the stack reports it, holding 192.168.1.2 under `posture`.
fn eth0(posture: DiscoveryPosture) -> NetInterfaceStateRecord {
    let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    addrs[0] = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr: [192, 168, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        temporary: false,
    };
    NetInterfaceStateRecord {
        name: iface(b"eth0"),
        kind: NetIfKind::Ethernet,
        link_up: true,
        addr_count: 1,
        addrs,
        discovery: posture,
    }
}

const SERVER: u8 = 30;

/// The printing application, attested by the kernel.
fn server() -> Origin {
    origin(SERVER, &[CapabilityId::NET], Some(printer_app()))
}

/// A world naming this computer `desk`, reporting `eth0` under `posture`,
/// and in which the printing application serves TCP 631.
fn publishing_world(posture: DiscoveryPosture) -> FakeHost {
    let world = FakeHost::default();
    {
        let mut world = world.0.borrow_mut();
        world.hostname = b"desk".to_vec();
        world.interfaces = vec![eth0(posture)];
        world.serving.push((
            ProcId::from_raw([SERVER; 16]),
            NetAddrFamily::V4,
            631,
            SocketType::Stream,
            [0; 16],
        ));
    }
    world
}

/// A front over the real decoder, in a [`publishing_world`], `eth0` up.
fn publishing(posture: DiscoveryPosture) -> (RealFront, RecordingSink, FakeHost) {
    let sink = RecordingSink::default();
    let world = publishing_world(posture);
    let mut front = Front::new(
        LoopbackSessionLauncher::new(Decoder::new as fn() -> Decoder),
        sink.clone(),
        world.clone(),
        sockets(),
        publish_grants(),
    )
    .expect("the buffers commit");
    front.on_wake(0).expect("keys draw");
    turn(&mut front, 0);
    front.on_configuration(0);
    front.on_interfaces(0);
    link(&mut front, 0, V4, b"eth0", true);
    (front, sink, world)
}

/// [`publishing`] over a scripted decoder.
fn publishing_scripted(script: Script, posture: DiscoveryPosture) -> Harness {
    let world = publishing_world(posture);
    let mut h = harness_with(world, &[], script);
    h.front = Front::new(
        Workers {
            doomed: VecDeque::new(),
            log: h.log.clone(),
            launches: h.launches.clone(),
            script,
        },
        h.sink.clone(),
        h.world.clone(),
        sockets(),
        publish_grants(),
    )
    .expect("the buffers commit");
    h.front.on_wake(0).expect("keys draw");
    turn(&mut h.front, 0);
    h.front.on_configuration(0);
    h.front.on_interfaces(0);
    link(&mut h.front, 0, V4, b"eth0", true);
    h
}

/// Open a session for `who` and publish `label` of `service` on `port` in
/// it, returning the session and the publication's request or the refusal.
fn publish_as<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    who: &Origin,
    service: ServiceTypeField<'_>,
    label: &[u8],
    port: u16,
) -> (u32, Result<u32, Errno>) {
    let session = decode_id_reply(&call(
        front,
        now,
        who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .expect("a session opens");
    let request = publish_request(front, now, who, session, service, label, port);
    (session, request)
}

/// Publish `label` of `service` on `port` in `who`'s `session`.
fn publish_request<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    now: u64,
    who: &Origin,
    session: u32,
    service: ServiceTypeField<'_>,
    label: &[u8],
    port: u16,
) -> Result<u32, Errno> {
    decode_id_reply(&call(
        front,
        now,
        who,
        &DiscoveryRequest::Publish {
            session,
            instance: label,
            service,
            port,
            txt: b"\x06rp=ipp",
        },
    ))
}

/// Run the front's clock to `until`, waking it whenever it asks to be.
fn run_until(front: &mut RealFront, from: u64, until: u64) {
    let mut wakes = 0;
    while let Some(at) = front.wake_at().filter(|&at| at <= until) {
        let at = at.max(from);
        front.on_wake(at).expect("no start due");
        turn(front, at);
        wakes += 1;
        assert!(wakes < 10_000, "the front kept asking to be woken");
    }
}

/// The watches open in `world`, by socket.
fn watches(world: &FakeHost) -> Vec<SocketId> {
    world
        .0
        .borrow()
        .watches
        .iter()
        .map(|&(watch, ..)| watch)
        .collect()
}

#[test]
fn end_to_end_a_publication_is_announced_on_a_publishing_link_and_told_live() {
    let (mut front, sink, world) = publishing(DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall Printer", 631);
    let request = request.expect("attested, granted and serving");
    assert_eq!(sink.count(PUBLISHED), 1);
    assert_eq!(
        watches(&world).len(),
        1,
        "the socket serving 631 is watched"
    );

    run_until(&mut front, 0, 5 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "live", b"Hall Printer@desk".to_vec())]
    );
    let sent = world.0.borrow().sent.clone();
    assert!(!sent.is_empty(), "probed and announced to the segment");
    assert!(sent
        .iter()
        .all(|(interface, to, _)| *interface == iface(b"eth0") && to.port == 5353));
    assert_eq!(sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn end_to_end_a_browsing_link_announces_nothing_until_it_may_publish() {
    let (mut front, _, world) = publishing(DiscoveryPosture::Browse);
    let who = server();
    let (session, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 631);
    let request = request.expect("admitted, if not yet announced");
    run_until(&mut front, 0, 5 * SEC);
    assert!(
        world.0.borrow().sent.is_empty(),
        "this computer stays silent"
    );
    assert!(collected(&mut front, &who, session).is_empty());

    world.0.borrow_mut().interfaces = vec![eth0(DiscoveryPosture::Publish)];
    front.on_interfaces(5 * SEC);
    turn(&mut front, 5 * SEC);
    run_until(&mut front, 5 * SEC, 10 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );

    world.0.borrow_mut().interfaces = vec![eth0(DiscoveryPosture::Browse)];
    let before = world.0.borrow().sent.len();
    front.on_interfaces(10 * SEC);
    turn(&mut front, 10 * SEC);
    run_until(&mut front, 10 * SEC, 15 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "lapsed", Vec::new())]
    );
    assert!(world.0.borrow().sent.len() > before, "goodbyes said");

    world.0.borrow_mut().interfaces = vec![eth0(DiscoveryPosture::Publish)];
    front.on_interfaces(15 * SEC);
    turn(&mut front, 15 * SEC);
    run_until(&mut front, 15 * SEC, 20 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );
    world.0.borrow_mut().interfaces = vec![eth0(DiscoveryPosture::Off)];
    let before = world.0.borrow().sent.len();
    front.on_interfaces(20 * SEC);
    turn(&mut front, 20 * SEC);
    run_until(&mut front, 20 * SEC, 25 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "lapsed", Vec::new())]
    );
    assert_eq!(
        world.0.borrow().sent.len(),
        before,
        "no discovery datagram leaves a link set off, not even a goodbye"
    );
}

#[test]
fn publishing_needs_an_attested_application_granted_the_type_and_serving_the_port() {
    let (mut front, sink, world) = publishing(DiscoveryPosture::Publish);
    let unattested = origin(SERVER, &[CapabilityId::NET], None);
    let (_, refused) = publish_as(&mut front, 0, &unattested, ipp(), b"Hall", 631);
    assert_eq!(refused, Err(Errno::PermissionDenied));

    let who = server();
    let http = ServiceTypeField {
        name: b"http",
        transport: Transport::Tcp,
    };
    let (_, refused) = publish_as(&mut front, 0, &who, http, b"Hall", 631);
    assert_eq!(
        refused,
        Err(Errno::PermissionDenied),
        "a type never granted"
    );

    let (_, refused) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 632);
    assert_eq!(
        refused,
        Err(Errno::PermissionDenied),
        "a port it does not serve"
    );
    let stranger = origin(31, &[CapabilityId::NET], Some(printer_app()));
    let (_, refused) = publish_as(&mut front, 0, &stranger, ipp(), b"Hall", 631);
    assert_eq!(
        refused,
        Err(Errno::PermissionDenied),
        "another process's port"
    );

    assert_eq!(sink.count(REQUEST_DENIED), 4);
    assert_eq!(sink.count(PUBLISHED), 0);
    assert!(watches(&world).is_empty(), "no watch outlives a refusal");
}

#[test]
fn end_to_end_a_publication_whose_socket_closes_is_withdrawn_and_released() {
    let (mut front, sink, world) = publishing(DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    run_until(&mut front, 0, 5 * SEC);
    assert_eq!(collected(&mut front, &who, session).len(), 1);

    let watch = watches(&world)[0];
    let before = world.0.borrow().sent.len();
    front.on_stream(5 * SEC, &SocketStreamEvent::Released { socket: watch });
    turn(&mut front, 5 * SEC);
    run_until(&mut front, 5 * SEC, 10 * SEC);
    assert_eq!(
        collected(&mut front, &who, session),
        [(request, "released", Vec::new())]
    );
    assert_eq!(world.0.borrow().unwatched, [watch]);
    assert!(world.0.borrow().sent.len() > before, "goodbyes said");
    assert_eq!(sink.count(PUBLICATION_WITHDRAWN), 1);
    let stopped = call(
        &mut front,
        10 * SEC,
        &who,
        &DiscoveryRequest::Stop { session, request },
    );
    assert_eq!(
        decode_status_reply(&stopped),
        Err(Errno::NotFound),
        "the request went with its publication"
    );
}

/// Drain everything `session` holds, as many collects as it takes.
fn drain<L: SessionLauncher>(
    front: &mut Front<L, RecordingSink, FakeHost>,
    who: &Origin,
    session: u32,
) -> Vec<(u32, &'static str, Vec<u8>)> {
    let mut all = Vec::new();
    loop {
        let entries = collected(front, who, session);
        if entries.is_empty() {
            return all;
        }
        all.extend(entries);
    }
}

#[test]
fn a_release_its_client_has_no_room_for_is_told_lost_and_the_request_kept() {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    // A client that never collects while its publication lapses and comes
    // back fills its queue.
    let cycle = 2 * (4 + 1 + 4 + IF_NAME_LEN + 2) + b"Hall".len();
    for _ in 0..SESSION_QUEUE_BYTES / cycle + 64 {
        for posture in [DiscoveryPosture::Browse, DiscoveryPosture::Publish] {
            h.world.0.borrow_mut().interfaces = vec![eth0(posture)];
            h.front.on_interfaces(MS);
            turn(&mut h.front, MS);
        }
    }
    let watch = watches(&h.world)[0];
    h.front
        .on_stream(2 * MS, &SocketStreamEvent::Released { socket: watch });
    turn(&mut h.front, 2 * MS);

    let entries = drain(&mut h.front, &who, session);
    assert_eq!(
        entries.last().map(|(id, kind, _)| (*id, *kind)),
        Some((request, "lost"))
    );
    assert!(entries.iter().all(|(_, kind, _)| *kind != "released"));
    let stopped = call(
        &mut h.front,
        3 * MS,
        &who,
        &DiscoveryRequest::Stop { session, request },
    );
    assert!(
        decode_status_reply(&stopped).is_ok(),
        "kept for its client to stop"
    );
    let closed = call(
        &mut h.front,
        3 * MS,
        &who,
        &DiscoveryRequest::Close { session },
    );
    assert!(decode_status_reply(&closed).is_ok());
    h.front.assert_idle();
}

#[test]
fn a_stopped_publication_is_withdrawn_and_its_watch_ended() {
    let (mut front, sink, world) = publishing(DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    run_until(&mut front, 0, 5 * SEC);
    let before = world.0.borrow().sent.len();
    let stopped = call(
        &mut front,
        5 * SEC,
        &who,
        &DiscoveryRequest::Stop { session, request },
    );
    assert!(decode_status_reply(&stopped).is_ok());
    run_until(&mut front, 5 * SEC, 10 * SEC);
    assert!(watches(&world).is_empty());
    assert!(world.0.borrow().sent.len() > before, "goodbyes said");
    assert_eq!(sink.count(PUBLICATION_WITHDRAWN), 1);
    let closed = call(
        &mut front,
        10 * SEC,
        &who,
        &DiscoveryRequest::Close { session },
    );
    assert!(decode_status_reply(&closed).is_ok());
    front.assert_idle();
}

#[test]
fn an_owner_exiting_withdraws_its_publications() {
    let (mut front, sink, world) = publishing(DiscoveryPosture::Publish);
    let who = server();
    let (_, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 631);
    request.unwrap();
    run_until(&mut front, 0, 5 * SEC);
    front.on_peer_exit(5 * SEC, ProcId::from_raw([SERVER; 16]));
    turn(&mut front, 5 * SEC);
    run_until(&mut front, 5 * SEC, 10 * SEC);
    assert!(watches(&world).is_empty());
    assert_eq!(sink.count(PUBLICATION_WITHDRAWN), 1);
    front.assert_idle();
}

#[test]
fn end_to_end_retiring_withdraws_everything_and_says_when_it_is_done() {
    let (mut front, _, world) = publishing(DiscoveryPosture::Publish);
    let who = server();
    let (_, request) = publish_as(&mut front, 0, &who, ipp(), b"Hall", 631);
    request.unwrap();
    run_until(&mut front, 0, 5 * SEC);
    assert!(!front.retired(5 * SEC), "no retirement asked for");

    let before = world.0.borrow().sent.len();
    front.retire(5 * SEC);
    turn(&mut front, 5 * SEC);
    let (_, refused) = publish_as(&mut front, 5 * SEC, &who, ipp(), b"Annex", 631);
    assert_eq!(refused, Err(Errno::Busy), "nothing new while stopping");
    let mut now = 5 * SEC;
    while !front.retired(now) {
        let at = front
            .wake_at()
            .expect("waiting on the decoder or the limit");
        now = at;
        front.on_wake(now).expect("no start due");
        turn(&mut front, now);
    }
    assert!(now < 7 * SEC, "the decoder said so before the limit");
    assert!(world.0.borrow().sent.len() > before, "goodbyes said");
    assert!(watches(&world).is_empty());
}

#[test]
fn a_decoder_reporting_a_publication_never_made_is_condemned() {
    let mut h = publishing_scripted(Script::ForgePublication, DiscoveryPosture::Publish);
    let who = server();
    let (_, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    request.unwrap();
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
}

#[test]
fn a_host_record_given_up_is_told_to_each_publication_and_retried_under_a_new_name() {
    let mut h = publishing_scripted(Script::HostTaken, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(HOST_CONFLICTED), 1);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "conflicted", Vec::new())]
    );
    assert_eq!(told(&h.log), ["configure", "up", "host", "publish"]);

    // The same name is not claimed again; a new one is, and the publication
    // with it.
    h.front.on_interfaces(2 * MS);
    assert_eq!(told(&h.log).len(), 4);
    h.world.0.borrow_mut().hostname = b"study".to_vec();
    h.front.on_configuration(3 * MS);
    turn(&mut h.front, 3 * MS);
    assert_eq!(
        told(&h.log),
        ["configure", "up", "host", "publish", "host", "publish"]
    );
}

#[test]
fn a_replacement_decoder_announces_every_publication_again() {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );

    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "lapsed", Vec::new())]
    );
    h.log.borrow_mut().clear();
    let due = h.front.wake_at().expect("a replacement is scheduled");
    h.front.on_wake(due).expect("keys draw");
    turn(&mut h.front, due);
    assert_eq!(told(&h.log), ["configure", "up", "host", "publish"]);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );
}

#[test]
fn a_retirement_waits_for_the_decoder_and_no_longer_than_its_limit() {
    let mut h = publishing_scripted(Script::Withhold, DiscoveryPosture::Publish);
    let who = server();
    let (_, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    request.unwrap();
    h.front.retire(MS);
    turn(&mut h.front, MS);
    assert!(told(&h.log).ends_with(&["withdraw", "retire"]));
    assert!(!h.front.retired(MS), "the decoder has not said so");
    let limit = h.front.wake_at().expect("the limit is a wake");
    assert!(!h.front.retired(limit - 1));
    assert!(h.front.retired(limit), "not waited on past the limit");
}

#[test]
fn a_publisher_churning_is_held_to_its_publication_rate() {
    let mut h = publishing_scripted(Script::Nothing, DiscoveryPosture::Publish);
    let who = server();
    let session = decode_id_reply(&call(
        &mut h.front,
        0,
        &who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap();
    let mut refused = None;
    for attempt in 0..8 {
        let reply = decode_id_reply(&call(
            &mut h.front,
            0,
            &who,
            &DiscoveryRequest::Publish {
                session,
                instance: b"Hall",
                service: ipp(),
                port: 631,
                txt: b"",
            },
        ));
        match reply {
            Ok(request) => {
                let stopped = call(
                    &mut h.front,
                    0,
                    &who,
                    &DiscoveryRequest::Stop { session, request },
                );
                assert!(decode_status_reply(&stopped).is_ok());
            }
            Err(err) => {
                refused = Some((attempt, err));
                break;
            }
        }
    }
    assert_eq!(
        refused,
        Some((4, Errno::Busy)),
        "a burst of four, then the rate"
    );
}

#[test]
fn a_decoder_saying_a_retirement_ended_that_was_never_asked_for_is_condemned() {
    let mut h = harness(Script::Retired);
    started(&mut h, 0);
    deliver(&mut h.front, MS, &from(9, true, b"x"));
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
    h.front.retire(2 * MS);
    assert!(
        h.front.retired(2 * MS),
        "with no decoder live, nothing is left to wait for"
    );
}

#[test]
fn a_publication_given_up_is_asked_again_only_under_a_new_claim() {
    let mut h = publishing_scripted(Script::Refute, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    turn(&mut h.front, MS);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "conflicted", Vec::new())]
    );
    h.front.on_interfaces(2 * MS);
    turn(&mut h.front, 2 * MS);
    assert_eq!(
        told(&h.log),
        ["configure", "up", "host", "publish"],
        "not asked again under the same claim"
    );

    for (posture, at) in [
        (DiscoveryPosture::Browse, 3),
        (DiscoveryPosture::Publish, 4),
    ] {
        h.world.0.borrow_mut().interfaces = vec![eth0(posture)];
        h.front.on_interfaces(at * MS);
        turn(&mut h.front, at * MS);
    }
    assert_eq!(
        told(&h.log),
        [
            "configure",
            "up",
            "host",
            "publish",
            "unhost",
            "host",
            "publish"
        ],
        "a new claim asks it afresh"
    );
}

/// The publish request served with its first `granted` allocations let
/// through, or all of them, then only the front's own wakes, with room: the
/// harness, the answer, and the allocations the request made.
fn publish_refusing_after(granted: Option<usize>) -> (Harness, Result<u32, Errno>, usize) {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    let who = server();
    let session = decode_id_reply(&call(
        &mut h.front,
        0,
        &who,
        &DiscoveryRequest::Open { deliver_port: PORT },
    ))
    .unwrap();
    let mut request = [0u8; 512];
    let len = DiscoveryRequest::Publish {
        session,
        instance: b"Hall",
        service: ipp(),
        port: 631,
        txt: b"",
    }
    .encode(&mut request)
    .unwrap();
    let mut reply = vec![0u8; DISCOVERY_MAX_REPLY];
    // Only the front meets the refusal: what the world and sink record has room.
    h.sink.ids.borrow_mut().reserve(16);
    {
        let mut world = h.world.0.borrow_mut();
        world.watches.reserve(4);
        world.unwatched.reserve(4);
        world.rings.reserve(4);
    }
    let caller = Owning {
        origin: &who,
        ports: &[PORT],
    };
    let mut serve = || h.front.serve(0, &caller, &request[..len], &mut reply);
    let (replied, taken) = tairix_fuzzseed::meter::metered(|| match granted {
        Some(granted) => tairix_fuzzseed::meter::refusing_after(granted, &mut serve),
        None => serve(),
    });
    let answer = decode_id_reply(&reply[..replied]);
    // No turn: a turn reads the decoder as though it had spoken, which syncs.
    let mut wakes = 0;
    while let Some(at) = h.front.wake_at().filter(|&at| at <= SEC) {
        h.front.on_wake(at).expect("no start due");
        wakes += 1;
        assert!(wakes < 100, "the front kept asking to be woken");
    }
    (h, answer, taken.allocations)
}

/// Regression: a publication was asked for before its standing was
/// recorded, so with no room to record it the next sync asked for it again,
/// and a decoder asked twice for one publication on one link ends its
/// session; and one left unasked for want of room waited for an unrelated
/// event to be asked at all.
#[test]
fn a_publication_with_no_room_to_record_it_is_asked_for_once_there_is() {
    let (mut whole, answer, requests) = publish_refusing_after(None);
    assert!(answer.is_ok(), "made with room to spare");
    turn(&mut whole.front, SEC);
    assert_eq!(told(&whole.log), ["configure", "up", "host", "publish"]);
    assert!(requests > 0, "no request to refuse");
    let eth0 = iface(b"eth0");
    for granted in 0..requests {
        let (mut h, answer, _) = publish_refusing_after(Some(granted));
        let recorded = (0..h.front.publications.len())
            .filter_map(|index| h.front.publications.get(index))
            .filter(|publication| publication.on(&eth0).is_some())
            .count();
        assert_eq!(
            recorded,
            usize::from(answer.is_ok()),
            "{answer:?}, recorded {recorded} times by its own wakes, at request {granted}"
        );
        turn(&mut h.front, SEC);
        let asked = told(&h.log)
            .into_iter()
            .filter(|&kind| kind == "publish")
            .count();
        assert_eq!(asked, recorded, "asked {asked} times, at request {granted}");
        assert_eq!(*h.launches.borrow(), 1, "a decoder replaced at {granted}");
        assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    }
}

/// `eth0` holding `addrs`, under `posture`.
fn eth0_holding(posture: DiscoveryPosture, addrs: &[NetIfAddr]) -> NetInterfaceStateRecord {
    let mut record = eth0(posture);
    record.addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    record.addrs[..addrs.len()].copy_from_slice(addrs);
    record.addr_count = u8::try_from(addrs.len()).unwrap();
    record
}

fn v4_at(last: u8) -> NetIfAddr {
    NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr: [192, 168, 1, last, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        temporary: false,
    }
}

/// The host frame the decoder was sent last, as (label, address count).
fn last_host(log: &Rc<RefCell<Vec<Vec<u8>>>>) -> Option<(Vec<u8>, usize)> {
    seen(log)
        .iter()
        .rev()
        .find_map(|frame| match ToDecoder::decode(frame) {
            Ok(ToDecoder::Host {
                label, addresses, ..
            }) => Some((label.to_vec(), addresses.as_slice().len())),
            _ => None,
        })
}

fn set_posture(h: &mut Harness, now: u64, posture: DiscoveryPosture) {
    h.world.0.borrow_mut().interfaces = vec![eth0(posture)];
    h.front.on_interfaces(now);
    turn(&mut h.front, now);
}

/// A report on a claim asked again since crossed the withdrawal of the
/// claim it names: it is no lie, and the new claim stands.
#[test]
fn a_report_on_a_claim_asked_again_since_condemns_no_decoder() {
    let mut h = publishing_scripted(Script::Stale, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );
    set_posture(&mut h, MS, DiscoveryPosture::Browse);
    set_posture(&mut h, 2 * MS, DiscoveryPosture::Publish);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [
            (request, "lapsed", Vec::new()),
            (request, "live", b"Hall@desk".to_vec())
        ]
    );
}

/// A host record given up as the front withdrew it: the decoder said so
/// before it read the withdrawal, which is no lie.
#[test]
fn a_host_conflict_crossing_its_withdrawal_condemns_no_decoder() {
    let mut h = publishing_scripted(Script::HostTakenLate, DiscoveryPosture::Publish);
    turn(&mut h.front, MS);
    assert_eq!(told(&h.log), ["configure", "up", "host"]);
    set_posture(&mut h, 2 * MS, DiscoveryPosture::Browse);
    assert_eq!(told(&h.log), ["configure", "up", "host", "unhost"]);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    assert_eq!(h.sink.count(HOST_CONFLICTED), 1, "a real give-up, recorded");
}

/// A host record given up as the front moved its addresses: the decoder
/// claims afresh under the new frame, so that claim is the front's to
/// withdraw when the posture leaves `publish`.
#[test]
fn a_host_conflict_crossing_new_addresses_leaves_the_new_claim_to_withdraw() {
    let mut h = publishing_scripted(Script::HostTakenLate, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    h.world.0.borrow_mut().interfaces = vec![eth0_holding(
        DiscoveryPosture::Publish,
        &[v4_at(2), v4_at(3)],
    )];
    h.front.on_interfaces(MS);
    turn(&mut h.front, MS);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "conflicted", Vec::new())],
        "what was asked for under the claim given up went with it"
    );
    assert!(
        told(&h.log).ends_with(&["host", "publish"]),
        "asked again under the new claim: {:?}",
        told(&h.log)
    );
    set_posture(&mut h, 2 * MS, DiscoveryPosture::Browse);
    assert_eq!(
        last_host(&h.log),
        Some((Vec::new(), 0)),
        "the claim the decoder made afresh is withdrawn"
    );
}

/// The decoder moves the host record's claim as conflicts make it; every
/// publication live there is told the name peers reach it at.
#[test]
fn a_host_record_moved_is_told_to_every_publication_live_there() {
    let mut h = publishing_scripted(Script::Rename, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk-2".to_vec())]
    );
    h.world.0.borrow_mut().interfaces = vec![eth0_holding(
        DiscoveryPosture::Publish,
        &[v4_at(2), v4_at(3)],
    )];
    h.front.on_interfaces(MS);
    turn(&mut h.front, MS);
    assert!(
        collected(&mut h.front, &who, session).is_empty(),
        "the same name, under a new frame, is no news"
    );
    h.world.0.borrow_mut().hostname = b"study".to_vec();
    h.front.on_configuration(2 * MS);
    turn(&mut h.front, 2 * MS);
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@study-2".to_vec())]
    );
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 0);
}

#[test]
fn a_decoder_naming_its_host_record_beyond_any_rename_is_condemned() {
    let h = publishing_scripted(Script::ForgeName, DiscoveryPosture::Publish);
    assert_eq!(h.sink.count(EVENT_WORKER_CRASHED), 1);
}

/// The stack keeps each family's ports apart: a publication served in one
/// family is not announced through a host record carrying the other, where
/// another process may serve the port.
#[test]
fn a_publication_goes_only_where_its_owner_serves_every_family_the_record_carries() {
    let stable_v6 = NetIfAddr {
        family: NetAddrFamily::V6,
        prefix: 64,
        state: NetAddrState::Preferred,
        addr: [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2],
        temporary: false,
    };
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    {
        let mut world = h.world.0.borrow_mut();
        world.interfaces = vec![eth0_holding(
            DiscoveryPosture::Publish,
            &[v4_at(2), stable_v6],
        )];
        world.serving.clear();
        world.serving.push((
            ProcId::from_raw([SERVER; 16]),
            NetAddrFamily::V6,
            631,
            SocketType::Stream,
            [0; 16],
        ));
    }
    h.front.on_interfaces(MS);
    link(&mut h.front, MS, V6, b"eth0", true);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 2 * MS, &who, ipp(), b"Hall", 631);
    request.expect("served in one family, it is admitted");
    turn(&mut h.front, 2 * MS);
    assert!(
        !told(&h.log).contains(&"publish"),
        "the record carries only IPv4, which the owner does not serve"
    );
    assert!(collected(&mut h.front, &who, session).is_empty());

    h.world.0.borrow_mut().serving.push((
        ProcId::from_raw([SERVER; 16]),
        NetAddrFamily::V4,
        631,
        SocketType::Stream,
        [0; 16],
    ));
    let (_, both) = publish_as(&mut h.front, 3 * MS, &who, ipp(), b"Annex", 631);
    both.unwrap();
    turn(&mut h.front, 3 * MS);
    assert_eq!(
        told(&h.log)
            .iter()
            .filter(|&&kind| kind == "publish")
            .count(),
        1
    );
}

/// A reading of the interfaces that fails announces nothing anywhere, and is
/// tried again after a wait that doubles with each failure.
#[test]
fn an_interface_reading_that_fails_announces_nothing_until_one_succeeds() {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    let who = server();
    let (session, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let request = request.unwrap();
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );
    h.world.0.borrow_mut().interfaces_refusal = Some(Errno::TimedOut);
    h.front.on_interfaces(MS);
    turn(&mut h.front, MS);
    assert!(told(&h.log).ends_with(&["withdraw", "unhost"]));
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "lapsed", Vec::new())]
    );
    assert_eq!(h.front.wake_at(), Some(MS + SEC));
    h.front.on_wake(MS + SEC).expect("no start due");
    assert_eq!(h.front.wake_at(), Some(MS + 3 * SEC), "the wait doubles");

    h.world.0.borrow_mut().interfaces_refusal = None;
    h.front.on_wake(MS + 3 * SEC).expect("no start due");
    turn(&mut h.front, MS + 3 * SEC);
    assert!(told(&h.log).ends_with(&["host", "publish"]));
    assert_eq!(
        collected(&mut h.front, &who, session),
        [(request, "live", b"Hall@desk".to_vec())]
    );
    assert_eq!(h.front.wake_at(), None, "read, nothing more is due");
}

/// Discovery off on an interface is the interface down for discovery: no
/// engine runs for it and nothing heard on it is relayed.
#[test]
fn a_link_set_off_is_down_for_discovery_whatever_its_sockets_say() {
    let mut h = harness(Script::Nothing);
    started(&mut h, 0);
    assert_eq!(told(&h.log), ["configure", "up"]);
    set_posture(&mut h, MS, DiscoveryPosture::Off);
    assert_eq!(told(&h.log), ["configure", "up", "down"]);
    deliver(&mut h.front, 2 * MS, &from(9, true, b"hello"));
    turn(&mut h.front, 2 * MS);
    assert_eq!(told(&h.log), ["configure", "up", "down"], "nothing relayed");
    set_posture(&mut h, 3 * MS, DiscoveryPosture::Browse);
    assert_eq!(told(&h.log), ["configure", "up", "down", "up"]);
}

#[test]
fn a_link_never_read_runs_no_discovery() {
    let world = FakeHost::default();
    let mut h = harness_with(world, &[], Script::Nothing);
    h.world.0.borrow_mut().interfaces.clear();
    h.front.on_wake(0).expect("keys draw");
    turn(&mut h.front, 0);
    h.front.on_delivery(
        0,
        &SocketDelivery::Link(SocketLinkEvent {
            socket: V4,
            interface: iface(b"eth0"),
            up: true,
        }),
    );
    turn(&mut h.front, 0);
    assert_eq!(told(&h.log), ["configure"]);
    h.world.0.borrow_mut().interfaces = vec![eth0(DiscoveryPosture::Browse)];
    h.front.on_interfaces(MS);
    turn(&mut h.front, MS);
    assert_eq!(told(&h.log), ["configure", "up"]);
}

/// A host record given up is claimed again under a new claim: the posture
/// leaving `publish` and returning is one.
#[test]
fn a_host_record_given_up_is_claimed_again_when_the_posture_returns() {
    let mut h = publishing_scripted(Script::HostTaken, DiscoveryPosture::Publish);
    let who = server();
    let (_, request) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    request.unwrap();
    turn(&mut h.front, MS);
    assert_eq!(told(&h.log), ["configure", "up", "host", "publish"]);
    set_posture(&mut h, 2 * MS, DiscoveryPosture::Browse);
    set_posture(&mut h, 3 * MS, DiscoveryPosture::Publish);
    assert!(
        told(&h.log).ends_with(&["host", "publish"]),
        "{:?}",
        told(&h.log)
    );
    assert_eq!(
        told(&h.log).iter().filter(|&&kind| kind == "host").count(),
        2
    );
}

/// A watch the stack refused for any reason but the port not being served
/// is the stack's refusal, not the publisher's.
#[test]
fn a_watch_refused_for_want_of_room_is_no_refusal_of_the_publisher() {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    h.world.0.borrow_mut().watch_refusal = Some(Errno::LimitExceeded);
    let who = server();
    let (_, refused) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    assert_eq!(refused, Err(Errno::LimitExceeded));
    assert_eq!(h.sink.count(REQUEST_DENIED), 0, "nothing to deny");
    assert!(watches(&h.world).is_empty());
}

/// Publications of two types on one socket share its one watch, which ends
/// with the last of them; the socket closing ends them all.
#[test]
fn publications_on_one_socket_share_its_watch() {
    let mut h = publishing_scripted(Script::Claim, DiscoveryPosture::Publish);
    let who = server();
    let ipps = ServiceTypeField {
        name: b"ipps",
        transport: Transport::Tcp,
    };
    let (session, first) = publish_as(&mut h.front, 0, &who, ipp(), b"Hall", 631);
    let first = first.unwrap();
    let second = publish_request(&mut h.front, 0, &who, session, ipps, b"Hall", 631).unwrap();
    assert_eq!(watches(&h.world).len(), 1, "one socket, one watch");
    let stopped = call(
        &mut h.front,
        MS,
        &who,
        &DiscoveryRequest::Stop {
            session,
            request: first,
        },
    );
    assert!(decode_status_reply(&stopped).is_ok());
    assert_eq!(watches(&h.world).len(), 1, "the other still uses it");

    let watch = watches(&h.world)[0];
    h.front
        .on_stream(2 * MS, &SocketStreamEvent::Released { socket: watch });
    turn(&mut h.front, 2 * MS);
    assert!(watches(&h.world).is_empty());
    assert!(drain(&mut h.front, &who, session).contains(&(second, "released", Vec::new())));
}
