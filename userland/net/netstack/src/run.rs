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

    use tairix_abi::driver::net::{DeviceFacts, LinkState};
    use tairix_abi::driver::net_channel::{
        notify_endpoint_for, NetChannelNotify, NET_CHANNEL_NOTIFY_LEN,
    };
    use tairix_abi::driver::net_ring::RingGeometry;
    use tairix_abi::driver::BufferClass;
    use tairix_abi::net::{SocketRequest, NETSTACK_SOCKET_ENDPOINT, SOCKET_MAX_REPLY};
    use tairix_abi::net_ipc::{
        encode_bind_driver_reply, BoundDriver, NetBondConfigMsg, NetInterfaceConfigMsg,
        NetstackFrame, NetstackRequest, IF_NAME_LEN, NETSTACK_ENDPOINT, NETSTACK_MAX_REPLY,
        NETSTACK_MAX_REQUEST,
    };
    use tairix_abi::notice::NoticeTopic;
    use tairix_abi::reply::encode_status_reply;
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{CapabilityId, Duration64, Errno, ORIGIN_WIRE_LEN};
    use tairix_caps::CapabilitySet;
    use tairix_log::{log, Event, EventId, Field, FieldValue, Level};
    use tairix_net::iface::RandomSource;
    use tairix_net::stack::{StackEvent, TxFrame};
    use tairix_netstack::{
        events, pump_retries, serve, sweep_due, BondChange, Caller, CryptoCookieSecret, Delivery,
        FrameBatch, FrameService, NetChannelClient, NetChannelTransport, Netstack, PumpError,
        ServedCall, ServiceHint, ServiceOutcome, SocketService, LOOPBACK_NAME,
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
    /// TLS), matching every other frame-ring consumer; the kernel still clears
    /// the shared region as it is freed regardless.
    const FRAME_CLASS: BufferClass = BufferClass::NonSensitive;

    /// The stack side of one bound NIC driver's `netchan-v1` device channel:
    /// the managed interface alias, the notify port the driver rings on
    /// receive (drained on each wake), and the channel client that owns the
    /// stack's mapping of the shared frame region.
    struct Channel {
        /// The managed interface's admin-chosen alias.
        iface: [u8; IF_NAME_LEN],
        /// The hardware-tree node the driver published the channel as.
        node: u32,
        /// The stack-owned notify mailbox the driver `ipc_send`s a wake to.
        notify: u64,
        /// Where the stack's mapping of the frame region begins.
        base: u64,
        /// The channel client (owns the `'static` frame-region mapping and
        /// the `ipc_call` doorbell transport).
        client: NetChannelClient<'static, RtNetChannelTransport>,
        /// The channel has stopped serving since its loss was recorded.
        lost: bool,
        /// What a wake told a pump that was refused before acting on it, so
        /// the next pump of the channel acts on it still.
        owed: ServiceHint,
        /// When a pump the driver turned away is tried again, in nanoseconds
        /// since boot.
        retry_at: Option<u64>,
        /// Frames handed to the channel that its transmit ring has had no
        /// room for yet, queued ahead of its next doorbell.
        carried: Vec<TxFrame>,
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

    /// One interface's randomness: a generator forked from the service's, so
    /// what it draws is unpredictable to off-path observers and no
    /// interface's stream tells another's.
    #[derive(Debug)]
    struct InterfaceRandom(FastRng);

    impl RandomSource for InterfaceRandom {
        fn fill_random(&mut self, out: &mut [u8]) {
            self.0.fill_bytes(out);
        }
    }

    /// The monotonic clock as the engine's `now`.
    fn now() -> Duration64 {
        Duration64::from_nanos(tairix_rt::clock_get())
    }

    /// When the loop next owes a sweep, in nanoseconds since boot: an
    /// engine's or a connected stream's next deadline, or the retry of a pump
    /// a driver turned away.
    fn next_due(
        stack: &Netstack,
        sockets: &SocketService,
        channels: &[Option<Channel>],
    ) -> Option<u64> {
        sweep_due(
            [stack.next_deadline(), sockets.stream_next_deadline()],
            channels
                .iter()
                .flatten()
                .filter_map(|channel| channel.retry_at),
        )
    }

    /// How long the loop may park: not at all while this host's own frames
    /// wait on the loopback interface, at most the kernel-memory retry while a
    /// `starved` post waits to be retried, else until it is `due` or the next
    /// liveness renewal, whichever comes first. With neither it parks
    /// indefinitely ([`tairix_abi::NO_TIMEOUT_NS`]).
    fn park_timeout(
        due: Option<u64>,
        loopback_pending: bool,
        watchdog: &Watchdog,
        starved: bool,
    ) -> u64 {
        if loopback_pending {
            return 0;
        }
        let now = now().saturating_total_nanos();
        // The liveness renewal is a deadline like any other, so an idle stack
        // proves it is alive without a second timer and without polling.
        let renewal = watchdog.timeout_ns(now);
        let timeout = due.map_or(renewal, |due| due.saturating_sub(now).max(1).min(renewal));
        if starved {
            timeout.min(tairix_abi::ipc::IPC_MEMORY_RETRY_NS)
        } else {
            timeout
        }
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
    /// draws its randomness through a factory forked from `rng`.
    fn make_stack(rng: &mut FastRng, hash_key: tairix_hash::HashSeed) -> Result<Netstack, Errno> {
        let mut temp_parent = rng.fork();
        let random_factory = Box::new(move || {
            Box::new(InterfaceRandom(temp_parent.fork())) as Box<dyn RandomSource>
        });
        let memory_bytes = tairix_rt::boot_facts().map_or(0, |facts| facts.memory_bytes);
        let mut stack = Netstack::new(random_factory, dhcp_rng_factory(rng.fork()), hash_key)
            .sized_for(memory_bytes);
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
        // channel was let go is the next bind's.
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
            let starved = settle(
                &mut stack,
                &mut sockets,
                &mut channels,
                &secret,
                set,
                &mut rooms,
                &mut state_notice,
            );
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
            let due = next_due(&stack, &sockets, &channels);
            let timeout = park_timeout(due, loopback_pending, &watchdog, starved);
            let token = match tairix_rt::waitset_wait(set, timeout) {
                Ok(token) => token,
                // A dead wait set would degrade the loop into a busy poll.
                Err(errno) => return unavailable("the serve wait set failed", Some(errno)),
            };
            match token {
                // A lapsed wait sweeps below; owed link and stream events go
                // out at the top of the loop.
                None | Some(PORT_ROOM_TOKEN) => {}
                Some(ENDPOINT_TOKEN) => {
                    let change = serve_admin(
                        &mut stack,
                        &sockets,
                        &mut channels,
                        pid,
                        set,
                        &mut request,
                        &mut reply,
                    );
                    apply_bond_change(
                        &mut stack,
                        &mut sockets,
                        &mut channels,
                        &secret,
                        change,
                        PATH_CHANGED_ON_LINK_REPORT,
                        now(),
                    );
                    // A change can queue output the wire is owed now: a new
                    // address's DAD probe and report, a bond's re-announcement.
                    pump_all(&mut stack, &mut sockets, &mut channels, &secret, now());
                }
                Some(SOCKET_TOKEN) => serve_socket(
                    &mut stack,
                    &mut sockets,
                    &mut channels,
                    &secret,
                    &mut rng,
                    &mut socket_request,
                    &mut socket_reply,
                ),
                Some(PEER_EXIT_TOKEN) => {
                    reclaim_exited(&mut stack, &mut sockets, &mut channels, &secret);
                }
                Some(other) => {
                    serve_notify(&mut stack, &mut sockets, &mut channels, &secret, other);
                }
            }
            // A wait-set that never goes quiet never lapses, so a sweep that
            // fell due sweeps whatever woke the loop.
            let lapsed = due.is_some_and(|due| due <= now().saturating_total_nanos());
            if (token.is_none() && !loopback_pending) || lapsed {
                pump_all(&mut stack, &mut sockets, &mut channels, &secret, now());
            }
        }
    }

    /// Everything owed before the loop parks — this host's own frames, the
    /// links the last event moved told to the sockets riding them, the stream
    /// events, room wakes, losses and the state notice — answering whether a
    /// post found the kernel short of memory, which only a timed retry
    /// recovers.
    fn settle(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        set: u64,
        rooms: &mut Vec<u64>,
        notice: &mut ChangeNotice,
    ) -> bool {
        pump_loopback(stack, sockets, channels, secret);
        let mut owed = publish_links(stack, sockets);
        owed.extend(deliver_streams(stack, sockets, channels, secret));
        let starved = sockets.take_starved();
        if starved {
            // A port armed for room now could fire at once, for a post the
            // kernel would refuse again.
            owed.clear();
        }
        arm_rooms(set, rooms, &owed);
        report_lost(sockets);
        publish_state(stack, notice);
        starved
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
        let pumped = pump_channel(stack, sockets, channel, secret, hint);
        carry_out(stack, sockets, channels, secret, pumped);
    }

    /// Act on what a bond mutation did: audit its transitions, route what its
    /// stack reported, and transmit what it sends. Callable only where the
    /// whole `channels` table is in hand, because those frames egress the
    /// newly-selected member — not necessarily the channel that reported.
    fn apply_bond_change(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        change: BondChange,
        path_changed: &'static str,
        now: Duration64,
    ) {
        audit_bond_change(&change, path_changed);
        let mut tx = change.announcements;
        let events = change.events.iter().map(|(iface, event)| (*iface, event));
        dispatch_all(stack, sockets, secret, events, now, &mut tx);
        transmit_batch(stack, sockets, channels, secret, tx);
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

    /// Serve one waiting admin request on [`NETSTACK_ENDPOINT`], answering
    /// what it did to a bond for the loop to act on.
    ///
    /// `BindDriver` and `UnbindDriver` are intercepted here rather than in
    /// the pure [`serve`] dispatcher: a NIC channel's shared memory, notify
    /// port and IPC are beyond the engine. Each is capability-checked
    /// (`CAP_NET_ADMIN`) against the caller's attested origin **before any
    /// state is touched**, exactly as [`serve`] gates every other admin op;
    /// every other request goes to [`serve`] unchanged.
    // The service loop's state is passed as disjoint borrows, so a bind can
    // take the channel table while `serve` takes the stack; a context struct
    // would hold them all under one borrow.
    #[allow(clippy::too_many_arguments)]
    fn serve_admin(
        stack: &mut Netstack,
        sockets: &SocketService,
        channels: &mut Vec<Option<Channel>>,
        pid: u64,
        set: u64,
        request: &mut [u8],
        reply: &mut [u8],
    ) -> BondChange {
        let mut change = BondChange::default();
        // A call withdrawn since the wake, or a recv error (e.g. an oversize
        // request left queued), must not kill the server; drop it and continue.
        let Ok(Some(tairix_rt::ServedCall {
            ticket,
            len: request_len,
        })) = tairix_rt::call_recv_ready(NETSTACK_ENDPOINT, request)
        else {
            return change;
        };
        let Some(caller) = attest(NETSTACK_ENDPOINT, ticket) else {
            return change;
        };
        let request = &request[..request_len];
        // Each framed message is decoded once, as what its magic says it is,
        // so a malformed one is refused with its own reason.
        let configured = match NetstackFrame::of(request) {
            Ok(NetstackFrame::InterfaceConfig) => Some(
                NetInterfaceConfigMsg::from_bytes(request)
                    .inspect_err(|_| audit_malformed())
                    .and_then(|msg| serve_interface_config(stack, channels, &caller, &msg)),
            ),
            Ok(NetstackFrame::BondConfig) => Some(
                NetBondConfigMsg::from_bytes(request)
                    .inspect_err(|_| audit_malformed())
                    .and_then(|msg| serve_bond_config(stack, &caller, &msg)),
            ),
            Ok(NetstackFrame::Request) | Err(_) => None,
        };
        if let Some(result) = configured {
            let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &encode_status_reply(result));
            return change;
        }
        match NetstackRequest::from_bytes(request) {
            Ok(NetstackRequest::BindDriver {
                endpoint_id,
                iface,
                node_location,
                channel,
            }) => {
                let result = serve_bind_driver(
                    stack,
                    channels,
                    &caller,
                    pid,
                    set,
                    endpoint_id,
                    iface,
                    node_location,
                    channel,
                    &mut change,
                );
                let reply = encode_bind_driver_reply(result);
                let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &reply);
            }
            Ok(NetstackRequest::UnbindDriver { channel }) => {
                let result =
                    serve_unbind_driver(stack, channels, &caller, set, channel, &mut change);
                let _ =
                    tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &encode_status_reply(result));
            }
            _ => match serve(stack, sockets, &caller, &LogSink, request, reply, now()) {
                Ok(len) => {
                    let _ = tairix_rt::call_reply(NETSTACK_ENDPOINT, ticket, &reply[..len]);
                }
                Err(err) => reply_error(NETSTACK_ENDPOINT, ticket, err),
            },
        }
        change
    }

    /// Record a framed admin message that would not decode.
    fn audit_malformed() {
        audit(
            events::REQUEST_MALFORMED,
            Level::Warn,
            "netstack request rejected: frame decode failed",
        );
    }

    /// Capability-check and carry out a `BindDriver`: gate on
    /// `CAP_NET_ADMIN` against the caller's attested origin (fail closed,
    /// audited), then provision the channel. Nothing is bound on a refusal.
    // The bind carries the whole channel context (stack, channel table,
    // caller, ids, endpoint, alias, hardware location, node, outcome) as flat
    // arguments; a struct would only obscure the one call site.
    #[allow(clippy::too_many_arguments)]
    fn serve_bind_driver(
        stack: &mut Netstack,
        channels: &mut Vec<Option<Channel>>,
        caller: &Caller,
        pid: u64,
        set: u64,
        endpoint_id: u64,
        iface: [u8; IF_NAME_LEN],
        node_location: u64,
        channel: u32,
        change: &mut BondChange,
    ) -> Result<BoundDriver, Errno> {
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
            pid,
            set,
            endpoint_id,
            iface,
            node_location,
            channel,
            now(),
            change,
        ) {
            Ok(bound) => {
                audit(
                    events::DRIVER_BOUND,
                    Level::Info,
                    "netstack: NIC driver device channel bound to interface",
                );
                Ok(bound)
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

    /// Capability-check and carry out an `UnbindDriver`: gate on
    /// `CAP_NET_ADMIN` against the caller's attested origin (fail closed,
    /// audited), then let the channel go.
    fn serve_unbind_driver(
        stack: &mut Netstack,
        channels: &mut [Option<Channel>],
        caller: &Caller,
        set: u64,
        channel: u32,
        change: &mut BondChange,
    ) -> Result<(), Errno> {
        if !caller.capabilities().holds(CapabilityId::NET_ADMIN) {
            audit(
                events::DRIVER_BIND_DENIED,
                Level::Warn,
                "netstack unbind driver denied: caller lacks CAP_NET_ADMIN",
            );
            return Err(Errno::PermissionDenied);
        }
        unbind_driver(stack, channels, set, channel, now(), change)?;
        audit(
            events::CHANNEL_LOST,
            Level::Warn,
            "netstack: a NIC's device left; its interface's link is down until it returns",
        );
        Ok(())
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
        audit_total(
            events::DELIVERIES_LOST,
            Level::Warn,
            "netstack: deliveries client ports refused were given up on",
            total,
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

    /// Emit an audit record carrying the running `total` of what it counts.
    fn audit_total(id: EventId, level: Level, message: &'static str, total: u64) {
        log(
            &LogSink,
            &Event {
                level,
                id,
                message,
                fields: &[Field {
                    key: "total",
                    value: FieldValue::UnsignedInt(total),
                }],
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

    /// Bind a NIC driver process's device channel, published as the node
    /// `channel`. A device the stack has served — recognised by its own
    /// hardware address at the hardware location its interface was built
    /// at, whatever that interface is now called — returns to it once the
    /// device manager has let its old channel go; any other becomes the new
    /// interface `iface`. A channel never displaces one still served: a
    /// second driver claiming a served device's address is refused. The
    /// channel already bound is answered as before. Answers what was bound;
    /// what the bind did to a bond is folded into `change` for the caller to
    /// act on.
    ///
    /// # Errors
    ///
    /// [`Errno::AlreadyExists`] for a returning device whose interface a
    /// channel still serves, one of another shape, or `iface` naming another
    /// device's interface; otherwise what provisioning or the table refused.
    /// Nothing is changed on a refusal.
    // Each argument is an independent provisioning input (stack, channel
    // table, ids, endpoint, alias, hardware location, node, clock, outcome);
    // bundling them would only obscure the single call site.
    #[allow(clippy::too_many_arguments)]
    fn bind_driver(
        stack: &mut Netstack,
        channels: &mut Vec<Option<Channel>>,
        pid: u64,
        set: u64,
        endpoint_id: u64,
        iface: [u8; IF_NAME_LEN],
        node_location: u64,
        channel: u32,
        now: Duration64,
        change: &mut BondChange,
    ) -> Result<BoundDriver, Errno> {
        if let Some(bound) = channels
            .iter()
            .flatten()
            .find(|bound| bound.node == channel)
        {
            let serving = stack.interface(bound.iface).ok_or(Errno::NotFound)?;
            return Ok(BoundDriver {
                mac: *serving.facts().permanent.as_octets(),
                iface: bound.iface,
            });
        }
        let index = free_slot(channels)?;
        let (mut provisioned, facts) =
            provision_channel(pid, set, index, endpoint_id, iface, channel)?;
        let served =
            |name: &[u8; IF_NAME_LEN]| channels.iter().flatten().any(|bound| bound.iface == *name);
        match stack.adopt_channel(iface, facts, node_location, served, now) {
            Ok(adopted) => {
                change.merge(adopted.change);
                provisioned.iface = adopted.name;
                let bound = BoundDriver {
                    mac: *facts.permanent.as_octets(),
                    iface: adopted.name,
                };
                channels[index] = Some(provisioned);
                if adopted.returned {
                    audit(
                        events::CHANNEL_REPLACED,
                        Level::Info,
                        "netstack: a returning NIC driver's channel took up its interface again",
                    );
                }
                Ok(bound)
            }
            Err(err) => {
                release_channel(set, index, provisioned);
                Err(err)
            }
        }
    }

    /// Let the channel published as `channel` go, its device gone, and take
    /// its interface's link down, folding what that did to a bond into
    /// `change`. The interface stays, for its device to return to.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when no channel was published as `channel`.
    fn unbind_driver(
        stack: &mut Netstack,
        channels: &mut [Option<Channel>],
        set: u64,
        channel: u32,
        now: Duration64,
        change: &mut BondChange,
    ) -> Result<(), Errno> {
        let index = channels
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|bound| bound.node == channel))
            .ok_or(Errno::NotFound)?;
        let released = channels[index].take().ok_or(Errno::NotFound)?;
        let iface = released.iface;
        release_channel(set, index, released);
        change.merge(stack.on_link_change(iface, LinkState::Down, now));
        Ok(())
    }

    /// A free channel slot, the table grown by one when there is none.
    fn free_slot(channels: &mut Vec<Option<Channel>>) -> Result<usize, Errno> {
        if let Some(index) = channels.iter().position(Option::is_none) {
            return Ok(index);
        }
        channels.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        channels.push(None);
        Ok(channels.len() - 1)
    }

    /// The wait-set token of channel slot `index`.
    fn token_of(index: usize) -> u64 {
        CHANNEL_TOKEN_BASE + index as u64
    }

    /// Let `channel`, in slot `index`, go: out of the wait set, its notify
    /// port unbound, the driver told to detach, its region unmapped.
    fn release_channel(set: u64, index: usize, channel: Channel) {
        let _ = tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Del,
            WaitSourceKind::Port,
            channel.notify,
            token_of(index),
        );
        let _ = tairix_rt::port_unbind(channel.notify);
        let base = channel.base;
        // A driver that ended answers nothing; one still running is told.
        let _ = channel.client.detach();
        let _ = tairix_rt::shm_unmap(base);
    }

    /// Provision the device channel of the driver serving `endpoint_id` into
    /// slot `index`, for the interface `iface`: read its facts, size and map
    /// the shared frame region, grant it, bind and admit the notify port,
    /// attach, read the facts again, and join the wait set. Every resource
    /// acquired is released on any later failure, so a refused provision
    /// leaves nothing behind.
    ///
    /// The driver is the channel *server* (it owns the device); the stack is
    /// the *client* that owns the frame region — so any NIC driver serves any
    /// stack build.
    fn provision_channel(
        pid: u64,
        set: u64,
        index: usize,
        endpoint_id: u64,
        iface: [u8; IF_NAME_LEN],
        node: u32,
    ) -> Result<(Channel, DeviceFacts), Errno> {
        // Every slot past the notify id's own field is refused, never aliased.
        let notify = notify_endpoint_for(pid, index as u64).ok_or(Errno::LimitExceeded)?;
        // Learn the device before sizing anything: the facts fix the ring
        // geometry both sides bind over.
        let mut transport = RtNetChannelTransport {
            endpoint: endpoint_id,
        };
        let facts = NetChannelClient::query_facts(&mut transport)?;
        facts.validate()?;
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
        // `&'static mut [u8]` over exactly `region_len` bytes is sound. It is
        // unmapped only once nothing refers to it: on a failure path below,
        // where the slice was never handed on or its holder was consumed, or
        // by `release_channel` after the client holding it is consumed. The
        // driver maps the same frames through its own grant and never
        // touches ring bytes across a `Service` doorbell.
        let region: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(base_addr as *mut u8, region_len) };

        let granted = tairix_rt::shm_grant(region_id, endpoint_id, tairix_abi::ShareTerms::Open);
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
            let _ = tairix_rt::port_unbind(notify);
            let _ = tairix_rt::shm_unmap(base);
            return Err(err);
        }

        // Attach hands the region and notify port to the driver; on refusal
        // the mapping is released (the driver never saw a usable channel).
        let mut client =
            match NetChannelClient::attach(transport, region, geometry, FRAME_CLASS, grant, notify)
            {
                Ok(client) => client,
                Err(err) => {
                    let _ = tairix_rt::port_unbind(notify);
                    let _ = tairix_rt::shm_unmap(base);
                    return Err(err);
                }
            };
        // The driver reports changes from the link it found at attach, so the
        // interface starts from facts read no earlier than that.
        let facts = match client.facts() {
            Ok(fresh) if fresh.validate().is_ok() && fresh.same_device(&facts) => fresh,
            _ => {
                let _ = client.detach();
                let _ = tairix_rt::port_unbind(notify);
                let _ = tairix_rt::shm_unmap(base);
                return Err(Errno::DeviceFault);
            }
        };

        if tairix_rt::waitset_ctl(
            set,
            WaitSetOp::Add,
            WaitSourceKind::Port,
            notify,
            token_of(index),
        ) != 0
        {
            let _ = client.detach();
            let _ = tairix_rt::port_unbind(notify);
            let _ = tairix_rt::shm_unmap(base);
            return Err(Errno::DeviceFault);
        }

        Ok((
            Channel {
                iface,
                node,
                notify,
                base,
                client,
                lost: false,
                owed: ServiceHint::default(),
                retry_at: None,
                carried: Vec::new(),
            },
            facts,
        ))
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

    /// Rounds of frames [`carry_out`] pumps out for the link changes it
    /// applies, so a driver reporting a new link on every doorbell cannot pin
    /// the loop. The changes themselves are all applied.
    const CARRY_ROUNDS: usize = 8;

    /// Stage each interface's outbound frame batch onto its channel's TX
    /// ring and pump it, so the driver doorbell transmits it, then carry out
    /// what those pumps found.
    fn transmit_batch(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        batch: FrameBatch,
    ) {
        carry_out(stack, sockets, channels, secret, Pumped::sending(batch));
    }

    /// Carry out what pumps left for a caller holding the whole channels
    /// table: apply each link change, which can move a bond's path, then hand
    /// each frame batch to the channel its tag names and pump it, round by
    /// round while those pumps leave more. Every link change is applied;
    /// frames left after the last round are dropped, as a full ring drops
    /// them, for the engines to send again. The loopback interface's batch
    /// waits for its next pass at the top of the loop; one for an interface
    /// with no channel serving is dropped — its link is gone.
    fn carry_out(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channels: &mut [Option<Channel>],
        secret: &CryptoCookieSecret,
        mut owed: Pumped,
    ) {
        let mut batches = stack.batch();
        for round in 0..=CARRY_ROUNDS {
            for (iface, link) in core::mem::take(&mut owed.links) {
                let at = now();
                let change = stack.on_link_change(iface, link, at);
                audit_bond_change(&change, PATH_CHANGED_ON_LINK_REPORT);
                stack.merge_batch(&mut owed.elsewhere, change.announcements);
                let events = change.events.iter().map(|(iface, event)| (*iface, event));
                dispatch_all(stack, sockets, secret, events, at, &mut owed.elsewhere);
            }
            if round == CARRY_ROUNDS || owed.elsewhere.is_empty() {
                stack.recycle_batch(core::mem::take(&mut owed.elsewhere));
                stack.recycle_batch(batches);
                return;
            }
            core::mem::swap(&mut batches, &mut owed.elsewhere);
            // A channel is pumped once with everything it was handed, so it
            // rings once for all of it, and again only as its ring fills.
            for channel in channels
                .iter_mut()
                .flatten()
                .filter(|channel| !channel.lost)
            {
                for (tag, frames) in &mut batches {
                    if *tag != LOOPBACK_NAME && stack.channel_for(*tag) == Some(channel.iface) {
                        channel.carried.append(frames);
                    }
                }
                if !channel.carried.is_empty() {
                    let pumped =
                        pump_channel(stack, sockets, channel, secret, ServiceHint::default());
                    owed.absorb(stack, pumped);
                }
            }
            for (tag, frames) in &mut batches {
                if *tag == LOOPBACK_NAME {
                    stack.queue_loopback(frames);
                }
            }
            stack.clear_batch(&mut batches);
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

    /// What pumps leave for a caller holding the whole channels table.
    #[derive(Default)]
    struct Pumped {
        /// Link changes: a bond member's its driver reported, or the link
        /// going down under a channel that stopped serving. Applying one can
        /// send a failover announcement out another member's channel.
        links: Vec<([u8; IF_NAME_LEN], LinkState)>,
        /// Frames that leave by another channel than the one pumped.
        elsewhere: FrameBatch,
    }

    impl Pumped {
        /// Owing only `frames`.
        fn sending(frames: FrameBatch) -> Self {
            Self {
                links: Vec::new(),
                elsewhere: frames,
            }
        }

        /// Owe what `other` owes as well.
        fn absorb(&mut self, stack: &mut Netstack, other: Self) {
            self.links.extend(other.links);
            stack.merge_batch(&mut self.elsewhere, other.elsewhere);
        }
    }

    /// Pump one channel-backed interface to quiescence: transmit staged
    /// frames, doorbell the driver, harvest received frames, and route each
    /// engine event to the socket layer — a datagram to its bound socket, a
    /// TCP segment to its connection (whose response frames are re-queued
    /// onto this channel, or left for [`carry_out`] when they leave by
    /// another). What a pump gathered is routed however it ended. Frames
    /// handed to the channel go into its ring as it makes room, ahead of each
    /// doorbell. A momentary refusal ([`pump_retries`]) leaves the interface
    /// in place for the next wake; any other error takes its link down until
    /// the channel answers again, when the link is learned afresh.
    fn pump_channel(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channel: &mut Channel,
        secret: &CryptoCookieSecret,
        hint: ServiceHint,
    ) -> Pumped {
        let mut pumped = Pumped::default();
        // The hint describes the wake, so it applies to the first round
        // only: a later round has already released any masked source and
        // observed the link the first doorbell reported.
        let hint = channel.owed.join(hint);
        let mut hint = if channel.lost {
            hint.after_loss()
        } else {
            hint
        };
        let mut at = now();
        for _ in 0..PUMP_ROUNDS {
            if !channel.carried.is_empty() {
                let _ = stack.queue_tx(channel.iface, &mut channel.client, &mut channel.carried);
            }
            let (outcome, failed) =
                match stack.service_interface(channel.iface, &mut channel.client, at, hint) {
                    Ok(outcome) => (outcome, None),
                    Err(PumpError { errno, outcome }) => (outcome, Some(errno)),
                };
            // Read once the round holds its frames, so no frame is stamped
            // before it arrived.
            at = now();
            let saw_event = route(stack, sockets, channel, secret, &mut pumped, outcome, at);
            match failed {
                None => {
                    channel.lost = false;
                    channel.owed = ServiceHint::default();
                    channel.retry_at = None;
                }
                Some(err) if pump_retries(err) => {
                    channel.owed = hint.after_refusal();
                    channel.retry_at = Some(
                        at.saturating_total_nanos()
                            .saturating_add(tairix_abi::ipc::IPC_MEMORY_RETRY_NS),
                    );
                    settle_carried(stack, channel);
                    return pumped;
                }
                // The driver ended, the instance answering is not the one
                // attached, or the device failed: no link is up behind it.
                Some(err) => {
                    channel.owed = ServiceHint::default();
                    channel.retry_at = None;
                    if !channel.lost {
                        channel.lost = true;
                        audit_errno(
                            events::CHANNEL_LOST,
                            Level::Warn,
                            "netstack: a NIC driver's channel stopped serving; its link is down",
                            err,
                        );
                    }
                    pumped.links.push((channel.iface, LinkState::Down));
                    stack.drop_tx(channel.iface, &mut channel.carried);
                    return pumped;
                }
            }
            hint = ServiceHint::default();
            if !saw_event && channel.carried.is_empty() {
                break;
            }
        }
        if !channel.carried.is_empty() {
            // Its rounds are spent with frames still waiting: the next
            // doorbell is owed at once, after whatever else is waiting.
            settle_carried(stack, channel);
            channel.owed = channel.owed.after_refusal();
            channel.retry_at = Some(at.saturating_total_nanos());
        }
        pumped
    }

    /// Queue what of the channel's carried frames its ring has room for, for
    /// the doorbell owed it, and drop the rest for the engines to send again.
    fn settle_carried(stack: &mut Netstack, channel: &mut Channel) {
        let _ = stack.queue_tx(channel.iface, &mut channel.client, &mut channel.carried);
        stack.drop_tx(channel.iface, &mut channel.carried);
    }

    /// Route what one pump round gathered: a bond member's link to its bond,
    /// a refused group set to the audit log, and each engine event to the
    /// socket layer, carrying the frames connections answer with for this
    /// channel or leaving them for [`carry_out`]. Answers whether the round
    /// gave the next anything to do.
    fn route(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        channel: &mut Channel,
        secret: &CryptoCookieSecret,
        pumped: &mut Pumped,
        outcome: ServiceOutcome,
        at: Duration64,
    ) -> bool {
        if let Some(link) = outcome.member_link {
            pumped
                .links
                .extend(link.states().iter().map(|&state| (channel.iface, state)));
        }
        if outcome.multicast_refused.is_some() {
            audit(
                events::MULTICAST_FILTER_REFUSED,
                Level::Warn,
                "netstack: NIC refused the multicast group set; those groups are not delivered",
            );
        }
        let saw_event = !outcome.events.is_empty();
        let mut answered = dispatch(stack, sockets, secret, &outcome, at);
        for (name, frames) in &mut answered {
            if frames.is_empty() {
                continue;
            }
            match stack.channel_for(*name) {
                Some(target) if target == channel.iface => channel.carried.append(frames),
                // Left where it is, to leave by its own channel.
                Some(_) => {}
                None => stack.drop_tx(*name, frames),
            }
        }
        stack.merge_batch(&mut pumped.elsewhere, answered);
        stack.reclaim_events(outcome.interface, outcome.events);
        saw_event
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
        let mut tx = stack.batch();
        let events = outcome
            .events
            .iter()
            .map(|event| (outcome.interface, event));
        dispatch_all(stack, sockets, secret, events, at, &mut tx);
        tx
    }

    /// Route each event the stack of the interface it names reported, adding
    /// what connections answered with to `tx`; the connections whose address
    /// the batch withdrew are ended once, however many it withdrew.
    fn dispatch_all<'e>(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        secret: &CryptoCookieSecret,
        events: impl IntoIterator<Item = ([u8; IF_NAME_LEN], &'e StackEvent)>,
        at: Duration64,
        tx: &mut FrameBatch,
    ) {
        let mut withdrawn = false;
        for (interface, event) in events {
            withdrawn |= dispatch_event(stack, sockets, secret, interface, event, at, tx);
        }
        if withdrawn {
            let aborted = sockets.abort_unheld(stack, at);
            stack.merge_batch(tx, aborted.tx);
        }
    }

    /// Route one event `interface`'s stack reported, adding what a
    /// connection answered with to `tx`, answering whether it withdrew an
    /// address.
    fn dispatch_event(
        stack: &mut Netstack,
        sockets: &mut SocketService,
        secret: &CryptoCookieSecret,
        interface: [u8; IF_NAME_LEN],
        event: &StackEvent,
        at: Duration64,
        tx: &mut FrameBatch,
    ) -> bool {
        if stack.forged(interface, event) {
            return false;
        }
        match event {
            StackEvent::EchoRequestServed { .. } => {
                if let Some(total) = stack.echo_served() {
                    audit_total(
                        events::INBOUND_ECHO_SERVED,
                        Level::Info,
                        "netstack: inbound echo request served (reply queued)",
                        total,
                    );
                }
            }
            StackEvent::DhcpLeaseAcquired { .. } => audit(
                events::DHCP_LEASE_ACQUIRED,
                Level::Info,
                "netstack: DHCPv4 lease acquired (address applied)",
            ),
            StackEvent::DhcpLeaseLost => {
                audit(
                    events::DHCP_LEASE_LOST,
                    Level::Info,
                    "netstack: DHCPv4 lease lost (address withdrawn)",
                );
                return true;
            }
            StackEvent::Dhcp6LeaseAcquired { .. } => audit(
                events::DHCP6_LEASE_ACQUIRED,
                Level::Info,
                "netstack: DHCPv6 lease acquired (address applied)",
            ),
            StackEvent::Dhcp6LeaseLost => {
                audit(
                    events::DHCP6_LEASE_LOST,
                    Level::Info,
                    "netstack: DHCPv6 lease lost (address withdrawn)",
                );
                return true;
            }
            StackEvent::AddressInvalidated { .. } => return true,
            StackEvent::UdpDatagram { .. }
            | StackEvent::EchoReply { .. }
            | StackEvent::EchoError { .. } => {
                let deliveries = sockets.deliver(event, interface, at);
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
                    interface,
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
                stack.merge_batch(tx, io.tx);
            }
            _ => {}
        }
        false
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
            stack.reclaim_events(outcome.interface, outcome.events);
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
        apply_bond_change(
            stack,
            sockets,
            channels,
            secret,
            change,
            PATH_CHANGED_ON_MONITOR_SWEEP,
            now,
        );
        // A channel that stopped serving holds its link down, whatever became
        // of the change the pump that lost it reported.
        let lost = channels
            .iter()
            .flatten()
            .filter(|channel| {
                channel.lost
                    && stack
                        .interface(channel.iface)
                        .is_some_and(|iface| iface.facts().link == LinkState::Up)
            })
            .map(|channel| (channel.iface, LinkState::Down))
            .collect();
        carry_out(
            stack,
            sockets,
            channels,
            secret,
            Pumped {
                links: lost,
                elsewhere: FrameBatch::new(),
            },
        );
        // Pump each channel, carrying out what the pumps leave once this borrow
        // of `channels` ends. A channel that stopped serving is left until
        // its driver rings its notify or a new channel replaces it: calling a
        // dead endpoint every sweep learns nothing.
        let mut owed = Pumped::default();
        for channel in channels
            .iter_mut()
            .flatten()
            .filter(|channel| !channel.lost)
        {
            // A timer- or admin-driven pump was not woken by a notify, so
            // it knows nothing the driver has not already reported.
            let pumped = pump_channel(stack, sockets, channel, secret, ServiceHint::default());
            owed.absorb(stack, pumped);
        }
        carry_out(stack, sockets, channels, secret, owed);
        // No pump speaks for an engine whose link is down, yet its lifetimes
        // and leases still run out.
        let mut tx = stack.batch();
        let unlinked = stack.advance_unlinked(now);
        let events = unlinked.iter().map(|(iface, event)| (*iface, event));
        dispatch_all(stack, sockets, secret, events, now, &mut tx);
        transmit_batch(stack, sockets, channels, secret, tx);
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
                    hint.doorbell |= notify.back_pressure;
                    hint.filtered = Some(notify.filtered);
                }
                Err(_) => hint.doorbell = true,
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
