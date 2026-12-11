//! The `Run` entry-point binary of `discoveryd`, installed at
//! `/System/Services/discoveryd.app/Run` (`plans/ZEROCONF.md`).
//!
//! One binary, two roles. Spawned in the sandbox's session-worker role it is
//! the decoder, holding two pipe ends and nothing else; started normally it is
//! the front, holding the multicast DNS and WS-Discovery sockets, the
//! connections metadata is fetched over, and the discovery endpoint.
//!
//! # The reactor
//!
//! One wait-set: the delivery port the stack posts datagrams and link events
//! to — registered only while the front will take them — the port fetch
//! connections' events and its publications' watch releases arrive on, the
//! decoder's two pipe ends, registered as its session wants them, the
//! discovery endpoint, the exits of its clients, room in each client port a
//! doorbell is owed to — watched only while one is, and changed only for a
//! port whose count crossed zero — the network and configuration notices, its
//! own signal intake, and a timeout for the one instant the front must next
//! act by, a doorbell's memory retry among them. The loop parks; it never
//! polls.
//!
//! Asked to stop, it withdraws everything it announces and waits — bounded —
//! for the decoder to send the last goodbye, so a peer drops this computer's
//! records at once rather than when their lifetimes run out.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;

    use tairix_abi::discovery_ipc::{
        DISCOVERY_ENDPOINT, DISCOVERY_MAX_REPLY, DISCOVERY_MAX_REQUEST,
    };
    use tairix_abi::discovery_policy::{DISCOVERY_POLICY_MAX, DISCOVERY_POLICY_PATH};
    use tairix_abi::net::{
        SocketAddr, SocketDatagram, SocketId, SocketStreamEvent, SocketType, WatchedEndpoint,
    };
    use tairix_abi::net_ipc::{
        address_parts, NetAddrFamily, NetInterfaceStateRecord, NetstackRequest, IF_NAME_LEN,
        NETSTACK_ENDPOINT, NETSTACK_LIST_LIMIT_MAX, NETSTACK_MAX_REPLY,
    };
    use tairix_abi::notice::NoticeTopic;
    use tairix_abi::reply::decode_page_reply;
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{Errno, FieldValue, Origin, ProcId, SignalIntakeOp};
    use tairix_caps::CapabilitySet;
    use tairix_discoveryd::decoder::Decoder;
    use tairix_discoveryd::events::{GRANTS_REFUSED, SERVICE_STARTED, SERVICE_UNAVAILABLE};
    use tairix_discoveryd::front::{Caller, Front, Host, Protocol, Sockets};
    use tairix_discoveryd::grants::Grants;
    use tairix_inline::ArrayString;
    use tairix_log::{Event, EventId, Field, Level};
    use tairix_net::{mdns, wsd, IpAddr};
    use tairix_rt::{LogSink, PrivatePort};
    use tairix_sandbox::rt::{
        serve_session_stdio, session_worker_role, RtSessionLauncher, SessionMembers,
    };
    use tairix_util::fallible;

    /// Exit code when the service cannot serve; the reason is logged first.
    const EXIT_UNAVAILABLE: i32 = 70;

    /// Delivery-port mailbox depth: room for a segment's burst of
    /// announcements while the front is busy, the bound on what the stack
    /// queues for it while the front is not draining, and the most one wake
    /// drains before the loop returns to its wait-set.
    const DELIVER_CAPACITY: usize = 64;

    /// Fetch-connection mailbox depth: a few events for each fetch in flight,
    /// and the most one wake drains. The stack holds the rest until it does.
    const STREAM_CAPACITY: usize = 32;

    /// Calls one client may hold at the discovery endpoint at once — a fixed
    /// memory bound, each call answered at once.
    const CALLER_DEPTH: usize = 16;

    /// Wait-set tokens.
    const TOKEN_PORT: u64 = 1;
    const TOKEN_READ: u64 = 2;
    const TOKEN_WRITE: u64 = 3;
    const TOKEN_CALL: u64 = 4;
    const TOKEN_EXIT: u64 = 5;
    const TOKEN_ROOM: u64 = 6;
    const TOKEN_STREAM: u64 = 7;
    const TOKEN_NETWORK: u64 = 8;
    const TOKEN_CONFIGURATION: u64 = 9;
    const TOKEN_SIGNAL: u64 = 10;

    /// Pages of interfaces read at most: far past every interface a machine
    /// holds, so a reply that never ends cannot hold the loop.
    const INTERFACE_PAGES_MAX: u32 = 64;

    /// How long a read of the stack's interfaces may wait on it.
    const INTERFACES_WITHIN_NS: u64 = tairix_abi::time::NANOS_PER_SEC_U64;

    /// The audit sink every record is written through.
    static LOG_SINK: LogSink = LogSink;

    /// The kernel, as the front sees it.
    struct RtHost {
        sockets: Sockets,
        /// Where fetch connections' events are delivered.
        stream_port: u64,
    }

    impl Host for RtHost {
        fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Errno> {
            tairix_rt::random_fill(out)
        }

        fn transmit(
            &mut self,
            protocol: Protocol,
            interface: [u8; IF_NAME_LEN],
            to: SocketAddr,
            payload: &[u8],
        ) -> Result<(), Errno> {
            let sockets = &self.sockets;
            let socket = match (protocol, to.family) {
                (Protocol::MulticastDns, NetAddrFamily::V4) => sockets.v4,
                (Protocol::MulticastDns, NetAddrFamily::V6) => sockets.v6,
                (Protocol::WsDiscovery, NetAddrFamily::V4) => sockets.wsd_v4,
                (Protocol::WsDiscovery, NetAddrFamily::V6) => sockets.wsd_v6,
            }
            .ok_or(Errno::NotFound)?;
            tairix_rt::net::send(socket, Some(to), Some(interface), payload)
        }

        fn fetch_open(
            &mut self,
            interface: [u8; IF_NAME_LEN],
            to: SocketAddr,
        ) -> Result<SocketId, Errno> {
            let socket = tairix_rt::net::stream_socket(to.family, self.stream_port)?;
            if let Err(errno) = tairix_rt::net::connect(socket, to, Some(interface)) {
                let _ = tairix_rt::net::close(socket);
                return Err(errno);
            }
            Ok(socket)
        }

        fn fetch_send(&mut self, socket: SocketId, bytes: &[u8]) -> Result<usize, Errno> {
            tairix_rt::net::stream_send(socket, bytes)
                .map(|taken| usize::try_from(taken).unwrap_or(bytes.len()))
        }

        fn fetch_close(&mut self, socket: SocketId) {
            let _ = tairix_rt::net::close(socket);
        }

        fn ring(&mut self, port: u64, doorbell: &[u8]) -> Result<(), Errno> {
            tairix_rt::ipc_send(port, doorbell)
        }

        fn watch(&mut self, peer: ProcId) -> Result<(), Errno> {
            tairix_rt::peer_watch(peer)
        }

        fn watch_endpoint(
            &mut self,
            owner: ProcId,
            family: NetAddrFamily,
            port: u16,
            sock_type: SocketType,
        ) -> Result<WatchedEndpoint, Errno> {
            let endpoint = SocketAddr {
                family,
                addr: [0; 16],
                port,
            };
            tairix_rt::net::watch(owner, endpoint, sock_type, self.stream_port)
        }

        fn unwatch(&mut self, watch: SocketId) {
            let _ = tairix_rt::net::close(watch);
        }

        fn discovery_interfaces(&mut self) -> Result<Vec<NetInterfaceStateRecord>, Errno> {
            let mut records = Vec::new();
            let mut reply = [0u8; NETSTACK_MAX_REPLY];
            for page in 0..INTERFACE_PAGES_MAX {
                let offset = page * u32::from(NETSTACK_LIST_LIMIT_MAX);
                let request = NetstackRequest::DiscoveryInterfaces {
                    offset,
                    limit: NETSTACK_LIST_LIMIT_MAX,
                };
                let len = tairix_rt::call_within(
                    NETSTACK_ENDPOINT,
                    &request.to_le_bytes(),
                    &mut reply,
                    INTERFACES_WITHIN_NS,
                )?;
                let (count, body) = decode_page_reply(
                    &reply[..len],
                    NetInterfaceStateRecord::WIRE_LEN,
                    NETSTACK_LIST_LIMIT_MAX,
                )?;
                records
                    .try_reserve(usize::from(count))
                    .map_err(|_| Errno::OutOfMemory)?;
                for chunk in body.as_chunks::<{ NetInterfaceStateRecord::WIRE_LEN }>().0 {
                    records.push(NetInterfaceStateRecord::from_bytes(chunk)?);
                }
                if count < NETSTACK_LIST_LIMIT_MAX {
                    return Ok(records);
                }
            }
            Ok(records)
        }

        fn hostname(&mut self) -> Result<Vec<u8>, Errno> {
            tairix_procinfo::hostname(&tairix_procinfo::IpcTransport)
                .map(String::into_bytes)
                .map_err(|_| Errno::NotFound)
        }
    }

    fn record(id: EventId, level: Level, message: &'static str, reason: &'static str) {
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level,
                id,
                message,
                fields: &[Field {
                    key: "reason",
                    value: FieldValue::Str(reason),
                }],
            },
        );
    }

    /// Record why the service cannot serve, and the exit code that says so.
    fn unavailable(reason: &'static str) -> i32 {
        record(
            SERVICE_UNAVAILABLE,
            Level::Error,
            "discoveryd: cannot serve",
            reason,
        );
        EXIT_UNAVAILABLE
    }

    /// The step of a family's socket set-up the stack refused, and why.
    struct Refused {
        step: &'static str,
        errno: Errno,
    }

    /// Open one family's socket on `port` and join `group`, delivering to
    /// `deliver`. A refused step closes what was opened.
    fn listen(
        family: NetAddrFamily,
        group: IpAddr,
        port: u16,
        deliver: u64,
    ) -> Result<SocketId, Refused> {
        let socket = tairix_rt::net::socket(family, deliver).map_err(|errno| Refused {
            step: "open",
            errno,
        })?;
        let local = SocketAddr {
            family,
            addr: [0u8; 16],
            port,
        };
        let (group_family, group_addr) = address_parts(group);
        let joined = tairix_rt::net::bind(socket, local)
            .map_err(|errno| Refused {
                step: "bind",
                errno,
            })
            .and_then(|_| {
                tairix_rt::net::join_multicast(
                    socket,
                    SocketAddr {
                        family: group_family,
                        addr: group_addr,
                        port: 0,
                    },
                )
                .map_err(|errno| Refused {
                    step: "join",
                    errno,
                })
            });
        if let Err(refused) = joined {
            let _ = tairix_rt::net::close(socket);
            return Err(refused);
        }
        Ok(socket)
    }

    /// What became of one family's socket, as the start record states it.
    fn describe(opened: &Result<SocketId, Refused>) -> ArrayString<64> {
        let mut text = ArrayString::new();
        let _ = match opened {
            Ok(_) => text.write_str("joined"),
            Err(refused) => write!(text, "{} refused: {}", refused.step, refused.errno),
        };
        text
    }

    /// The grants the store records. A store that is absent grants nothing,
    /// and so does one that cannot be opened, read, or taken whole — the
    /// refusal recorded, so an administrator learns why no application can
    /// browse.
    fn load_grants() -> Grants {
        let file = match tairix_rt::open(DISCOVERY_POLICY_PATH.as_bytes()) {
            Ok(file) => file,
            Err(err) if Errno::from_syscall(err) == Errno::NotFound => return Grants::default(),
            Err(_) => {
                record(
                    GRANTS_REFUSED,
                    Level::Warn,
                    "discoveryd: no application may browse",
                    "the grant store could not be opened",
                );
                return Grants::default();
            }
        };
        // One byte past the bound, so a store that exceeds it is seen to.
        let Some(mut store) = fallible::filled(DISCOVERY_POLICY_MAX + 1, 0u8) else {
            record(
                GRANTS_REFUSED,
                Level::Warn,
                "discoveryd: no application may browse",
                "the grant store could not be read into memory",
            );
            return Grants::default();
        };
        let mut filled = 0;
        while filled < store.len() {
            match file.read_at(filled as u64, &mut store[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(_) => {
                    record(
                        GRANTS_REFUSED,
                        Level::Warn,
                        "discoveryd: no application may browse",
                        "the grant store could not be read",
                    );
                    return Grants::default();
                }
            }
        }
        Grants::load(&store[..filled]).unwrap_or_else(|_| {
            record(
                GRANTS_REFUSED,
                Level::Warn,
                "discoveryd: no application may browse",
                "the grant store is malformed or past its bound",
            );
            Grants::default()
        })
    }

    /// Bind the discovery endpoint: unrestricted-sender, since the front
    /// admits every call against the caller's attested origin.
    fn bind_endpoint(set: u64) -> bool {
        let empty = CapabilitySet::empty();
        tairix_rt::call_create(
            DISCOVERY_ENDPOINT,
            &empty,
            &empty,
            DISCOVERY_MAX_REQUEST,
            DISCOVERY_MAX_REPLY,
            CALLER_DEPTH,
        ) == 0
            && tairix_rt::waitset_ctl(
                set,
                WaitSetOp::Add,
                WaitSourceKind::Endpoint,
                DISCOVERY_ENDPOINT,
                TOKEN_CALL,
            ) == 0
            && tairix_rt::waitset_ctl(set, WaitSetOp::Add, WaitSourceKind::PeerExit, 0, TOKEN_EXIT)
                == 0
    }

    /// Serve one waiting call. A call whose origin cannot be attested is
    /// never served.
    fn serve_call<L, H>(
        front: &mut Front<L, LogSink, H>,
        now: u64,
        request: &mut [u8],
        reply: &mut [u8],
    ) where
        L: tairix_sandbox::supervise::SessionLauncher,
        H: Host,
    {
        let Ok(Some(tairix_rt::ServedCall { ticket, len })) =
            tairix_rt::call_recv_ready(DISCOVERY_ENDPOINT, request)
        else {
            return;
        };
        let Ok(origin) = tairix_rt::peer_origin(DISCOVERY_ENDPOINT, ticket) else {
            let status = tairix_abi::reply::encode_status_reply(Err(Errno::PermissionDenied));
            let _ = tairix_rt::call_reply(DISCOVERY_ENDPOINT, ticket, &status);
            return;
        };
        let caller = ServedCaller { origin, ticket };
        let written = front.serve(now, &caller, &request[..len], reply);
        let _ = tairix_rt::call_reply(DISCOVERY_ENDPOINT, ticket, &reply[..written]);
    }

    /// The call `ticket` in service, which the kernel answers questions about
    /// only until it is replied to.
    struct ServedCaller {
        origin: Origin,
        ticket: u64,
    }

    impl Caller for ServedCaller {
        fn origin(&self) -> &Origin {
            &self.origin
        }

        fn owns_port(&self, port: u64) -> bool {
            tairix_rt::call_peer_port(DISCOVERY_ENDPOINT, self.ticket, port).is_ok()
        }
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime
    /// is set up and routes its return value through the `exit` syscall.
    fn main() -> i32 {
        // The worker role first, before anything else: a decoder never
        // behaves as the service.
        if session_worker_role() {
            let _ = serve_session_stdio(&mut Decoder::new());
            return 0;
        }

        let Ok(port) = PrivatePort::bind(SocketDatagram::MAX_WIRE_LEN, DELIVER_CAPACITY) else {
            return unavailable("the delivery port could not be bound");
        };
        let Ok(streams) = PrivatePort::bind(SocketStreamEvent::MAX_WIRE_LEN, STREAM_CAPACITY)
        else {
            return unavailable("the fetch connections' port could not be bound");
        };
        let deliver = port.id();
        let (mdns_v4, mdns_v6) = (IpAddr::V4(mdns::GROUP_V4), IpAddr::V6(mdns::GROUP_V6));
        let (wsd_v4, wsd_v6) = (IpAddr::V4(wsd::GROUP_V4), IpAddr::V6(wsd::GROUP_V6));
        let v4 = listen(NetAddrFamily::V4, mdns_v4, mdns::PORT, deliver);
        let v6 = listen(NetAddrFamily::V6, mdns_v6, mdns::PORT, deliver);
        let wsd_v4 = listen(NetAddrFamily::V4, wsd_v4, wsd::PORT, deliver);
        let wsd_v6 = listen(NetAddrFamily::V6, wsd_v6, wsd::PORT, deliver);
        let states = [&v4, &v6, &wsd_v4, &wsd_v6].map(describe);
        let families = [
            ("ipv4", &states[0]),
            ("ipv6", &states[1]),
            ("wsd_ipv4", &states[2]),
            ("wsd_ipv6", &states[3]),
        ]
        .map(|(key, state)| Field {
            key,
            value: FieldValue::Str(state.as_str()),
        });
        let sockets = Sockets {
            v4: v4.ok(),
            v6: v6.ok(),
            wsd_v4: wsd_v4.ok(),
            wsd_v6: wsd_v6.ok(),
        };
        if sockets.v4.is_none() && sockets.v6.is_none() {
            tairix_log::log(
                &LOG_SINK,
                &Event {
                    level: Level::Error,
                    id: SERVICE_UNAVAILABLE,
                    message: "discoveryd: cannot serve: no multicast DNS socket could be opened",
                    fields: &families,
                },
            );
            return EXIT_UNAVAILABLE;
        }
        let Ok(set) = u64::try_from(tairix_rt::waitset_create()) else {
            return unavailable("the reactor wait-set could not be created");
        };
        if !bind_endpoint(set) {
            return unavailable("the discovery endpoint could not be bound");
        }
        let stream_port = streams.id();
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Port,
            stream_port,
            TOKEN_STREAM,
        ) != 0
        {
            return unavailable("the fetch connections' port could not be watched");
        }
        let grants = load_grants();
        let Ok(mut front) = Front::new(
            RtSessionLauncher::own_binary(tairix_sandbox::WorkerMemory::Messages),
            LOG_SINK,
            RtHost {
                sockets,
                stream_port,
            },
            sockets,
            grants,
        ) else {
            return unavailable("the front's buffers could not be committed");
        };
        if !follow(set) {
            return unavailable("the notices and signals it follows could not be watched");
        }
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level: Level::Info,
                id: SERVICE_STARTED,
                message: "discoveryd: joined the discovery groups",
                fields: &families,
            },
        );
        let now = tairix_rt::clock_get();
        front.on_configuration(now);
        front.on_interfaces(now);
        serve(&mut front, set, deliver, stream_port)
    }

    /// Watch the notices whose moves change what is announced, and this
    /// process's own signal intake, which is how the service manager asks it
    /// to stop.
    fn follow(set: u64) -> bool {
        let notice = |topic: NoticeTopic, token| {
            tairix_rt::waitset_ctl(
                set,
                WaitSetOp::Add,
                WaitSourceKind::SystemNotice,
                u64::from(topic.as_u32()),
                token,
            ) == 0
        };
        notice(NoticeTopic::Network, TOKEN_NETWORK)
            && notice(NoticeTopic::Configuration, TOKEN_CONFIGURATION)
            && tairix_rt::signal_intake(SignalIntakeOp::Enable) == 0
            && tairix_rt::waitset_ctl(set, WaitSetOp::Add, WaitSourceKind::Signal, 0, TOKEN_SIGNAL)
                == 0
    }

    /// Serve for the life of the service, returning only the exit code of a
    /// failure it cannot serve past.
    fn serve<L>(
        front: &mut Front<L, LogSink, RtHost>,
        set: u64,
        deliver: u64,
        stream_port: u64,
    ) -> i32
    where
        L: tairix_sandbox::supervise::SessionLauncher,
    {
        let (Some(scratch), Some(stream), Some(request), Some(reply)) = (
            fallible::filled(SocketDatagram::MAX_WIRE_LEN, 0u8),
            fallible::filled(SocketStreamEvent::MAX_WIRE_LEN, 0u8),
            fallible::filled(DISCOVERY_MAX_REQUEST, 0u8),
            fallible::filled(DISCOVERY_MAX_REPLY, 0u8),
        ) else {
            return unavailable("the receive buffers could not be committed");
        };
        let mut buffers = Buffers {
            scratch,
            stream,
            request,
            reply,
        };
        let mut members = SessionMembers::new(set, TOKEN_READ, TOKEN_WRITE);
        let mut port_armed = false;
        loop {
            let now = tairix_rt::clock_get();
            if front.on_wake(now).is_err() {
                return unavailable("the random source cannot key a decoder");
            }
            if members
                .sync(front.descriptors(), front.wants_read(), front.wants_write())
                .is_err()
            {
                return unavailable("the decoder's pipes could not be watched");
            }
            // A port left registered while the front will not take from it
            // would wake the loop for nothing, level-triggered.
            let draining = front.wants_deliveries();
            if draining != port_armed {
                let op = if draining {
                    WaitSetOp::Add
                } else {
                    WaitSetOp::Del
                };
                if tairix_rt::waitset_ctl(set, op, WaitSourceKind::Port, deliver, TOKEN_PORT) != 0 {
                    return unavailable("the delivery port could not be watched");
                }
                port_armed = draining;
            }
            front.sync_room_watches(
                &mut |port| {
                    tairix_rt::waitset_ctl(
                        set,
                        WaitSetOp::Add,
                        WaitSourceKind::PortRoom,
                        port,
                        TOKEN_ROOM,
                    ) == 0
                },
                &mut |port| {
                    let _ = tairix_rt::waitset_ctl(
                        set,
                        WaitSetOp::Del,
                        WaitSourceKind::PortRoom,
                        port,
                        TOKEN_ROOM,
                    );
                },
            );

            let timeout = front
                .wake_at()
                .map_or(u64::MAX, |at| at.saturating_sub(now));
            let mut token = 0u64;
            let waited = tairix_rt::waitset_wait(set, timeout, &mut token);
            let now = tairix_rt::clock_get();
            if waited == 0 {
                on_token(front, token, now, (deliver, stream_port), &mut buffers);
            } else if Errno::from_syscall(waited) != Errno::TimedOut {
                // A dead wait-set would degrade the loop into a busy poll.
                return unavailable("the reactor wait-set failed");
            }
            if front.retired(tairix_rt::clock_get()) {
                return 0;
            }
        }
    }

    /// The loop's receive buffers.
    struct Buffers {
        scratch: Vec<u8>,
        stream: Vec<u8>,
        request: Vec<u8>,
        reply: Vec<u8>,
    }

    /// Carry out what the wait-set member `token` became ready for; `ports`
    /// are the delivery port and the fetch connections' port.
    fn on_token<L>(
        front: &mut Front<L, LogSink, RtHost>,
        token: u64,
        now: u64,
        (deliver, stream_port): (u64, u64),
        buffers: &mut Buffers,
    ) where
        L: tairix_sandbox::supervise::SessionLauncher,
    {
        match token {
            TOKEN_PORT => {
                // Bounded, so a segment that refills the mailbox as fast as it
                // drains cannot keep the loop from the decoder's pipes, its
                // clients, or its timer.
                for _ in 0..DELIVER_CAPACITY {
                    if !front.wants_deliveries() {
                        break;
                    }
                    let Ok(delivery) = tairix_rt::net::recv(deliver, &mut buffers.scratch) else {
                        break;
                    };
                    front.on_delivery(now, &delivery);
                }
            }
            TOKEN_STREAM => {
                for _ in 0..STREAM_CAPACITY {
                    let Ok(event) = tairix_rt::net::stream_recv(stream_port, &mut buffers.stream)
                    else {
                        break;
                    };
                    front.on_stream(now, &event);
                }
            }
            TOKEN_READ => front.on_decoder_readable(now),
            TOKEN_WRITE => front.on_decoder_writable(now),
            TOKEN_CALL => serve_call(front, now, &mut buffers.request, &mut buffers.reply),
            TOKEN_EXIT => {
                while let Ok(peer) = tairix_rt::peer_exit_take() {
                    front.on_peer_exit(now, peer);
                }
            }
            TOKEN_ROOM => front.retry_rings(),
            TOKEN_NETWORK => front.on_interfaces(now),
            TOKEN_CONFIGURATION => front.on_configuration(now),
            TOKEN_SIGNAL => {
                // Every signal observed is a request to stop.
                let _ = tairix_rt::signal_intake(SignalIntakeOp::Take);
                front.retire(now);
            }
            _ => {}
        }
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host the program's real entry — the freestanding `tairix-rt`
// `_start` path — is not compiled, so this inert `main` keeps the crate
// building under the host tooling. The front and the decoder are host-tested
// in their own modules.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
