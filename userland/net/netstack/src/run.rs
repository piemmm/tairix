//! The `Run` entry-point binary of the network-stack service, installed
//! at `/System/Services/netstack.app/Run` — the long-running user-space
//! service PID 1 `init` launches to own the network interfaces and serve
//! the `netstack-v1` IPC surface (`plans/NETWORK.md` §2.2).
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the
//! Rust userland runtime `tairix-rt` — never the C ABI, which exists
//! solely for programs *not* written in Rust. `tairix-rt` provides
//! `_start`, the per-process stack canary, the panic handler, the
//! `#[global_allocator]`, and the syscall wrappers; `tairix_rt::entry!`
//! names this program's `main`.
//!
//! # What this service does
//!
//! At startup it binds the well-known
//! [`tairix_abi::net_ipc::NETSTACK_ENDPOINT`] (an unrestricted-sender
//! call endpoint — any process may post, but the id is a reserved
//! rendezvous, so binding it needs the manifest's
//! `CAP_IPC_BIND_PRIVILEGED`: a squatter could otherwise receive
//! interface mutations and serve forged network state) and then parks on
//! a wait set, woken by requests and by the engines' one-shot deadlines
//! — never a polling loop. Each request is served by the
//! capability-checked [`tairix_netstack::serve`] dispatcher against the
//! caller's kernel-attested origin.
//!
//! PID 1 `init` launches this service at boot (its `DEFAULT_CONFIG`,
//! after `sysinfod` and before `devmgr`). NIC frame-ring channels join
//! this wait set as the device manager binds network drivers to the
//! service through the `BindDriver` admin op (`plans/NETWORK.md` N4d);
//! until then the interface table is empty, the deadline is unarmed, and
//! the loop parks solely on the endpoints.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy,
//! and fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
// Compiled only for the freestanding service binary, which links the
// optional `tairix-rt` runtime through the default `program` feature. The
// kernel and host tooling build only this crate's *library*, so this module
// (and `tairix-rt`) never enter those builds.
#[cfg(all(freestanding, feature = "program"))]
extern crate alloc;

#[cfg(all(freestanding, feature = "program"))]
mod program {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use tairix_abi::driver::net::{LinkState, MAC_ADDRESS_LEN};
    use tairix_abi::driver::net_channel::{
        notify_endpoint_for, NetChannelNotify, NET_CHANNEL_NOTIFY_LEN,
    };
    use tairix_abi::driver::net_ring::RingGeometry;
    use tairix_abi::driver::BufferClass;
    use tairix_abi::net::{SocketRequest, NETSTACK_SOCKET_ENDPOINT, SOCKET_MAX_REPLY};
    use tairix_abi::net_ipc::{
        encode_bind_driver_reply, NetBondConfigMsg, NetIfKind, NetInterfaceConfigMsg,
        NetstackRequest, IF_NAME_LEN, NETSTACK_ENDPOINT, NETSTACK_MAX_REPLY, NETSTACK_MAX_REQUEST,
    };
    use tairix_abi::notice::NoticeTopic;
    use tairix_abi::reply::encode_status_reply;
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{CapabilityId, Duration64, Errno, ORIGIN_WIRE_LEN};
    use tairix_caps::CapabilitySet;
    use tairix_log::{log, Event, EventId, Field, FieldValue, Level};
    use tairix_net::iface::{eui64_interface_id, TempAddrSource};
    use tairix_net::stack::StackEvent;
    use tairix_netstack::{
        events, queue_tx, serve, BondChange, Caller, CryptoCookieSecret, Delivery, FrameBatch,
        NetChannelClient, NetChannelTransport, Netstack, ServedCall, ServiceHint, ServiceOutcome,
        SocketService, LOOPBACK_NAME,
    };
    use tairix_rng::{FastRng, RandU64};
    use tairix_rt::changenotice::ChangeNotice;
    use tairix_rt::servicenotice::Watchdog;
    use tairix_rt::LogSink;

    /// Exit code when the service cannot serve; the reason is recorded first.
    const EXIT_UNAVAILABLE: i32 = 1;

    /// Calls one caller may hold at either endpoint (a fail-closed memory
    /// bound): a socket call blocks its thread, so a caller holds one per
    /// calling thread, and a further thread waits its turn.
    const CALLER_DEPTH: usize = 8;

    /// Wait-set member token of the admin request endpoint.
    const ENDPOINT_TOKEN: u64 = 1;

    /// Wait-set member token of the socket (data-plane control) endpoint.
    const SOCKET_TOKEN: u64 = 2;

    /// Wait-set member token of the exits of the principals holding sockets.
    const PEER_EXIT_TOKEN: u64 = 3;

    /// Wait-set member token of room in every delivery port still owed an
    /// event it had no room, or the stack no budget, for.
    const PORT_ROOM_TOKEN: u64 = 4;

    /// First wait-set token of a bound NIC channel's notify port. Channel
    /// slot `i` owns `CHANNEL_TOKEN_BASE + i`, so a wake's token names its
    /// slot directly.
    const CHANNEL_TOKEN_BASE: u64 = 5;

    /// Doorbells the one driver a notify port admits may have queued: it rings
    /// a single coalescing doorbell, so a tiny depth absorbs one racing the
    /// previous drain — a fail-closed memory bound.
    const NOTIFY_DEPTH: usize = 4;

    /// Sensitivity class of the frame rings. Link-layer frames are not
    /// treated as secrets (confidentiality is an upper-layer concern, e.g.
    /// TLS), matching every other frame-ring consumer; the shared region is
    /// still kernel-zeroed on map and on free regardless.
    const FRAME_CLASS: BufferClass = BufferClass::NonSensitive;

    /// The stack side of one bound NIC driver's `netchan-v1` device channel:
    /// the managed interface alias, the notify port the driver rings on
    /// receive (drained on each wake), and the channel client that owns the
    /// stack's mapping of the shared frame region.
    struct Channel {
        /// The managed interface's admin-chosen alias.
        iface: [u8; IF_NAME_LEN],
        /// The stack-owned notify mailbox the driver `ipc_send`s a wake to.
        notify: u64,
        /// The channel client (owns the `'static` frame-region mapping and
        /// the `ipc_call` doorbell transport).
        client: NetChannelClient<'static, RtNetChannelTransport>,
    }

    /// The channel client's doorbell transport: one `ipc_call` to the NIC
    /// driver process's device endpoint. The kernel gates the endpoint
    /// restricted-sender on `CAP_NET_RAW`, so only this stack may post.
    struct RtNetChannelTransport {
        /// The NIC driver's claimed device-channel endpoint id.
        endpoint: u64,
    }

    impl NetChannelTransport for RtNetChannelTransport {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            tairix_rt::ipc_call(self.endpoint, request, reply).map_err(Errno::from_syscall)
        }
    }

    /// One interface's RFC 8981 temporary-address randomness: a generator
    /// forked from the service's, so the randomised identifiers and desync
    /// jitter are unpredictable to off-path observers and no interface's
    /// stream tells another's.
    #[derive(Debug)]
    struct TempSource(FastRng);

    impl TempAddrSource for TempSource {
        fn fill_random(&mut self, out: &mut [u8]) {
            self.0.fill_bytes(out);
        }
    }

    /// The monotonic clock as the engine's `now`.
    fn now() -> Duration64 {
        Duration64::from_nanos(tairix_rt::clock_get())
    }

    /// Nanoseconds from `now` until the engines' earliest deadline —
    /// folding the per-interface deadlines and every connected stream's
    /// TCP timer — or [`tairix_abi::NO_TIMEOUT_NS`] (park
    /// indefinitely) when nothing is armed.
    fn timeout_ns(stack: &Netstack, sockets: &SocketService, watchdog: &Watchdog) -> u64 {
        // The liveness renewal is a deadline like any other: folded in
        // here, so an idle stack still proves it is alive without a second
        // timer and without ever polling. An unwatched stack contributes
        // `NO_TIMEOUT_NS` and the park stays indefinite.
        let renewal = watchdog.timeout_ns(now().saturating_total_nanos());
        let deadline = match (stack.next_deadline(), sockets.stream_next_deadline()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(d), None) | (None, Some(d)) => d,
            (None, None) => return renewal,
        };
        let engines = deadline
            .saturating_total_nanos()
            .saturating_sub(now().saturating_total_nanos())
            .max(1);
        engines.min(renewal)
    }

    /// Bind both call endpoints and watch them on a fresh wait-set, returning
    /// the set, or the reason neither can be served.
    ///
    /// Each endpoint is unrestricted-sender (empty `send_caps`), so any
    /// process may post — per-operation gating is enforced by the
    /// dispatcher against each caller's attested origin, not by the
    /// transport. `recv_caps` is empty: endpoint ownership already
    /// restricts receive to this task.
    fn bind_endpoints() -> Result<u64, &'static str> {
        let empty = CapabilitySet::empty();
        // Already bound, or no registry: PID 1 supervises and relaunches.
        if tairix_rt::call_create(
            NETSTACK_ENDPOINT,
            &empty,
            &empty,
            NETSTACK_MAX_REQUEST,
            NETSTACK_MAX_REPLY,
            CALLER_DEPTH,
        ) != 0
        {
            return Err("the admin endpoint could not be bound");
        }
        // A negative return is the `-errno` encoding; a non-negative one is
        // the minted handle.
        let set = u64::try_from(tairix_rt::waitset_create())
            .map_err(|_| "the reactor wait-set could not be created")?;
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Endpoint,
            NETSTACK_ENDPOINT,
            ENDPOINT_TOKEN,
        ) != 0
        {
            return Err("the admin endpoint could not be watched");
        }
        // The socket (data-plane control) endpoint: a second reserved
        // rendezvous, unrestricted-sender like the admin one — the socket
        // dispatcher gates every call on `CAP_NET` against the caller's
        // attested origin.
        if tairix_rt::call_create(
            NETSTACK_SOCKET_ENDPOINT,
            &empty,
            &empty,
            SocketRequest::MAX_WIRE_LEN,
            SOCKET_MAX_REPLY,
            CALLER_DEPTH,
        ) != 0
        {
            return Err("the socket endpoint could not be bound");
        }
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Endpoint,
            NETSTACK_SOCKET_ENDPOINT,
            SOCKET_TOKEN,
        ) != 0
        {
            return Err("the socket endpoint could not be watched");
        }
        // A principal that exits holding sockets never closes them, so its
        // exit is what frees their ports, groups, and buffers.
        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::PeerExit,
            0,
            PEER_EXIT_TOKEN,
        ) != 0
        {
            return Err("the exits of socket holders could not be watched");
        }
        Ok(set)
    }

    /// The per-boot secrets. They come first and fail closed: sequence
    /// numbers, SYN cookies, ephemeral ports, and identifiers drawn from a
    /// source that could not be keyed would be predictable to an off-path
    /// peer.
    struct Keys {
        secret: CryptoCookieSecret,
        rng: FastRng,
        /// One key for every hash over input a remote peer chooses: a bond's
        /// transmit flow hash, each interface's neighbour-cache index, and
        /// the socket table's demux.
        hash_key: tairix_hash::HashSeed,
    }

    /// Draw the [`Keys`] from the kernel random source; `Err` is the exit
    /// status, the failure logged.
    fn draw_keys() -> Result<Keys, i32> {
        let secret = CryptoCookieSecret::keyed_by(tairix_rt::random_fill).map_err(|errno| {
            unavailable(
                "the kernel random source cannot key the SYN cookies",
                Some(errno),
            )
        })?;
        let rng = FastRng::keyed_by(tairix_rt::random_fill).map_err(|errno| {
            unavailable(
                "the kernel random source cannot key the stack's generator",
                Some(errno),
            )
        })?;
        let hash_key = tairix_rt::hash_seed().ok_or_else(|| {
            unavailable(
                "the kernel random source cannot key peer-input hashing",
                None,
            )
        })?;
        Ok(Keys {
            secret,
            rng,
            hash_key,
        })
    }

    /// The stack, with its loopback interface. Each managed interface's stack
    /// draws its RFC 8981 privacy identifiers through a factory forked from
    /// `rng`; the engine consults it only while net.ipv6.privacy is enabled.
    fn make_stack(rng: &mut FastRng, hash_key: tairix_hash::HashSeed) -> Result<Netstack, Errno> {
        let mut temp_parent = rng.fork();
        let temp_factory =
            Box::new(move || Box::new(TempSource(temp_parent.fork())) as Box<dyn TempAddrSource>);
        let mut stack = Netstack::new(temp_factory, dhcp_rng_factory(rng.fork()), hash_key);
        stack.add_loopback(now())?;
        Ok(stack)
    }

    /// Bind the endpoints and serve requests for the life of the service.
    fn main() -> i32 {
        let Keys {
            secret,
            mut rng,
            hash_key,
        } = match draw_keys() {
            Ok(keys) => keys,
            Err(status) => return status,
        };
        let set = match bind_endpoints() {
            Ok(set) => set,
            Err(reason) => return unavailable(reason, None),
        };

        // This task's own never-reused id, used to name its per-channel
        // notify ports (the `notify_endpoint_for` naming rule). Without it
        // the notify-port id space cannot be formed, so fail closed.
        let pid = match tairix_rt::self_origin() {
            Ok(origin) => origin.pid(),
            Err(ret) => {
                let errno = Some(Errno::from_syscall(ret));
                return unavailable("the service's own origin could not be read", errno);
            }
        };
        let mut stack = match make_stack(&mut rng, hash_key) {
            Ok(stack) => stack,
            Err(errno) => {
                return unavailable("the loopback interface could not be made", Some(errno));
            }
        };
        let (mut state_notice, from) = ChangeNotice::resume(NoticeTopic::Network);
        stack.resume_state_changes(from);
        // The socket table's demux indices hash under the same process key
        // as the bond's flow hash: a peer chooses half of a connection key.
        let mut sockets = SocketService::new(hash_key);
        // The bound NIC channels by slot, grown as NICs bind; a slot whose
        // channel ended is the next bind's.
        let mut channels: Vec<Option<Channel>> = Vec::new();
        let mut request = [0u8; NETSTACK_MAX_REQUEST];
        let mut socket_request = [0u8; SocketRequest::MAX_WIRE_LEN];
        let mut reply = [0u8; NETSTACK_MAX_REPLY];
        let mut socket_reply = [0u8; SOCKET_MAX_REPLY];
        // Every endpoint is bound, so announce readiness: it establishes
        // `network-up` for the services that run only while the stack does,
        // and the reply carries the liveness interval this stack is held to.
        let mut watchdog = Watchdog::announce_ready(now().saturating_total_nanos());
        let mut rooms: Vec<u64> = Vec::new();
        loop {
            // What this host sent itself arrives first, so the stream events
            // it owes are posted below with every other.
            pump_loopback(&mut stack, &mut sockets, &mut channels, &secret);
            // Whatever the last event was, a link it moved is told to the
            // sockets whose memberships ride it, and every stream event it
            // left owed is posted, before anything else is.
            let mut owed = publish_links(&mut stack, &mut sockets);
            owed.extend(deliver_streams(
                &mut stack,
                &mut sockets,
                &mut channels,
                &secret,
            ));
            // Kernel memory is retried after a pause, since nothing wakes for
            // it; a port armed for room meanwhile could fire at once, for a
            // post the kernel would refuse again.
            let starved = sockets.take_starved();
            if starved {
                owed.clear();
            }
            arm_rooms(set, &mut rooms, &owed);
            report_lost(&mut sockets);
            publish_state(&mut stack, &mut state_notice);
            // Renew before computing the park, so a deadline that has just
            // lapsed is renewed now rather than yielding a zero timeout the
            // loop would spin on.
            watchdog.renew_if_due(now().saturating_total_nanos());
            // Park until a request arrives, a driver rings a notify port,
            // the engines' one-shot deadline lapses, the next liveness
            // renewal falls due, or a delivery the kernel had no memory for
            // is due again; a lapsed deadline pumps every channel so the
            // engines emit their timer-due frames (DAD, SLAAC RS, IGMP,
            // retransmits), then re-arms below against the new `now`.
            // Frames still on the loopback interface are work in hand: look
            // for any other event without parking, then come back to them.
            let loopback_pending = stack.loopback_pending();
            let mut timeout = if loopback_pending {
                0
            } else {
                timeout_ns(&stack, &sockets, &watchdog)
            };
            if starved {
                timeout = timeout.min(tairix_abi::ipc::IPC_MEMORY_RETRY_NS);
            }
            let token = match tairix_rt::waitset_wait(set, timeout) {
                Ok(Some(token)) => token,
                Ok(None) => {
                    if !loopback_pending {
                        pump_all(&mut stack, &mut sockets, &mut channels, &secret, now());
                    }
                    continue;
                }
                // A dead wait set would degrade the loop into a busy poll.
                Err(errno) => return unavailable("the serve wait set failed", Some(errno)),
            };
            match token {
                ENDPOINT_TOKEN => {
                    serve_admin(
                        &mut stack,
                        &sockets,
                        &mut channels,
                        &mut rng,
                        pid,
                        set,
                        &mut request,
                        &mut reply,
                    );
                    // An admin mutation (a bind, a per-interface or bond
                    // configuration) can queue engine output that must reach
                    // the wire now, not at some unrelated later event: a
                    // freshly-assigned address's duplicate-address-detection
                    // probe and multicast-listener report, a bond's presence
                    // re-announcement. Flush every channel once so that
                    // output is transmitted immediately — the admin request
                    // is the event that produced it (event-driven, never a
                    // poll). A read-only query queues nothing, so this is a
                    // cheap no-op for it.
                    pump_all(&mut stack, &mut sockets, &mut channels, &secret, now());
                }
                SOCKET_TOKEN => serve_socket(
                    &mut stack,
                    &mut sockets,
                    &mut channels,
                    &secret,
                    &mut rng,
                    &mut socket_request,
                    &mut socket_reply,
                ),
                PEER_EXIT_TOKEN => reclaim_exited(&mut stack, &mut sockets, &mut channels, &secret),
                // Owed link and stream events go out at the top of the loop.
                PORT_ROOM_TOKEN => {}
                other => serve_notify(&mut stack, &mut sockets, &mut channels, &secret, other),
            }
        }
    }

    /// A NIC driver rang the notify port for the channel token `token`
    /// names: drain the doorbell and pump that interface once (deliver any
    /// received datagrams to their sockets). An unknown token is ignored —
    /// a stale wake for a channel that is gone is harmless.
    fn serve_notify(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        token: u64,
    ) {
        let Some(index) = token.checked_sub(CHANNEL_TOKEN_BASE) else {
            return;
        };
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(Some(channel)) = channels.get_mut(index) else {
            return;
        };
        // Drain the coalescing doorbell so the wait-set member is not
        // immediately ready again, folding what every queued notify stated
        // into one hint for the pump.
        let hint = drain_notify(channel.notify);
        // A driver rings the notify port on *any* device interrupt, a
        // config-change (link) interrupt included, so this wake is exactly
        // where a member's link-down/up is discovered live. Handle the
        // change after the pump releases its borrow of `channel`, so the
        // failover announcement can go out the *other* member's channel.
        let link_change = pump_channel(stack, sockets, channel, secret, hint);
        if let Some((iface, link)) = link_change {
            handle_link_change(stack, sockets, channels, secret, iface, link, now());
        }
    }

    /// Apply a member NIC's live link change to the bond, audit whatever
    /// transition it produced, and transmit any resulting presence
    /// re-announcement. A change that moves no bond (a plain interface, or
    /// a bond whose path stayed put) is silent. Callable only where the
    /// whole `channels` table is in hand, because the announcement egresses
    /// the newly-selected member — a *different* channel from the one that
    /// reported the change.
    fn handle_link_change(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        iface: [u8; IF_NAME_LEN],
        link: LinkState,
        now: Duration64,
    ) {
        let change = stack.on_member_link_change(iface, link, now);
        audit_bond_change(&change, PATH_CHANGED_ON_LINK_REPORT);
        transmit_batch(stack, sockets, channels, secret, change.announcements);
    }

    /// The path-change audit message for a transition a member's own link
    /// report drove: a member died under the bond and it failed over.
    const PATH_CHANGED_ON_LINK_REPORT: &str =
        "netstack: bond transmit path changed on a member link report (presence re-announced)";

    /// The path-change audit message for a transition the failover
    /// monitor's sweep drove: a recovered member was readmitted past its
    /// up-delay and reclaimed the path (a deliberate failback).
    const PATH_CHANGED_ON_MONITOR_SWEEP: &str =
        "netstack: bond transmit path changed on a monitor readmission (presence re-announced)";

    /// Audit a bond mutation's transitions, each a distinct security-relevant
    /// fact and each recorded whether or not it produced a presence
    /// announcement — a path change on a bond holding no announceable
    /// address is still a path change, and a bond losing its last member
    /// never announces at all.
    fn audit_bond_change(change: &BondChange, path_changed: &'static str) {
        if change.came_up {
            audit(
                events::BOND_UP,
                Level::Info,
                "netstack: bond came up on its first eligible member (presence announced)",
            );
        }
        if change.path_changed {
            audit(events::BOND_FAILOVER, Level::Info, path_changed);
        }
        if change.went_down {
            audit(
                events::BOND_DOWN,
                Level::Warn,
                "netstack: bond lost its last eligible member (transmit fails closed)",
            );
        }
    }

    /// Serve one waiting admin request on [`NETSTACK_ENDPOINT`].
    ///
    /// `BindDriver` is intercepted here rather than in the pure [`serve`]
    /// dispatcher: provisioning a NIC channel needs shared memory, a bound
    /// notify port, and IPC the engine cannot perform. It is
    /// capability-checked (`CAP_NET_ADMIN`) against the caller's attested
    /// origin **before any state is touched**, exactly as [`serve`] gates
    /// every other admin op; every other request goes to [`serve`]
    /// unchanged.
    // The service loop's state is passed as disjoint borrows, so a bind can
    // take the channel table and the generator while `serve` takes the
    // stack; a context struct would hold them all under one borrow.
    #[allow(clippy::too_many_arguments)]
    fn serve_admin(
        stack: &mut Netstack,
        sockets: &SocketService,
        channels: &mut Vec<Option<Channel>>,
        rng: &mut FastRng,
        pid: u64,
        set: u64,
        request: &mut [u8],
        reply: &mut [u8],
    ) {
        // A call withdrawn since the wake, or a recv error (e.g. an oversize
        // request left queued), must not kill the server; drop it and continue.
        let Ok(Some(tairix_rt::ServedCall {
            ticket,
            len: request_len,
        })) = tairix_rt::call_recv_ready(NETSTACK_ENDPOINT, request)
        else {
            return;
        };
        let Some(caller) = attest(NETSTACK_ENDPOINT, ticket) else {
            return;
        };
        if let Ok(NetstackRequest::BindDriver {
            endpoint_id,
            iface,
            node_location,
        }) = NetstackRequest::from_bytes(&request[..request_len])
        {
            let result = serve_bind_driver(
                stack,
                channels,
                rng,
                &caller,
                pid,
                set,
                endpoint_id,
                iface,
                node_location,
            );
            let _ =
                tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &encode_bind_driver_reply(result));
            return;
        }
        // The per-interface configuration is a *separate* framed message (its
        // own magic), wider than the 64-byte request enum, so it is
        // intercepted here like `BindDriver` and matched by its magic before
        // the request decode. It is a pure state mutation, but decoding it
        // needs the wider frame, so the interception lives in the transport.
        if let Ok(msg) = NetInterfaceConfigMsg::from_bytes(&request[..request_len]) {
            let result = serve_interface_config(stack, channels, &caller, &msg);
            let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &encode_status_reply(result));
            return;
        }
        // The bond configuration is a third self-identifying framed message
        // (its own magic), decoded before the request enum like the two
        // above. It composes/reconfigures a bond over member interfaces.
        if let Ok(msg) = NetBondConfigMsg::from_bytes(&request[..request_len]) {
            let result = serve_bond_config(stack, &caller, &msg);
            let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &encode_status_reply(result));
            return;
        }
        match serve(
            stack,
            sockets,
            &caller,
            &LogSink,
            &request[..request_len],
            reply,
            now(),
        ) {
            Ok(len) => {
                let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &reply[..len]);
            }
            Err(err) => reply_error(NETSTACK_ENDPOINT, ticket, err),
        }
    }

    /// Capability-check and carry out a `BindDriver`: gate on
    /// `CAP_NET_ADMIN` against the caller's attested origin (fail closed,
    /// audited), then provision the channel. The interface stays unbound on
    /// any refusal.
    // The bind carries the whole channel context (stack, channel table,
    // generator, caller, ids, endpoint, alias, hardware location) as flat
    // arguments; a struct would only obscure the one call site.
    #[allow(clippy::too_many_arguments)]
    fn serve_bind_driver(
        stack: &mut Netstack,
        channels: &mut Vec<Option<Channel>>,
        rng: &mut FastRng,
        caller: &Caller,
        pid: u64,
        set: u64,
        endpoint_id: u64,
        iface: [u8; IF_NAME_LEN],
        node_location: u64,
    ) -> Result<[u8; MAC_ADDRESS_LEN], Errno> {
        if !caller.capabilities().holds(CapabilityId::NET_ADMIN) {
            audit(
                events::DRIVER_BIND_DENIED,
                Level::Warn,
                "netstack bind driver denied: caller lacks CAP_NET_ADMIN",
            );
            return Err(Errno::PermissionDenied);
        }
        match bind_driver(
            stack,
            channels,
            rng,
            pid,
            set,
            endpoint_id,
            iface,
            node_location,
            now(),
        ) {
            Ok(mac) => {
                audit(
                    events::DRIVER_BOUND,
                    Level::Info,
                    "netstack: NIC driver device channel bound to interface",
                );
                Ok(mac)
            }
            Err(err) => {
                // Report the exact provisioning step's errno so a failed
                // bind is diagnosable rather than opaque (fail loud); the
                // interface stays unbound regardless.
                audit_errno(
                    events::DRIVER_BIND_FAILED,
                    Level::Warn,
                    "netstack bind driver failed: provisioning refused (interface left unbound)",
                    err,
                );
                Err(err)
            }
        }
    }

    /// Capability-check and apply a per-interface configuration: gate on
    /// `CAP_NET_ADMIN` against the caller's attested origin (fail closed,
    /// audited) **before any state is touched**, then apply the whole
    /// message atomically ([`Netstack::apply_interface_config`]). A refusal
    /// (validation, an unmatched interface, an alias clash) leaves the
    /// interface untouched and is reported to the caller.
    fn serve_interface_config(
        stack: &mut Netstack,
        channels: &mut [Option<Channel>],
        caller: &Caller,
        msg: &NetInterfaceConfigMsg,
    ) -> Result<(), Errno> {
        if !caller.capabilities().holds(CapabilityId::NET_ADMIN) {
            audit(
                events::REQUEST_DENIED,
                Level::Warn,
                "netstack interface config denied: caller lacks CAP_NET_ADMIN",
            );
            return Err(Errno::PermissionDenied);
        }
        match stack.apply_interface_config(msg, now()) {
            Ok(renamed) => {
                // A driver channel is bound to an interface by *name*
                // (`service_interface` looks it up by name each pump). When
                // the apply renamed the interface to its admin alias, the
                // bound channel still holds the pre-rename name, so retarget
                // it here — otherwise the renamed interface can never be
                // pumped again (no DAD, no RX, no replies): it goes dark.
                if let Some((old, new)) = renamed {
                    if let Some(channel) = channels.iter_mut().flatten().find(|c| c.iface == old) {
                        channel.iface = new;
                    }
                }
                audit(
                    events::INTERFACE_CONFIG_APPLIED,
                    Level::Info,
                    "netstack: per-interface network configuration applied",
                );
                Ok(())
            }
            Err(err) => {
                // Report the exact refusal so a rejected configuration is
                // diagnosable (fail loud); the interface stays untouched.
                audit_errno(
                    events::ADMIN_REFUSED,
                    Level::Warn,
                    "netstack interface config refused (interface left untouched)",
                    err,
                );
                Err(err)
            }
        }
    }

    /// Capability-check and compose (or reconfigure) a bond: gate on
    /// `CAP_NET_ADMIN` against the caller's attested origin (fail closed,
    /// audited) **before any state is touched**, then apply the whole bond
    /// atomically ([`Netstack::apply_bond_config`]). A refusal (a member
    /// not present yet, an alias clash, validation) leaves the bond
    /// untouched and is reported to the caller.
    fn serve_bond_config(
        stack: &mut Netstack,
        caller: &Caller,
        msg: &NetBondConfigMsg,
    ) -> Result<(), Errno> {
        if !caller.capabilities().holds(CapabilityId::NET_ADMIN) {
            audit(
                events::REQUEST_DENIED,
                Level::Warn,
                "netstack bond config denied: caller lacks CAP_NET_ADMIN",
            );
            return Err(Errno::PermissionDenied);
        }
        match stack.apply_bond_config(msg, now()) {
            Ok(()) => {
                audit(
                    events::BOND_CONFIG_APPLIED,
                    Level::Info,
                    "netstack: bond interface composed/reconfigured",
                );
                Ok(())
            }
            Err(err) => {
                audit_errno(
                    events::BOND_CONFIG_REFUSED,
                    Level::Warn,
                    "netstack bond config refused (bond left untouched)",
                    err,
                );
                Err(err)
            }
        }
    }

    /// Serve one waiting socket request on [`NETSTACK_SOCKET_ENDPOINT`].
    // As `serve_admin`: the loop's state as disjoint borrows, so the socket
    // table and the generator are lent while the stack is too.
    #[allow(clippy::too_many_arguments)]
    fn serve_socket(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        rng: &mut FastRng,
        request: &mut [u8],
        reply: &mut [u8],
    ) {
        let Ok(Some(tairix_rt::ServedCall {
            ticket,
            len: request_len,
        })) = tairix_rt::call_recv_ready(NETSTACK_SOCKET_ENDPOINT, request)
        else {
            return;
        };
        let Some(caller) = attest(NETSTACK_SOCKET_ENDPOINT, ticket) else {
            return;
        };
        let mut entropy = || rng.next_u32();
        match sockets.serve(
            stack,
            &caller,
            &LogSink,
            &mut entropy,
            &request[..request_len],
            reply,
            now(),
        ) {
            Ok(out) => {
                // A socket is only handed to a principal whose exit will be
                // heard: one that is already gone, or cannot be watched, has
                // what it was just given taken back.
                if let Some(owner) = out.watch {
                    if let Err(err) = tairix_rt::peer_watch(owner) {
                        let tx = sockets.reclaim_owner(stack, owner, now());
                        transmit_batch(stack, sockets, channels, secret, tx);
                        reply_error(NETSTACK_SOCKET_ENDPOINT, ticket, err);
                        return;
                    }
                }
                let _ = tairix_rt::call_reply(NETSTACK_SOCKET_ENDPOINT, ticket, &reply[..out.len]);
                // Transmit any frames the operation produced (the datagram
                // itself, a neighbour resolution, an IGMP/MLD report, or an
                // ACK opened by an accept) out their interfaces and pump so
                // the driver doorbell sends them and any received reply is
                // delivered.
                transmit_batch(stack, sockets, channels, secret, out.tx);
            }
            Err(err) => reply_error(NETSTACK_SOCKET_ENDPOINT, ticket, err),
        }
    }

    /// Free what every principal that has exited still held: each watched
    /// holder's sockets, ports, group memberships, and connections.
    fn reclaim_exited(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
    ) {
        while let Ok(owner) = tairix_rt::peer_exit_take() {
            let tx = sockets.reclaim_owner(stack, owner, now());
            transmit_batch(stack, sockets, channels, secret, tx);
        }
    }

    /// Announce that the interfaces moved, when they did, so every surface
    /// that shows them reads them again. The first call announces whatever
    /// the table holds: an earlier instance's interfaces are not this one's.
    fn publish_state(stack: &mut Netstack, notice: &mut ChangeNotice) {
        stack.publish_state();
        if notice.announce(stack.state_changes()).is_ok() {
            return;
        }
        log(
            &LogSink,
            &Event {
                level: Level::Error,
                id: events::NOTICE_UNAVAILABLE,
                message: "netstack: an interface change could not be published; surfaces may lag",
                fields: &[],
            },
        );
    }

    /// Post one delivery frame to a client's port.
    fn post(port: u64, frame: &[u8]) -> Result<(), Errno> {
        tairix_rt::ipc_send(port, frame)
    }

    /// Publish the links and tell each socket whose memberships ride one
    /// what moved, returning the delivery ports that could not take it all.
    fn publish_links(stack: &mut Netstack, sockets: &mut SocketService) -> Vec<u64> {
        stack.publish_links();
        sockets.tell_links(stack.links(), stack.link_epoch(), &mut post)
    }

    /// Post the stream events the sockets are owed and send the window
    /// updates the bytes taken owe, returning the ports of every socket
    /// still owed one.
    fn deliver_streams(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
    ) -> Vec<u64> {
        let tx = sockets.deliver_owed(stack, now(), &mut post);
        transmit_batch(stack, sockets, channels, secret, tx);
        sockets.owed_ports()
    }

    /// Park on room in exactly the delivery ports still owed an event, so
    /// an event is late but never lost. Room is level-triggered, so a port
    /// that has room already wakes the next wait at once.
    fn arm_rooms(set: u64, rooms: &mut Vec<u64>, owed: &[u64]) {
        rooms.retain(|port| {
            let owed = owed.contains(port);
            if !owed {
                let _ = tairix_rt::waitset_ctl(
                    set,
                    WaitSetOp::Del,
                    WaitSourceKind::PortRoom,
                    *port,
                    PORT_ROOM_TOKEN,
                );
            }
            owed
        });
        for &port in owed {
            if rooms.contains(&port) || rooms.try_reserve(1).is_err() {
                continue;
            }
            let armed = tairix_rt::waitset_ctl(
                set,
                WaitSetOp::Add,
                WaitSourceKind::PortRoom,
                port,
                PORT_ROOM_TOKEN,
            ) == 0;
            if armed {
                rooms.push(port);
            }
        }
    }

    /// Record how many deliveries client ports refused were given up on, once
    /// the count has doubled since it was last recorded.
    fn report_lost(sockets: &mut SocketService) {
        let Some(total) = sockets.lost_to_report() else {
            return;
        };
        log(
            &LogSink,
            &Event {
                level: Level::Warn,
                id: events::DELIVERIES_LOST,
                message: "netstack: deliveries client ports refused were given up on",
                fields: &[Field {
                    key: "total",
                    value: FieldValue::UnsignedInt(total),
                }],
            },
        );
    }

    /// Read and decode the caller's kernel-attested origin for `ticket`
    /// on `endpoint`, replying a typed error and returning [`None`] when
    /// it cannot be attested (fail closed — never serve an unattested
    /// request).
    fn attest(endpoint: u64, ticket: u64) -> Option<Caller> {
        match tairix_rt::peer_origin(endpoint, ticket) {
            Ok(origin) => Some(Caller::new(
                origin,
                ServedCall {
                    endpoint,
                    ticket,
                    probe: |endpoint, ticket, port| {
                        tairix_rt::call_peer_port(endpoint, ticket, port).is_ok()
                    },
                },
            )),
            Err(err) => {
                reply_error(endpoint, ticket, err);
                None
            }
        }
    }

    /// Answer `ticket` on `endpoint` with the status frame carrying `err`.
    fn reply_error(endpoint: u64, ticket: u64, err: Errno) {
        let frame = encode_status_reply(Err(err));
        let _ = tairix_rt::call_reply(endpoint, ticket, &frame);
    }

    /// Emit one field-less audit record through the system log.
    fn audit(id: EventId, level: Level, message: &'static str) {
        log(
            &LogSink,
            &Event {
                level,
                id,
                message,
                fields: &[],
            },
        );
    }

    /// Emit an audit record carrying the `errno` of the decision it reports,
    /// so a provisioning failure states its cause (fail loud) rather than
    /// leaving an opaque "refused".
    fn audit_errno(id: EventId, level: Level, message: &'static str, err: Errno) {
        log(
            &LogSink,
            &Event {
                level,
                id,
                message,
                fields: &[Field {
                    key: "errno",
                    value: FieldValue::SignedInt(i64::from(err.as_i32())),
                }],
            },
        );
    }

    /// Provision a NIC driver process's device channel into a managed
    /// interface: query the driver's facts, size and create the shared
    /// frame region, grant it, bind a notify port, attach, derive the
    /// interface's IPv6/IPv4 identity, and add it to the table. Every
    /// resource acquired is released on any later failure, so a rejected
    /// bind never half-provisions (fail closed).
    ///
    /// The driver is the channel *server* (it owns the device); the stack
    /// is the *client* that owns the frame region — so any NIC driver
    /// serves any stack build.
    // Each argument is an independent provisioning input (stack, channel
    // table, generator, ids, endpoint, alias, hardware location, clock);
    // bundling them would only obscure the single call site.
    #[allow(clippy::too_many_arguments)]
    fn bind_driver(
        stack: &mut Netstack,
        channels: &mut Vec<Option<Channel>>,
        rng: &mut FastRng,
        pid: u64,
        set: u64,
        endpoint_id: u64,
        iface: [u8; IF_NAME_LEN],
        node_location: u64,
        now: Duration64,
    ) -> Result<[u8; MAC_ADDRESS_LEN], Errno> {
        let index = if let Some(index) = channels.iter().position(Option::is_none) {
            index
        } else {
            channels.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
            channels.push(None);
            channels.len() - 1
        };
        // Every slot past the notify id's own field is refused, never aliased.
        let notify = notify_endpoint_for(pid, index as u64).ok_or(Errno::LimitExceeded)?;

        // Learn the device before sizing anything: the facts fix the ring
        // geometry both sides bind over.
        let mut transport = RtNetChannelTransport {
            endpoint: endpoint_id,
        };
        let facts = NetChannelClient::query_facts(&mut transport)?;
        facts.validate()?;
        let mac = *facts.mac.as_octets();
        let machine = tairix_rt::boot_facts().ok();
        let machine = machine.as_ref();
        // Ring depths, receive-queue breadth, and the segmentation slot
        // capacity all come from the device's facts and the machine the
        // kernel attested — never a hand-picked slot count. `for_device` is
        // the one definition both sides derive from, so the driver's attach
        // validation agrees.
        let geometry = RingGeometry::for_device(&facts, machine)?;
        let region_len = geometry.region_len();

        // Create and map the shared frame region (owner mapping), then mint
        // the driver's grant handle for it.
        let mut region_id = 0u64;
        let created = tairix_rt::shm_create(region_len, &mut region_id);
        // A negative return is the `-errno` encoding; a non-negative one is
        // this process's mapped base address.
        let Ok(base) = u64::try_from(created) else {
            return Err(Errno::from_syscall(created));
        };
        // A base the pointer width cannot hold is refused and the mapping
        // released, never truncated into a wild pointer.
        let Ok(base_addr) = usize::try_from(base) else {
            let _ = tairix_rt::shm_unmap(base);
            return Err(Errno::OutOfRange);
        };
        // SAFETY: `shm_create` mapped exactly `region_len` bytes of zeroed,
        // cacheable, RW (non-executable), guard-bracketed memory into this
        // process at `base_addr`, owned by this process. Nothing else in this
        // address space aliases the region, so a single exclusive
        // `&'static mut [u8]` over exactly `region_len` bytes is sound; it
        // lives as long as the channel (the whole service lifetime) and is
        // released only by the `shm_unmap` on a failure path below. The
        // driver maps the same frames through its own grant and never
        // touches ring bytes across a `Service` doorbell.
        let region: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(base_addr as *mut u8, region_len) };

        let granted = tairix_rt::shm_grant(region_id, endpoint_id);
        // A negative return is the `-errno` encoding; a non-negative one is
        // the minted grant handle.
        let Ok(grant) = u64::try_from(granted) else {
            let _ = tairix_rt::shm_unmap(base);
            return Err(Errno::from_syscall(granted));
        };

        // Bind the notify mailbox the driver rings on receive. Its id is
        // the non-reserved, per-(pid, slot) `notify_endpoint_for` name, so
        // the bind needs no privilege and cannot collide.
        if tairix_rt::port_bind(notify, NET_CHANNEL_NOTIFY_LEN, NOTIFY_DEPTH) != 0 {
            let _ = tairix_rt::shm_unmap(base);
            return Err(Errno::AlreadyExists);
        }
        // The port's id is derived from this service's pid, so only the
        // driver serving the channel is admitted: no one else may forge a
        // link change or a back-pressure claim into it, and the admission
        // discards whatever another sent before it.
        if let Err(err) = tairix_rt::port_admit(notify, endpoint_id) {
            let _ = tairix_rt::shm_unmap(base);
            return Err(err);
        }

        // Attach hands the region and notify port to the driver; on refusal
        // the mapping is released (the driver never saw a usable channel).
        let client =
            match NetChannelClient::attach(transport, region, geometry, FRAME_CLASS, grant, notify)
            {
                Ok(client) => client,
                Err(err) => {
                    let _ = tairix_rt::shm_unmap(base);
                    return Err(err);
                }
            };

        // Join the notify port to the wait set before adding the interface,
        // so a failure to add the interface only has to undo the membership.
        let token = CHANNEL_TOKEN_BASE + index as u64;
        if tairix_rt::waitset_ctl(set, WaitSetOp::Add, WaitSourceKind::Port, notify, token) != 0 {
            let _ = client.detach();
            let _ = tairix_rt::shm_unmap(base);
            return Err(Errno::DeviceFault);
        }

        // Derive the interface's IPv6 identity from the device MAC (modified
        // EUI-64) and a CSPRNG IPv4 identification seed (entropy stays at
        // the service seam; the engine is pure), then add the interface.
        let interface_id = eui64_interface_id(*facts.mac.as_octets());
        let mut ident = [0u8; 2];
        rng.fill_bytes(&mut ident);
        let ipv4_ident_seed = u16::from_le_bytes(ident);
        if let Err(err) = stack.add_interface(
            iface,
            NetIfKind::Ethernet,
            facts,
            interface_id,
            ipv4_ident_seed,
            node_location,
            now,
        ) {
            let _ =
                tairix_rt::waitset_ctl(set, WaitSetOp::Del, WaitSourceKind::Port, notify, token);
            let _ = client.detach();
            let _ = tairix_rt::shm_unmap(base);
            return Err(err);
        }

        channels[index] = Some(Channel {
            iface,
            notify,
            client,
        });
        Ok(mac)
    }

    /// A DHCPv4 client randomness factory: each configured DHCP interface
    /// gets its own generator, forked from `parent`, yielding the RFC 2131
    /// transaction ids and backoff jitter an off-path spoofer must not
    /// predict.
    fn dhcp_rng_factory(mut parent: FastRng) -> tairix_netstack::DhcpRngFactory {
        Box::new(move || {
            let mut child = parent.fork();
            Box::new(move || child.next_u32()) as Box<dyn FnMut() -> u32>
        })
    }

    /// Record why the service cannot serve, and the exit code that says so.
    fn unavailable(reason: &'static str, errno: Option<Errno>) -> i32 {
        let fields = [
            Field {
                key: "reason",
                value: FieldValue::Str(reason),
            },
            Field {
                key: "errno",
                value: errno.map_or(FieldValue::Null, FieldValue::Error),
            },
        ];
        log(
            &LogSink,
            &Event {
                level: Level::Error,
                id: events::SERVICE_UNAVAILABLE,
                message: "netstack: cannot serve",
                fields: &fields,
            },
        );
        EXIT_UNAVAILABLE
    }

    /// Bounded pump rounds per channel: a doorbell can leave inbound
    /// frames the current `service_interface` did not re-harvest (a
    /// SYN-ACK on the RX ring), and driving a segment can produce egress
    /// frames that need another doorbell, so the pump iterates until the
    /// interface is quiet — never unbounded (a hostile flood cannot pin it).
    const PUMP_ROUNDS: usize = 32;

    /// Stage each interface's outbound frame batch onto its channel's TX
    /// ring and pump it, so the driver doorbell transmits it. The loopback
    /// interface's batch waits for its next pass at the top of the loop. A
    /// batch for an interface with no bound channel is dropped — its link is
    /// gone.
    fn transmit_batch(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        batch: FrameBatch,
    ) {
        for (name, frames) in batch {
            if name == LOOPBACK_NAME {
                stack.queue_loopback(frames);
                continue;
            }
            // Resolve the frame's target channel: a bond tag becomes its
            // selected member; a member/plain tag is itself. A batch for an
            // interface with no bound channel (or a bond with no eligible
            // member) is dropped — its link is gone.
            let target = stack.egress_member(name, 0).unwrap_or(name);
            let Some(channel) = channels.iter_mut().flatten().find(|c| c.iface == target) else {
                continue;
            };
            let _ = queue_tx(&mut channel.client, &frames);
            // A link change observed while draining a TX batch is left for
            // the next notify/timer pump to act on (the channels table is
            // borrowed here); `facts.link` is untouched until handled, so it
            // is re-observed then, never lost. The queued frames themselves
            // are what make this pump doorbell, so it needs no hint.
            let _ = pump_channel(stack, sockets, channel, secret, ServiceHint::default());
        }
    }

    /// `ipc_send` each datagram delivery to its socket's async port. One the
    /// port refuses is dropped, as a full UDP receive queue drops one, and
    /// counted, so the loss is reported rather than silent.
    fn emit_deliveries(sockets: &mut SocketService, deliveries: &[Delivery]) {
        for delivery in deliveries {
            sockets.datagram_posted(tairix_rt::ipc_send(
                delivery.deliver_port,
                &delivery.datagram,
            ));
        }
    }

    /// Pump one channel-backed interface to quiescence: transmit staged
    /// frames, doorbell the driver, harvest received frames, and route each
    /// engine event to the socket layer — a datagram to its bound socket, a
    /// TCP segment to its connection (whose response frames are re-queued
    /// onto this channel and re-transmitted in the same pump). A ring or
    /// device fault leaves the interface in place; the next wake retries.
    ///
    /// Returns the interface's live link change, if the driver's service
    /// report showed one during this pump, for the caller to feed to
    /// [`handle_link_change`] once it holds the whole channels table (a
    /// failover announcement egresses a *different* member's channel).
    fn pump_channel(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channel: &mut Channel,
        secret: &CryptoCookieSecret,
        hint: ServiceHint,
    ) -> Option<([u8; IF_NAME_LEN], LinkState)> {
        let mut link_change = None;
        // The hint describes the wake, so it applies to the first round
        // only: a later round has already released any masked source and
        // observed the link the first doorbell reported.
        let mut hint = hint;
        let mut at = now();
        for _ in 0..PUMP_ROUNDS {
            let Ok(outcome) = stack.service_interface(channel.iface, &mut channel.client, at, hint)
            else {
                return link_change;
            };
            // Read once the round holds its frames, so no frame is stamped
            // before it arrived.
            at = now();
            hint = ServiceHint::default();
            if let Some(link) = outcome.link_change {
                link_change = Some((channel.iface, link));
            }
            if outcome.multicast_refused.is_some() {
                audit(
                    events::MULTICAST_FILTER_REFUSED,
                    Level::Warn,
                    "netstack: NIC refused the multicast group set; those groups are not delivered",
                );
            }
            let saw_event = !outcome.events.is_empty();
            let mut staged = false;
            for (name, frames) in dispatch(stack, sockets, secret, &outcome, at) {
                // A connection's frames are tagged by its logical interface;
                // resolve a bond to its active member so a reply staged here
                // lands on the member this pump drives.
                let target = stack.egress_member(name, 0).unwrap_or(name);
                if target == channel.iface && !frames.is_empty() {
                    let _ = queue_tx(&mut channel.client, &frames);
                    staged = true;
                }
            }
            if !saw_event && !staged {
                break;
            }
        }
        link_change
    }

    /// Route one pass's engine events: audit what is audited, deliver
    /// datagrams and echoes to their sockets, and feed each TCP segment to
    /// its connection, returning the frames the connections answered with.
    fn dispatch(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        secret: &CryptoCookieSecret,
        outcome: &ServiceOutcome,
        at: Duration64,
    ) -> FrameBatch {
        let mut tx = FrameBatch::new();
        for event in &outcome.events {
            if stack.forged(outcome.interface, event) {
                continue;
            }
            match event {
                StackEvent::EchoRequestServed { .. } => audit(
                    events::INBOUND_ECHO_SERVED,
                    Level::Info,
                    "netstack: inbound echo request served (reply queued)",
                ),
                StackEvent::DhcpLeaseAcquired { .. } => audit(
                    events::DHCP_LEASE_ACQUIRED,
                    Level::Info,
                    "netstack: DHCPv4 lease acquired (address applied)",
                ),
                StackEvent::DhcpLeaseLost => audit(
                    events::DHCP_LEASE_LOST,
                    Level::Info,
                    "netstack: DHCPv4 lease lost (address withdrawn)",
                ),
                StackEvent::Dhcp6LeaseAcquired { .. } => audit(
                    events::DHCP6_LEASE_ACQUIRED,
                    Level::Info,
                    "netstack: DHCPv6 lease acquired (address applied)",
                ),
                StackEvent::Dhcp6LeaseLost => audit(
                    events::DHCP6_LEASE_LOST,
                    Level::Info,
                    "netstack: DHCPv6 lease lost (address withdrawn)",
                ),
                StackEvent::UdpDatagram { .. }
                | StackEvent::EchoReply { .. }
                | StackEvent::EchoError { .. } => {
                    let deliveries = sockets.deliver(event, outcome.interface, at);
                    emit_deliveries(sockets, &deliveries);
                }
                StackEvent::TcpSegment {
                    source,
                    destination,
                    ecn,
                    segment,
                } => {
                    let io = sockets.on_tcp_segment(
                        stack,
                        outcome.interface,
                        *source,
                        *destination,
                        *ecn,
                        segment,
                        at,
                        secret,
                    );
                    if io.cookies_engaged {
                        audit(
                            events::SYN_COOKIES_ENGAGED,
                            Level::Warn,
                            events::SYN_COOKIES_ENGAGED_MESSAGE,
                        );
                    }
                    tx.extend(io.tx);
                }
                _ => {}
            }
        }
        tx
    }

    /// Deliver what waits on the loopback interface, a bounded number of
    /// passes per turn of the loop; what is left keeps the next wait from
    /// parking.
    fn pump_loopback(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
    ) {
        for _ in 0..PUMP_ROUNDS {
            let at = now();
            let Some(outcome) = stack.service_loopback(at) else {
                return;
            };
            let tx = dispatch(stack, sockets, secret, &outcome, at);
            transmit_batch(stack, sockets, channels, secret, tx);
            if !stack.loopback_pending() {
                return;
            }
        }
    }

    /// Pump every bound channel (a deadline lapse): first advance every
    /// connected stream's TCP timers (retransmit, delayed ACK, persist,
    /// user timeout, TIME-WAIT) and distribute their frames/events, then
    /// pump each channel so each interface's engine emits its own timer-due
    /// work (DAD, SLAAC RS, IGMP/MLD, neighbour retransmits).
    fn pump_all(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        now: Duration64,
    ) {
        let io = sockets.advance_streams(stack, now);
        transmit_batch(stack, sockets, channels, secret, io.tx);
        pump_loopback(stack, sockets, channels, secret);
        // Advance every bond's failover health monitor (admitting recovered
        // members past their up-delay), audit whatever transition that
        // produced, and transmit the gratuitous announcements.
        let change = stack.advance_bonds(now);
        audit_bond_change(&change, PATH_CHANGED_ON_MONITOR_SWEEP);
        transmit_batch(stack, sockets, channels, secret, change.announcements);
        // Pump each channel; collect any live link change a driver report
        // surfaced so it can be applied after this borrow of `channels`
        // ends (a failover announcement egresses a *different* member's
        // channel). Bounded by the channel count.
        let mut link_changes: Vec<([u8; IF_NAME_LEN], LinkState)> = Vec::new();
        for channel in channels.iter_mut().flatten() {
            // A timer- or admin-driven pump was not woken by a notify, so
            // it knows nothing the driver has not already reported.
            if let Some(change) =
                pump_channel(stack, sockets, channel, secret, ServiceHint::default())
            {
                link_changes.push(change);
            }
        }
        for (iface, link) in link_changes {
            handle_link_change(stack, sockets, channels, secret, iface, link, now);
        }
    }

    /// Drain a channel's notify mailbox and fold what it said into one
    /// [`ServiceHint`].
    ///
    /// Every queued doorbell is consumed so the wait-set member is not
    /// immediately ready again. Each carries whether the driver saw its link
    /// change, its cumulative pre-filter count, and whether it masked its
    /// completion source, so the fold keeps the *latest* count and any
    /// link-change or back-pressure claim: a single notify demanding a
    /// doorbell must not be lost behind a later one that does not.
    ///
    /// A notify that will not decode is dropped but still counts as
    /// back-pressure — the safe direction, since the alternative is leaving
    /// a masked device receiving nothing.
    fn drain_notify(notify: u64) -> ServiceHint {
        let mut frame = [0u8; NET_CHANNEL_NOTIFY_LEN];
        let mut sender = [0u8; ORIGIN_WIRE_LEN];
        let mut hint = ServiceHint::default();
        while let Ok(len) = tairix_rt::ipc_recv(notify, &mut frame, &mut sender) {
            match NetChannelNotify::decode(&frame[..len]) {
                Ok(notify) => {
                    hint.link_changed |= notify.link_changed;
                    hint.back_pressure |= notify.back_pressure;
                    hint.filtered = Some(notify.filtered);
                }
                Err(_) => hint.back_pressure = true,
            }
        }
        hint
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// Whenever the real freestanding `tairix-rt` `_start` path is not compiled —
// on the host (`cargo build --workspace`, clippy, fmt), or for a
// `program`-less build of this crate — this inert `main` keeps the crate
// building under the host tooling. It performs no I/O.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
