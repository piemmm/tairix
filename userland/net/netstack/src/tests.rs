//! Engine-level end-to-end tests over a loopback fake, plus the
//! audited capability-refusal matrix of the request dispatcher.

use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_mix::SplitMix64;

use super::iface::{pump_retries, sweep_due, MemberLink, ServiceHint};
use tairix_abi::driver::net::{
    AttachedTo, Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, Net,
    NetOffloads, ETHERNET_FRAME_LEN,
};
use tairix_abi::driver::net_channel::RxFilterPolicy;
use tairix_abi::driver::net_ring::{
    aligned_region, FrameRings, RingGeometry, ServiceReport, REGION_ALIGN_PADDING,
};
use tairix_abi::driver::shared::SharedBytes;
use tairix_abi::driver::BufferClass;
use tairix_abi::net::{
    decode_accept_reply, decode_bind_reply, decode_send_reply, decode_socket_reply,
    decode_watch_reply, EchoOutcome, ShutdownHow, SocketAddr, SocketId, SocketRequest,
    SocketStreamEvent, SocketType, WatchedEndpoint, SOCKET_MAX_DATAGRAM,
};
use tairix_abi::net_ipc::{
    DiscoveryPosture, NetAddrFamily, NetAddrState, NetBondConfigMsg, NetBondMemberRecord,
    NetBondMode, NetDnsServers, NetIfKind, NetInterfaceConfigMsg, NetInterfaceCountersRecord,
    NetInterfaceFactsRecord, NetInterfaceRatesRecord, NetInterfaceStateRecord, NetIpv4Config,
    NetIpv6Config, NetNeighborRecord, NetNeighborState, NetRouteOrigin, NetRouteRecord,
    NetServerAddr, NetSockProto, NetSockState, NetSocketRecord, NetstackRequest, NetworkSettings,
    IF_NAME_LEN, MAX_CONNECTION_BUFFER_BYTES, MIN_CONNECTION_BUFFER_BYTES, NETSTACK_LIST_LIMIT_MAX,
    NETSTACK_MAX_REPLY, NET_BOND_MAX_MEMBERS,
};
use tairix_abi::reply::{decode_page_reply, decode_status_reply};
use tairix_abi::{
    CapabilityId, CapabilitySummary, DriverError, Duration64, Errno, Origin, ProcId, TrustDomain,
};
use tairix_fuzzseed::meter::metered;
use tairix_log::{Event, EventId, FieldValue, Level, Sink};
use tairix_net::addr::{IpAddr, Ipv4Addr, Ipv6Addr};
use tairix_net::icmp::IcmpErrorKind;
use tairix_net::iface::eui64_interface_id;
use tairix_net::stack::{EchoProbe, Stack, StackConfig, StackEvent, StackOutput, TxFrame};

use crate::channel::{FrameService, LocalFrameService};
use crate::socket::{Delivery, Post, SocketService, PER_SOCKET_OVERHEAD};
use crate::{serve, Caller, Netstack, ServedCall};

const MAC_A: MacAddress = MacAddress([0x02, 0xAA, 0, 0, 0, 0x01]);
const MAC_B: MacAddress = MacAddress([0x02, 0xBB, 0, 0, 0, 0x02]);
const IID_A: [u8; 8] = eui64_interface_id(MAC_A.0);
const IID_B: [u8; 8] = eui64_interface_id(MAC_B.0);
const V4_A: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const V4_B: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

fn t(secs: i64) -> Duration64 {
    Duration64::from_secs(secs)
}

/// The attachment a device [`facts`] describes is on, which the fakes move
/// frames for.
const ATTACHED: u32 = 0;

fn facts(mac: MacAddress) -> DeviceFacts {
    DeviceFacts {
        mac,
        medium: LinkMedium::Ethernet,
        permanent: mac,
        attachment: Attachment {
            generation: ATTACHED,
            to: AttachedTo {
                network: 0,
                roam: false,
            },
        },
        mtu: 1500,
        link: LinkState::Up,
        offloads: NetOffloads::empty(),
        rx_queues: 1,
        max_tx_frame: tairix_abi::driver::net::ETHERNET_FRAME_LEN,
        multicast_filter: McastFilter::Unfiltered,
    }
}

fn name(text: &str) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

/// A deterministic RFC 8981 temporary-address randomness source for the
/// tests (`SplitMix64`): distinct identifiers, reproducible run to run.
/// The service normally injects a CSPRNG-backed one; the engine consults
/// it only while `net.ipv6.privacy` is enabled.
#[derive(Debug)]
struct TestRandom(SplitMix64);

impl tairix_net::iface::RandomSource for TestRandom {
    fn fill_random(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let bytes = self.0.next_u64().to_le_bytes();
            let len = chunk.len();
            chunk.copy_from_slice(&bytes[..len]);
        }
    }
}

fn test_random_source() -> alloc::boxed::Box<dyn tairix_net::iface::RandomSource> {
    alloc::boxed::Box::new(TestRandom(SplitMix64::new(0x1234_5678)))
}

fn test_random_factory() -> crate::iface::RandomFactory {
    alloc::boxed::Box::new(|| test_random_source())
}

/// A fixed bond flow-hash key for the tests, so member selection is
/// reproducible run to run. The service normally injects the process's own
/// CSPRNG-drawn key.
fn test_flow_key() -> tairix_hash::HashSeed {
    tairix_hash::HashSeed::from_words(0xF10E_5EED_0000_0001, 0xF10E_5EED_0000_0002)
}

/// A SYN-cookie secret under a fixed key, so cookies are reproducible run to
/// run.
fn test_cookie_secret() -> crate::CryptoCookieSecret {
    crate::CryptoCookieSecret::keyed_by(|key| {
        key.fill(0x5A);
        Ok::<(), ()>(())
    })
    .expect("the source filled the key")
}

/// An empty socket table keyed for the tests, so index layout is
/// reproducible run to run.
fn socket_service() -> SocketService {
    SocketService::new(test_flow_key())
}

/// The stack-wide policy a deliverer pushes once it has resolved the
/// machine's RAM against `net.sockets.mem`, carrying the socket-memory
/// budget in bytes.
fn settings_with_budget(socket_budget_bytes: u64) -> NetworkSettings {
    NetworkSettings {
        socket_budget_bytes,
        ..NetworkSettings::default()
    }
}

/// A deterministic DHCPv4 client randomness factory for the tests: a
/// `SplitMix64` sequence per source, so transaction ids and backoff jitter
/// are distinct yet reproducible run to run. The service normally injects
/// a CSPRNG-backed one.
fn test_dhcp_rng_factory() -> crate::iface::DhcpRngFactory {
    alloc::boxed::Box::new(|| {
        let mut draws = SplitMix64::new(0xD1CE_5EED_0000_0001);
        alloc::boxed::Box::new(move || (draws.next_u64() >> 32) as u32)
            as alloc::boxed::Box<dyn FnMut() -> u32>
    })
}

/// Ring geometry ample for the control-plane exchanges the tests run.
const GEOMETRY: RingGeometry =
    match RingGeometry::new(16, 16, ETHERNET_FRAME_LEN, ETHERNET_FRAME_LEN, 1) {
        Ok(g) => g,
        Err(_) => panic!("valid test geometry"),
    };

/// Backing buffer for one frame region, over-allocated so an aligned
/// region of the geometry's length can be cut from it: the ring headers'
/// counters are atomics, and a plain `Vec<u8>` is only byte-aligned.
fn rings_region() -> Vec<u8> {
    vec![0u8; GEOMETRY.region_len() + REGION_ALIGN_PADDING]
}

/// The aligned, exact-length frame region inside `buffer`.
fn region_of(buffer: &mut [u8]) -> &mut [u8] {
    aligned_region(buffer, GEOMETRY.region_len()).expect("aligned frame region")
}

/// Wrap a loopback [`PeerNet`] as the in-process [`LocalFrameService`] the
/// pump drives.
fn local_service(net: PeerNet, region: &mut [u8]) -> LocalFrameService<'_, PeerNet> {
    local_service_generic(net, region)
}

/// Wrap a link-toggling [`LinkNet`] as the in-process [`LocalFrameService`]
/// the pump drives (the live link-status path).
fn local_service_link(net: LinkNet, region: &mut [u8]) -> LocalFrameService<'_, LinkNet> {
    local_service_generic(net, region)
}

/// A device that neither receives nor transmits: the pump's own behaviour
/// is what a test using it is measuring.
struct QuietNet;

impl Net for QuietNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, _rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        Ok(ServiceReport::default())
    }
}

/// A [`LocalFrameService`] that reports the *cross-process* shape: its
/// driver harvests on its own device interrupt, so a pump with nothing to
/// transmit must not ring the doorbell. Counts the doorbells it does get,
/// so a test can prove the pump took the notify path.
struct HarvestedService<'r, N: Net> {
    inner: LocalFrameService<'r, N>,
    doorbells: usize,
    /// The last receive-pre-filter policy the pump pushed, so a test can
    /// assert what the driver would actually shed.
    rx_filter: Option<RxFilterPolicy>,
}

impl<'r, N: Net> HarvestedService<'r, N> {
    fn new(net: N, region: &'r mut [u8]) -> Self {
        Self {
            inner: local_service_generic(net, region),
            doorbells: 0,
            rx_filter: None,
        }
    }
}

impl<N: Net> FrameService for HarvestedService<'_, N> {
    fn geometry(&self) -> RingGeometry {
        self.inner.geometry()
    }

    fn class(&self) -> BufferClass {
        self.inner.class()
    }

    fn region(&mut self) -> SharedBytes<'_> {
        self.inner.region()
    }

    fn service(&mut self) -> Result<ServiceReport, Errno> {
        self.doorbells += 1;
        self.inner.service()
    }

    fn facts(&mut self) -> Result<DeviceFacts, Errno> {
        self.inner.facts()
    }

    fn receive_needs_doorbell(&self) -> bool {
        false
    }

    fn set_multicast_groups(&mut self, groups: &[MacAddress]) -> Result<(), Errno> {
        self.inner.set_multicast_groups(groups)
    }

    fn set_rx_filter(&mut self, policy: RxFilterPolicy) -> Result<(), Errno> {
        self.rx_filter = Some(policy);
        self.inner.set_rx_filter(policy)
    }
}

/// Wrap any [`Net`] fake as the in-process [`LocalFrameService`] the pump
/// drives.
fn local_service_generic<N: Net>(net: N, region: &mut [u8]) -> LocalFrameService<'_, N> {
    LocalFrameService::new(net, region, GEOMETRY, BufferClass::NonSensitive).expect("frame service")
}

/// Queue engine output onto the service's TX ring before pumping, exactly
/// as the service layer would.
fn push_tx<N: Net>(fs: &mut LocalFrameService<'_, N>, frames: &[TxFrame]) {
    let mut rings =
        FrameRings::bind(fs.region(), GEOMETRY, BufferClass::NonSensitive).expect("bind");
    for frame in frames {
        rings
            .tx
            .push_with(
                frame.attachment,
                crate::iface::frame_offload(frame.offload),
                &frame.bytes,
            )
            .expect("queue");
    }
}

/// A loopback [`Net`] fake: the "device" is a full peer `Stack`, so a
/// frame queued for transmit is answered exactly as a live peer host
/// would answer it (ARP, ND, DAD, echo).
struct PeerNet {
    stack: Stack,
    now: Duration64,
    scratch: Vec<u8>,
}

impl PeerNet {
    fn new(now: Duration64) -> Self {
        let mut stack = Stack::new(
            &StackConfig::new(facts(MAC_B), IID_B, STACK_HASH_KEY),
            test_random_source(),
            now,
        )
        .expect("peer stack");
        stack.set_ipv4_config(V4_B, 24, None).expect("peer v4");
        Self {
            stack,
            now,
            scratch: vec![0u8; 2048],
        }
    }
}

impl Net for PeerNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let mut report = ServiceReport::default();
        // The peer's own timers first (its DAD probes, solicitations).
        let mut out = StackOutput::default();
        self.stack.advance(self.now, &mut out);
        for frame in &out.frames {
            if rings
                .rx_ring(0)
                .expect("rx0")
                .push(ATTACHED, &frame.bytes)
                .is_ok()
            {
                report.record_delivered();
            }
        }
        // Answer every queued transmit as the peer host.
        loop {
            match rings.tx.pop(ATTACHED, &mut self.scratch) {
                Ok(Some(len)) => {
                    report.transmitted += 1;
                    self.stack
                        .on_frame(&self.scratch[..len], self.now, &mut out);
                    for frame in &out.frames {
                        if rings
                            .rx_ring(0)
                            .expect("rx0")
                            .push(ATTACHED, &frame.bytes)
                            .is_ok()
                        {
                            report.record_delivered();
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => return Err(DriverError::BadMagic),
            }
        }
        Ok(report)
    }
}

/// A minimal [`Net`] fake whose reported link state is settable, so a test
/// can drive the live link-status path (`service`'s report link) the
/// production virtio-net driver feeds from its config-change interrupt.
/// It moves no frames — the pump's link-change detection is independent of
/// traffic.
struct LinkNet {
    link: LinkState,
    /// What the device reports beyond the link: its attachment, the address
    /// its frames carry, and its MTU.
    facts: DeviceFacts,
    /// The frames the stack handed the device.
    sent: Vec<Vec<u8>>,
    /// The link goes down as the next frames reach the device.
    drops_on_send: bool,
    /// The service call after this many more is refused with this error.
    refuses_after: Option<(u32, DriverError)>,
}

impl LinkNet {
    fn new() -> Self {
        Self {
            link: LinkState::Up,
            facts: facts(MAC_A),
            sent: Vec::new(),
            drops_on_send: false,
            refuses_after: None,
        }
    }

    fn set_link(&mut self, link: LinkState) {
        self.link = link;
    }

    /// Come up on the next attachment, to `network` (zero for unknown),
    /// carrying `mac`.
    fn attach(&mut self, network: u64, roam: bool, mac: MacAddress) {
        self.facts.attachment = Attachment {
            generation: self.facts.attachment.generation + 1,
            to: AttachedTo { network, roam },
        };
        self.facts.mac = mac;
        self.link = LinkState::Up;
    }
}

impl Net for LinkNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(DeviceFacts {
            link: self.link,
            ..self.facts
        })
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        if let Some((left, refusal)) = self.refuses_after.as_mut() {
            if *left == 0 {
                let refusal = *refusal;
                self.refuses_after = None;
                return Err(refusal);
            }
            *left -= 1;
        }
        let mut frame = [0u8; 2048];
        let attachment = self.facts.attachment.generation;
        while let Ok(Some(len)) = rings.tx.pop(attachment, &mut frame) {
            self.sent.push(frame[..len].to_vec());
            if core::mem::take(&mut self.drops_on_send) {
                self.link = LinkState::Down;
            }
        }
        Ok(ServiceReport {
            link: self.link,
            attachment: self.facts.attachment.generation,
            ..ServiceReport::default()
        })
    }
}

/// A stack managing no interface yet.
fn empty_stack() -> Netstack {
    Netstack::new(
        test_random_factory(),
        test_dhcp_rng_factory(),
        test_flow_key(),
    )
}

/// The network notice's count moves once for each change to what an
/// interface reports, and never for a pass that changed nothing.
#[test]
fn the_interface_state_publication_counts_each_change_once() {
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
        .expect("add interface");
    assert!(stack.publish_state(), "a new interface is news");
    assert_eq!(stack.state_changes(), 1);
    assert!(!stack.publish_state(), "nothing moved");

    stack
        .addr_add(name("eth0"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(1))
        .expect("addr add");
    assert!(stack.publish_state(), "an address arrived");
    assert_eq!(stack.state_changes(), 2);
    assert!(!stack.publish_state());

    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().set_link(LinkState::Down);
    stack
        .service_interface(name("eth0"), &mut fs, t(2), ServiceHint::default())
        .expect("pump");
    assert!(stack.publish_state(), "the link went down");
    assert_eq!(stack.state_changes(), 3);
    assert!(!stack.state_records(0, 1)[0].link_up);
}

/// A stack resumed past an earlier instance's count goes on from it, so its
/// first announcement is never the count that instance left.
#[test]
fn a_resumed_count_goes_on_from_where_it_was_resumed() {
    let mut stack = managed_stack();
    stack.resume_state_changes(42);
    assert_eq!(stack.state_changes(), 42);
    assert!(stack.publish_state(), "the interface is news");
    assert_eq!(stack.state_changes(), 43);
}

/// An address finishing duplicate detection is news: its state moves from
/// tentative to preferred, and the count with it.
#[test]
fn an_address_passing_duplicate_detection_moves_the_count() {
    let mut stack = managed_stack();
    let mut region = rings_region();
    let mut fs = local_service(PeerNet::new(t(0)), &mut region);
    let ours = link_local(IID_A).octets();
    let state_of = |stack: &Netstack| {
        let record = stack.state_records(0, 1)[0];
        record.addrs[..usize::from(record.addr_count)]
            .iter()
            .find(|addr| addr.addr == ours)
            .map(|addr| addr.state)
    };
    assert!(stack.publish_state());
    assert_eq!(state_of(&stack), Some(NetAddrState::Tentative));
    let before = stack.state_changes();

    // A probe waits out its start delay, up to a second, then a second more.
    for step in 0..3 {
        fs.net_mut().now = t(step);
        let _ = stack
            .service_interface(name("wan"), &mut fs, t(step), ServiceHint::default())
            .expect("pump");
    }
    assert_eq!(state_of(&stack), Some(NetAddrState::Preferred));
    assert!(stack.publish_state(), "the address became usable");
    assert_eq!(stack.state_changes(), before + 1);
}

/// An interface taking a new alias is a different entry to every reader.
#[test]
fn an_interface_renamed_moves_the_count() {
    let mut stack = managed_stack();
    assert!(stack.publish_state());
    let before = stack.state_changes();
    let msg = NetInterfaceConfigMsg {
        alias: name("uplink"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(1)).expect("applied");
    assert!(stack.publish_state(), "the entry was renamed");
    assert_eq!(stack.state_changes(), before + 1);
    assert_eq!(stack.state_records(0, 1)[0].name, name("uplink"));
}

/// A [`Net`] fake that is a DHCPv4 server on [`V4_B`]: it offers [`V4_A`] to
/// every DISCOVER and acknowledges every REQUEST for it, naming `ntp` as the
/// time servers, so a test can change what a renewal names. Its answers are
/// broadcast, and it answers nothing else, ARP included.
struct DhcpServerNet {
    ntp: Vec<Ipv4Addr>,
    scratch: Vec<u8>,
    /// How many REQUESTs it has acknowledged.
    acked: core::cell::Cell<usize>,
}

impl DhcpServerNet {
    fn naming(ntp: Ipv4Addr) -> Self {
        Self {
            ntp: vec![ntp],
            scratch: vec![0u8; 2048],
            acked: core::cell::Cell::new(0),
        }
    }

    /// The server's answer to `frame`, when it is a client's DISCOVER or
    /// REQUEST.
    fn answer(&self, frame: &[u8]) -> Option<Vec<u8>> {
        use tairix_net::dhcp::{self, opt, server, MessageType};
        let eth = tairix_net::eth::EthernetFrame::parse(frame)?;
        let (header, _, packet) = tairix_net::ipv4::Ipv4Header::parse(eth.payload)?;
        let pseudo = tairix_net::udp::Pseudo::V4 {
            source: header.source,
            destination: header.destination,
        };
        let datagram = tairix_net::udp::UdpDatagram::parse(pseudo, packet)?;
        if (datagram.source_port, datagram.destination_port)
            != (dhcp::CLIENT_PORT, dhcp::SERVER_PORT)
        {
            return None;
        }
        let message = datagram.payload;
        let asked = *server::option_value(message, opt::MESSAGE_TYPE)?.first()?;
        let message_type = if asked == MessageType::Discover.code() {
            MessageType::Offer
        } else if asked == MessageType::Request.code() {
            self.acked.set(self.acked.get() + 1);
            MessageType::Ack
        } else {
            return None;
        };
        let xid = u32::from_be_bytes(
            message
                .get(dhcp::XID_OFFSET..dhcp::XID_OFFSET + 4)?
                .try_into()
                .ok()?,
        );
        let servers: Vec<u8> = self.ntp.iter().flat_map(Ipv4Addr::octets).collect();
        let (server_id, lease) = (V4_B.octets(), 3600u32.to_be_bytes());
        let reply = server::ServerReply {
            message_type,
            xid,
            your_addr: V4_A,
            chaddr: MAC_A,
            options: &[
                (opt::SERVER_ID, &server_id[..]),
                (opt::SUBNET_MASK, &[255, 255, 255, 0][..]),
                (opt::LEASE_TIME, &lease[..]),
                (opt::NTP_SERVER, &servers[..]),
            ],
        };
        let mut reply_message = [0u8; dhcp::MAX_MESSAGE_LEN];
        let len = server::write_reply(&reply, &mut reply_message).ok()?;
        server::broadcast(&reply_message[..len], (V4_B, MAC_B), 0)
    }
}

impl Net for DhcpServerNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let mut report = ServiceReport::default();
        loop {
            match rings.tx.pop(ATTACHED, &mut self.scratch) {
                Ok(Some(len)) => {
                    report.transmitted += 1;
                    if let Some(answer) = self.answer(&self.scratch[..len]) {
                        if rings
                            .rx_ring(0)
                            .expect("rx0")
                            .push(ATTACHED, &answer)
                            .is_ok()
                        {
                            report.record_delivered();
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => return Err(DriverError::BadMagic),
            }
        }
        Ok(report)
    }
}

/// A renewal that names other time servers moves the network notice though
/// every address stays: a reader following what the leases name, as the
/// clock service does, would otherwise never hear of it.
#[test]
fn a_renewal_naming_other_time_servers_moves_the_count() {
    let mut stack = managed_stack();
    let dhcp = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Dhcp,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&dhcp, t(0)).expect("applied");
    let first = Ipv4Addr::new(192, 168, 66, 1);
    let mut region = rings_region();
    let mut fs = local_service_generic(DhcpServerNet::naming(first), &mut region);
    let named = |stack: &Netstack| -> Vec<IpAddr> {
        stack
            .interface(name("wan"))
            .expect("wan")
            .stack()
            .leased_servers()
            .ntp()
            .collect()
    };
    for at in 0..3 {
        let _ = stack
            .service_interface(name("wan"), &mut fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    assert_eq!(named(&stack), vec![IpAddr::V4(first)], "the lease is held");
    assert!(stack.publish_state());
    let before = stack.state_changes();
    let records = stack.state_records(0, 1);

    // The renewal at T1 is unicast to a server that answers no ARP; the
    // rebinding at T2 is broadcast, and acknowledged naming another server.
    let second = Ipv4Addr::new(192, 168, 66, 2);
    fs.net_mut().ntp = vec![second];
    for at in [1800, 3150, 3151] {
        let _ = stack
            .service_interface(name("wan"), &mut fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    assert_eq!(
        named(&stack),
        vec![IpAddr::V4(second)],
        "renewed, naming it"
    );
    assert_eq!(stack.state_records(0, 1), records, "every address stays");
    assert!(stack.publish_state(), "what the lease names moved");
    assert_eq!(stack.state_changes(), before + 1);
    assert!(!stack.publish_state(), "and only once");

    // The next rebinding names the same server: renewed, nothing moved.
    let acked = fs.net_mut().acked.get();
    for at in [6300, 6301] {
        let _ = stack
            .service_interface(name("wan"), &mut fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    assert!(fs.net_mut().acked.get() > acked, "the lease was renewed");
    assert_eq!(named(&stack), vec![IpAddr::V4(second)]);
    assert!(!stack.publish_state(), "an equal renewal is no news");
    assert_eq!(stack.state_changes(), before + 1);
}

/// Whether the stack records `iface`'s link as up.
fn recorded_up(stack: &Netstack, iface: &str) -> bool {
    stack
        .state_records(0, u16::MAX)
        .into_iter()
        .find(|record| record.name == name(iface))
        .expect("interface")
        .link_up
}

/// A plain interface's pump follows the link its device reports, and an
/// unchanged report changes nothing.
#[test]
fn a_plain_interfaces_pump_follows_its_device_link() {
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
        .expect("add interface");
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let pump = |stack: &mut Netstack, fs: &mut LocalFrameService<'_, LinkNet>, at| {
        stack
            .service_interface(name("eth0"), fs, t(at), ServiceHint::default())
            .expect("pump")
    };
    assert_eq!(pump(&mut stack, &mut fs, 1).member_link, None);
    assert!(recorded_up(&stack, "eth0"));

    fs.net_mut().set_link(LinkState::Down);
    let outcome = pump(&mut stack, &mut fs, 2);
    assert_eq!(outcome.member_link, None, "no bond to hand it to");
    assert!(!recorded_up(&stack, "eth0"));
    assert_eq!(pump(&mut stack, &mut fs, 3).member_link, None);
    assert!(!recorded_up(&stack, "eth0"));

    fs.net_mut().set_link(LinkState::Up);
    pump(&mut stack, &mut fs, 4);
    assert!(recorded_up(&stack, "eth0"));
}

/// Regression: a pump a driver turned away was retried only when the wait
/// lapsed, which a stream of socket calls or loopback traffic kept it from
/// ever doing. Its retry is a sweep the loop owes like an engine deadline.
#[test]
fn a_refused_pump_s_retry_is_a_sweep_the_loop_owes() {
    assert_eq!(
        sweep_due([None, None], [7]),
        Some(7),
        "with nothing else armed"
    );
    assert_eq!(sweep_due([Some(t(9)), None], [7, 8]), Some(7));
    assert_eq!(
        sweep_due([Some(t(1)), Some(t(2))], [t(3).saturating_total_nanos()]),
        Some(t(1).saturating_total_nanos())
    );
    assert_eq!(sweep_due([None, None], []), None);
}

/// Regression: a wake whose pump the driver turned away lost what its notify
/// said, so a link change it carried was never learned and a masked device
/// stayed masked. What is owed survives a later, quieter wake.
#[test]
fn what_a_refused_pump_was_told_is_owed_to_the_next() {
    let told = ServiceHint {
        link_changed: true,
        doorbell: false,
        filtered: Some(9),
    };
    let quiet = ServiceHint {
        filtered: Some(4),
        ..ServiceHint::default()
    };
    let owed = told.join(quiet);
    assert!(owed.link_changed && owed.demands_doorbell());
    assert_eq!(owed.filtered, Some(9), "a count never goes back");
    let masked = ServiceHint {
        doorbell: true,
        ..ServiceHint::default()
    };
    assert!(ServiceHint::default().join(masked).doorbell);
    assert!(!ServiceHint::default()
        .join(ServiceHint::default())
        .demands_doorbell());
    assert!(
        ServiceHint::default().after_refusal().demands_doorbell(),
        "a pump turned away may have left frames in the ring"
    );
}

/// A frame the stack built before its device moved to another attachment
/// never leaves on that one, however the move and the frame race.
#[test]
fn a_frame_built_before_the_device_moved_never_leaves_on_the_next_attachment() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let built = TxFrame {
        attachment: ATTACHED,
        bytes: vec![0x5A; 60],
        ..TxFrame::default()
    };
    fs.net_mut().attach(7, false, MAC_A);
    stack
        .queue_tx(name("eth0"), &mut fs, &mut vec![built.clone()])
        .expect("queued");
    stack
        .service_interface(name("eth0"), &mut fs, t(3), ServiceHint::default())
        .expect("pump");
    assert!(
        !fs.net().sent.contains(&built.bytes),
        "made for the attachment the device left"
    );
    assert!(!fs.net().sent.is_empty(), "the rejoin's own frames went");
}

/// Regression: frames handed to a channel past what its transmit ring held
/// were dropped, though a doorbell would have made room for them.
#[test]
fn frames_the_ring_had_no_room_for_are_left_to_the_caller_in_order() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let slots = u8::try_from(GEOMETRY.tx_slots()).expect("a small ring");
    let mut frames: Vec<TxFrame> = (0..slots + 2)
        .map(|n| TxFrame {
            attachment: ATTACHED,
            bytes: vec![n; 60],
            ..TxFrame::default()
        })
        .collect();
    stack
        .queue_tx(name("eth0"), &mut fs, &mut frames)
        .expect("queued");
    assert_eq!(frames.len(), 2, "the ring took a slot's worth each");
    assert_eq!(frames[0].bytes[0], slots, "the rest, in order");
    fs.service().expect("the device takes what was queued");
    stack
        .queue_tx(name("eth0"), &mut fs, &mut frames)
        .expect("queued");
    assert!(frames.is_empty(), "the doorbell made room for the rest");
    fs.service().expect("sent");
    let sent: Vec<u8> = fs
        .net()
        .sent
        .iter()
        .rev()
        .take(usize::from(slots) + 2)
        .map(|frame| frame[0])
        .collect();
    assert_eq!(
        sent,
        (0..slots + 2).rev().collect::<Vec<_>>(),
        "every frame went, in the order it was handed over"
    );
}

/// A frame heard on the attachment the device left is never taken once the
/// stack has rejoined on the next.
#[test]
fn a_frame_heard_on_the_attachment_the_device_left_is_not_taken_after() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    fs.net_mut().attach(7, false, MAC_A);
    let moved = ServiceHint {
        link_changed: true,
        ..ServiceHint::default()
    };
    stack
        .service_interface(name("eth0"), &mut fs, t(3), moved)
        .expect("follow");
    let heard = |stack: &Netstack| stack.counters_records(0, 8)[0].counters.rx_frames;
    let before = heard(&stack);
    let frame = arp_request_for(V4_A);
    receive(&mut fs, ATTACHED, &frame);
    stack
        .service_interface(name("eth0"), &mut fs, t(4), ServiceHint::default())
        .expect("pump");
    assert_eq!(heard(&stack), before, "heard on the attachment it left");
    receive(&mut fs, ATTACHED + 1, &frame);
    stack
        .service_interface(name("eth0"), &mut fs, t(5), ServiceHint::default())
        .expect("pump");
    assert_eq!(heard(&stack), before + 1);
}

/// A device returning on a new channel numbers its attachments afresh, so the
/// stack, which held numbers of the old channel's, is detached until the next
/// pump follows the device onto its link.
#[test]
fn a_returned_device_detaches_the_stack_until_it_rejoins() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let facts = fs.net().device_facts().expect("facts");
    stack
        .readopt_device(name("eth0"), facts, t(3))
        .expect("the same device returns");
    let attachment = |stack: &Netstack| {
        stack
            .interface(name("eth0"))
            .expect("eth0")
            .stack()
            .attachment()
    };
    assert_eq!(attachment(&stack), None);
    stack
        .service_interface(name("eth0"), &mut fs, t(4), ServiceHint::default())
        .expect("pump");
    assert_eq!(attachment(&stack), Some(facts.attachment.generation));
}

/// A stack over one plain interface, `eth0`, on `fs`'s device, pumped past
/// its link-local address's duplicate check.
fn followed(fs: &mut LocalFrameService<'_, LinkNet>) -> Netstack {
    let mut stack = empty_stack();
    let facts = fs.net().device_facts().expect("facts");
    stack
        .add_interface(name("eth0"), facts, 0, t(0))
        .expect("add interface");
    for at in 0..=2 {
        stack
            .service_interface(name("eth0"), fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    stack
}

/// Pump `eth0` once at `at`.
fn pump_eth0(stack: &mut Netstack, fs: &mut LocalFrameService<'_, LinkNet>, at: i64) {
    stack
        .service_interface(name("eth0"), fs, t(at), ServiceHint::default())
        .expect("pump");
}

/// `eth0`'s engine.
fn eth0(stack: &Netstack) -> &Stack {
    stack.interface(name("eth0")).expect("eth0").stack()
}

#[test]
fn a_device_on_another_network_starts_its_interface_afresh() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(7, false, MAC_A);
    let mut stack = followed(&mut fs);
    assert_eq!(eth0(&stack).iface().link_local(), Some(link_local(IID_A)));

    fs.net_mut().attach(8, false, MAC_B);
    pump_eth0(&mut stack, &mut fs, 5);
    assert_eq!(eth0(&stack).mac(), MAC_B);
    assert!(eth0(&stack).iface().is_tentative(link_local(IID_B)));
    assert!(eth0(&stack)
        .iface()
        .ipv6_addresses()
        .all(|info| info.addr != link_local(IID_A)));
    pump_eth0(&mut stack, &mut fs, 6);
    assert!(fs.net().sent.iter().any(|frame| frame[6..12] == MAC_B.0));
}

/// Regression: a pump woken by a link change queued the engine's timed
/// frames — router solicitations, reports, retransmissions — before asking the
/// device where the link now led, so frames from the old network's address
/// went out on the new one.
#[test]
fn nothing_timed_for_the_old_network_leaves_on_the_new_one() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(7, false, MAC_A);
    let mut stack = followed(&mut fs);
    for at in 3..=12 {
        let before = fs.net().sent.len();
        if at == 9 {
            fs.net_mut().attach(8, false, MAC_B);
            stack
                .service_interface(
                    name("eth0"),
                    &mut fs,
                    t(at),
                    ServiceHint {
                        link_changed: true,
                        ..ServiceHint::default()
                    },
                )
                .expect("pump");
            assert!(
                fs.net().sent[before..]
                    .iter()
                    .all(|frame| frame[6..12] != MAC_A.0),
                "a frame from the old address left at {at}"
            );
        } else {
            pump_eth0(&mut stack, &mut fs, at);
        }
    }
    assert!(fs.net().sent.iter().any(|frame| frame[6..12] == MAC_B.0));
}

#[test]
fn a_new_address_on_the_same_network_starts_afresh() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(7, false, MAC_A);
    let mut stack = followed(&mut fs);
    fs.net_mut().attach(7, true, MAC_B);
    pump_eth0(&mut stack, &mut fs, 5);
    assert_eq!(
        eth0(&stack).mac(),
        MAC_B,
        "a roam cannot keep an address it no longer has"
    );
    assert!(eth0(&stack).iface().is_tentative(link_local(IID_B)));
}

#[test]
fn a_roam_within_the_network_keeps_the_interfaces_state_and_announces_it() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(7, false, MAC_A);
    let mut stack = followed(&mut fs);
    let before = fs.net().sent.len();
    fs.net_mut().attach(7, true, MAC_A);
    pump_eth0(&mut stack, &mut fs, 5);
    assert_eq!(eth0(&stack).iface().link_local(), Some(link_local(IID_A)));
    assert!(fs.net().sent.len() > before, "the move is announced");
}

#[test]
fn a_roam_past_an_attachment_the_stack_never_saw_is_checked_again() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(7, false, MAC_A);
    let mut stack = followed(&mut fs);
    fs.net_mut().attach(7, false, MAC_A);
    fs.net_mut().attach(7, true, MAC_A);
    pump_eth0(&mut stack, &mut fs, 5);
    assert!(eth0(&stack).iface().is_tentative(link_local(IID_A)));
}

#[test]
fn a_link_back_on_a_new_attachment_is_checked_again() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    fs.net_mut().set_link(LinkState::Down);
    pump_eth0(&mut stack, &mut fs, 3);
    assert_eq!(eth0(&stack).iface().link_local(), Some(link_local(IID_A)));
    fs.net_mut().attach(0, false, MAC_A);
    pump_eth0(&mut stack, &mut fs, 5);
    assert!(eth0(&stack).iface().is_tentative(link_local(IID_A)));
}

#[test]
fn a_link_back_on_the_same_attachment_keeps_its_state() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    fs.net_mut().set_link(LinkState::Down);
    pump_eth0(&mut stack, &mut fs, 3);
    fs.net_mut().set_link(LinkState::Up);
    pump_eth0(&mut stack, &mut fs, 4);
    assert_eq!(eth0(&stack).iface().link_local(), Some(link_local(IID_A)));
}

#[test]
fn a_device_reporting_another_shape_mid_channel_is_refused() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    fs.net_mut().facts.mtu = 1400;
    fs.net_mut().attach(0, false, MAC_A);
    assert_eq!(
        stack
            .service_interface(name("eth0"), &mut fs, t(5), ServiceHint::default())
            .err()
            .map(|failure| failure.errno),
        Some(Errno::DeviceFault)
    );
    assert_eq!(eth0(&stack).iface().link_local(), Some(link_local(IID_A)));
}

#[test]
fn what_a_pump_gathered_before_a_doorbell_was_refused_is_still_reported() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    // Joined afresh under another address, so the link followed first
    // withdraws the old identity's addresses; the doorbell after it is
    // refused.
    fs.net_mut().attach(7, false, MAC_B);
    fs.net_mut().refuses_after = Some((1, DriverError::Busy));
    let moved = ServiceHint {
        link_changed: true,
        ..ServiceHint::default()
    };
    let failure = stack
        .service_interface(name("eth0"), &mut fs, t(5), moved)
        .expect_err("refused");
    assert!(pump_retries(failure.errno));
    assert_eq!(failure.outcome.interface, name("eth0"));
    assert!(failure
        .outcome
        .events
        .contains(&StackEvent::AddressInvalidated {
            addr: link_local(IID_A)
        }));
}

#[test]
fn a_follow_refused_after_its_rejoin_still_reports_what_the_rejoin_withdrew() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let configured = NetInterfaceConfigMsg {
        alias: name("eth0"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack
        .apply_interface_config(&configured, t(3))
        .expect("applied");
    // The rejoin announces the configured address at once, so following the
    // link rings for it, and that doorbell is refused.
    fs.net_mut().attach(7, false, MAC_B);
    fs.net_mut().refuses_after = Some((1, DriverError::Busy));
    let failure = stack
        .service_interface(name("eth0"), &mut fs, t(5), ServiceHint::default())
        .expect_err("refused");
    assert!(pump_retries(failure.errno));
    assert!(failure
        .outcome
        .events
        .contains(&StackEvent::AddressInvalidated {
            addr: link_local(IID_A)
        }));
}

#[test]
fn a_returning_device_keeps_its_interface_and_checks_it_again() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    stack
        .addr_add(name("eth0"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(2))
        .expect("addr add");
    // The driver restarts: a new instance counts its attachments from one.
    let returned = LinkNet::new();
    let mut facts = returned.device_facts().expect("facts");
    facts.attachment.generation = 1;
    let mut region2 = rings_region();
    let mut fs2 = local_service_link(returned, &mut region2);
    fs2.net_mut().facts = facts;
    let change = stack
        .readopt_device(name("eth0"), facts, t(5))
        .expect("the same device returns");
    assert!(change.announcements.is_empty(), "no bond to tell");
    pump_eth0(&mut stack, &mut fs2, 5);
    assert!(
        eth0(&stack).iface().is_tentative(link_local(IID_A)),
        "where it returned to is checked again"
    );
    assert_eq!(
        eth0(&stack).iface().ipv4(),
        Some((V4_A, 24)),
        "and nothing is lost"
    );
}

#[test]
fn another_device_cannot_take_over_an_interface() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let mut other = fs.net().device_facts().expect("facts");
    other.mtu = 1400;
    assert_eq!(
        stack.readopt_device(name("eth0"), other, t(5)).err(),
        Some(Errno::AlreadyExists)
    );
    assert_eq!(
        stack.readopt_device(name("nope"), facts(MAC_A), t(5)).err(),
        Some(Errno::NotFound)
    );
}

#[test]
fn another_address_at_a_device_s_place_is_another_device() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let facts = fs.net().device_facts().expect("facts");
    let burned_in = MacAddress([0x00, 0x16, 0x3E, 0, 0, 2]);
    let other = DeviceFacts {
        mac: burned_in,
        permanent: burned_in,
        ..facts
    };
    let adopted = stack
        .adopt_channel(name("eth1"), other, 0, |_| false, t(5))
        .expect("another device");
    assert_eq!((adopted.name, adopted.returned), (name("eth1"), false));
}

/// A driver that chose its device's address chooses another when it
/// restarts; the device is still the one at its place.
#[test]
fn a_device_whose_driver_chose_its_address_is_known_by_its_place() {
    let chosen = |last| MacAddress::local_unicast([0x02, 0x11, 0x22, 0x33, 0x44, last]);
    let with = |address| DeviceFacts {
        mac: address,
        permanent: address,
        ..facts(MAC_A)
    };
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), with(chosen(1)), 0x2000, t(0))
        .expect("add interface");
    let back = stack
        .adopt_channel(name("eth9"), with(chosen(2)), 0x2000, |_| false, t(1))
        .expect("the device returns");
    assert_eq!((back.name, back.returned), (name("eth0"), true));
    let facts = stack.interface(name("eth0")).expect("eth0").facts();
    assert_eq!(
        facts.permanent,
        chosen(2),
        "it carries what its driver chose now"
    );
    let elsewhere = stack
        .adopt_channel(name("eth1"), with(chosen(3)), 0x3000, |_| false, t(2))
        .expect("another place, another device");
    assert!(!elsewhere.returned);
    stack
        .add_interface(name("eth5"), with(chosen(4)), 0, t(3))
        .expect("a device at no known place");
    let unplaced = stack
        .adopt_channel(name("eth6"), with(chosen(5)), 0, |_| false, t(4))
        .expect("nothing to know it by");
    assert!(
        !unplaced.returned,
        "with no place, a chosen address names nothing"
    );
}

#[test]
fn a_channel_never_displaces_one_still_served() {
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut stack = followed(&mut fs);
    let facts = fs.net().device_facts().expect("facts");
    let served = |name: &[u8; IF_NAME_LEN]| *name == self::name("eth0");
    assert_eq!(
        stack
            .adopt_channel(name("eth1"), facts, 0, served, t(5))
            .err(),
        Some(Errno::AlreadyExists),
        "a second driver claiming a served device's address is refused"
    );
    let mut other = facts;
    other.mtu = 1400;
    assert_eq!(
        stack
            .adopt_channel(name("eth1"), other, 0, |_| false, t(5))
            .err(),
        Some(Errno::AlreadyExists),
        "a device of another shape at the address takes nothing over"
    );
    assert_eq!(
        stack.interface(name("eth0")).expect("eth0").facts().mtu,
        facts.mtu,
        "and the interface is as it was"
    );
    let returned = stack
        .adopt_channel(name("eth9"), facts, 0, |_| false, t(6))
        .expect("the device returns once its old channel is let go");
    assert_eq!((returned.name, returned.returned), (name("eth0"), true));
    let elsewhere = stack
        .adopt_channel(name("eth1"), facts, 0x1000, |_| false, t(7))
        .expect("the address elsewhere is another device");
    assert_eq!((elsewhere.name, elsewhere.returned), (name("eth1"), false));
}

#[test]
fn a_filtered_count_runs_on_across_a_returning_device() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    let notified = |filtered| ServiceHint {
        filtered: Some(filtered),
        ..ServiceHint::default()
    };
    stack
        .service_interface(name("wan"), &mut fs, t(9), notified(100))
        .expect("pump");
    stack
        .readopt_device(name("wan"), facts(MAC_A), t(10))
        .expect("the same device returns");
    stack
        .service_interface(name("wan"), &mut fs, t(11), notified(5))
        .expect("pump");
    assert_eq!(stack.counters_records(0, 8)[0].counters.rx_filtered, 105);
}

/// A device that has dropped `missed` frames for want of room.
struct MissingNet {
    missed: u64,
}

impl Net for MissingNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, _rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        Ok(ServiceReport {
            missed: self.missed,
            ..ServiceReport::default()
        })
    }
}

/// A device's missed frames are frames lost on receive: they count among the
/// interface's dropped, and run on across a driver that restarts from zero.
#[test]
fn a_devices_missed_frames_are_counted_dropped_across_its_restarts() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let before = stack.counters_records(0, 8)[0].counters.rx_dropped;
    for (at, missed) in [(9, 40), (10, 30)] {
        let mut fs = local_service_generic(MissingNet { missed }, &mut region);
        stack
            .service_interface(name("wan"), &mut fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    assert_eq!(
        stack.counters_records(0, 8)[0].counters.rx_dropped - before,
        40,
        "a smaller figure from the same device takes nothing back"
    );
    stack
        .readopt_device(name("wan"), facts(MAC_A), t(11))
        .expect("the same device returns");
    let mut fs = local_service_generic(MissingNet { missed: 3 }, &mut region);
    stack
        .service_interface(name("wan"), &mut fs, t(12), ServiceHint::default())
        .expect("pump");
    assert_eq!(
        stack.counters_records(0, 8)[0].counters.rx_dropped - before,
        43
    );
}

/// Records every event it receives so tests can assert on audit output.
struct RecordingSink {
    events: RefCell<Vec<(Level, EventId)>>,
    /// Every error a record carried, oldest first.
    errors: RefCell<Vec<Errno>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            events: RefCell::new(Vec::new()),
            errors: RefCell::new(Vec::new()),
        }
    }

    fn ids(&self) -> Vec<u32> {
        self.events.borrow().iter().map(|(_, id)| id.0).collect()
    }
}

impl Sink for RecordingSink {
    fn write_event(&self, event: &Event<'_>) {
        self.events.borrow_mut().push((event.level, event.id));
        for field in event.fields {
            if let FieldValue::Error(error) = field.value {
                self.errors.borrow_mut().push(error);
            }
        }
    }
}

/// A port no test caller owns.
const FOREIGN_PORT: u64 = 0xF0E1_0000;

/// The call a test request arrives on: its caller owns every port but
/// [`FOREIGN_PORT`].
fn served() -> ServedCall {
    ServedCall {
        endpoint: 0,
        ticket: 0,
        probe: |_, _, port| port != FOREIGN_PORT,
    }
}

/// The capabilities a test caller's attested origin should summarise.
fn caller(caps: &[CapabilityId]) -> Caller {
    let mut summary = CapabilitySummary::EMPTY;
    for cap in caps {
        summary.insert(*cap);
    }
    Caller::new(
        Origin::new(
            TrustDomain::User,
            1000,
            100,
            10,
            ProcId::from_raw([0x10; 16]),
            summary,
            tairix_abi::ORIGIN_CONSOLE_NONE,
        ),
        served(),
    )
}

fn admin() -> Caller {
    caller(&[CapabilityId::NET_ADMIN])
}

fn broker() -> Caller {
    caller(&[CapabilityId::SYSINFO_INTROSPECT])
}

/// A `Netstack` managing one Ethernet interface named `wan`.
fn managed_stack() -> Netstack {
    let mut stack = empty_stack();
    stack
        .add_interface(name("wan"), facts(MAC_A), 0, t(0))
        .expect("add interface");
    stack
}

/// An echo request to `dest` at the default hop limit.
fn probe(dest: IpAddr, identifier: u16, sequence: u16, payload: &[u8]) -> EchoProbe<'_> {
    EchoProbe {
        dest,
        identifier,
        sequence,
        hop_limit: None,
        payload,
    }
}

fn serve_ok(
    stack: &mut Netstack,
    who: &Caller,
    request: &NetstackRequest,
    reply: &mut [u8],
) -> usize {
    let sink = RecordingSink::new();
    let sockets = socket_service();
    serve(
        stack,
        &sockets,
        who,
        &sink,
        &request.to_le_bytes(),
        reply,
        t(2),
    )
    .expect("served")
}

// --- Engine-level end-to-end over the loopback fake -----------------

#[test]
fn loopback_v4_ping_round_trips_through_the_pump() {
    let mut stack = managed_stack();
    stack
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(1))
        .expect("addr add");
    let mut region = rings_region();
    let mut fs = local_service(PeerNet::new(t(2)), &mut region);

    // Queue an echo request; it parks on ARP resolution, so the
    // queued frame is the ARP request the pump must round-trip.
    let mut out = StackOutput::default();
    stack
        .interface_mut(name("wan"))
        .expect("iface")
        .stack_mut()
        .send_echo_request(
            &probe(IpAddr::V4(V4_B), 0x77, 1, b"tairix-netstack"),
            t(2),
            &mut out,
        )
        .expect("send echo");
    push_tx(&mut fs, &out.frames);

    // One pump settles the ARP exchange and the echo round-trip: the
    // peer answers inside the same service call.
    let mut events = Vec::new();
    for _ in 0..4 {
        events.extend(
            stack
                .service_interface(name("wan"), &mut fs, t(2), ServiceHint::default())
                .expect("pump")
                .events,
        );
        if !events.is_empty() {
            break;
        }
    }
    assert!(events.contains(&StackEvent::EchoReply {
        source: IpAddr::V4(V4_B),
        identifier: 0x77,
        sequence: 1,
        hop_limit: tairix_net::ipv4::DEFAULT_TTL,
        payload: b"tairix-netstack".to_vec(),
    }));

    // The counters observed the exchange.
    let records = stack.counters_records(0, 8);
    let counters = records[0].counters;
    assert_eq!(records[0].name, name("wan"));
    assert!(counters.tx_frames >= 2, "ARP request + echo request");
    assert!(counters.rx_frames >= 2, "ARP reply + echo reply");
    assert!(counters.tx_bytes > 0 && counters.rx_bytes > 0);
}

#[test]
fn neighbor_and_route_reads_report_the_learned_peer_and_the_gateway() {
    let mut stack = managed_stack();
    stack
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(1))
        .expect("addr add");
    stack
        .route_add(
            name("wan"),
            NetAddrFamily::V4,
            0,
            [0; 16],
            Some(v4_bytes(V4_B)),
        )
        .expect("default route");
    let mut region = rings_region();
    let mut fs = local_service(PeerNet::new(t(2)), &mut region);

    // An echo to the peer resolves it over ARP, populating the cache.
    let mut out = StackOutput::default();
    stack
        .interface_mut(name("wan"))
        .expect("iface")
        .stack_mut()
        .send_echo_request(
            &probe(IpAddr::V4(V4_B), 0x51, 1, b"neighbors"),
            t(2),
            &mut out,
        )
        .expect("send echo");
    push_tx(&mut fs, &out.frames);
    for _ in 0..4 {
        stack
            .service_interface(name("wan"), &mut fs, t(2), ServiceHint::default())
            .expect("pump");
    }

    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let request = NetstackRequest::Neighbors {
        offset: 0,
        limit: 8,
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetNeighborRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    let peers: Vec<_> = body
        .as_chunks::<{ NetNeighborRecord::WIRE_LEN }>()
        .0
        .iter()
        .take(usize::from(count))
        .map(|chunk| NetNeighborRecord::from_bytes(chunk).expect("record"))
        .collect();
    let peer = peers
        .iter()
        .find(|record| record.addr == v4_bytes(V4_B))
        .expect("the resolved peer is listed");
    assert_eq!(peer.interface, name("wan"));
    assert_eq!(peer.family, NetAddrFamily::V4);
    assert_ne!(peer.state, NetNeighborState::Incomplete);
    assert_eq!(peer.mac, Some(MAC_B.0));

    let request = NetstackRequest::Routes {
        offset: 0,
        limit: 8,
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetRouteRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    let routes: Vec<_> = body
        .as_chunks::<{ NetRouteRecord::WIRE_LEN }>()
        .0
        .iter()
        .take(usize::from(count))
        .map(|chunk| NetRouteRecord::from_bytes(chunk).expect("record"))
        .collect();
    assert!(routes.iter().any(|route| route.family == NetAddrFamily::V4
        && route.prefix == 0
        && route.next_hop == Some(v4_bytes(V4_B))));
    assert!(routes
        .iter()
        .any(|route| route.origin == NetRouteOrigin::Connected
            && route.prefix == 24
            && route.next_hop.is_none()));

    // Paging walks the same flattened sequence.
    assert_eq!(stack.route_records(0, 1).len(), 1);
    assert!(stack
        .route_records(u32::try_from(routes.len()).expect("few routes"), 8)
        .is_empty());
}

#[test]
fn neighbor_and_route_reads_are_denied_without_sysinfo_introspect() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    for request in [
        NetstackRequest::Neighbors {
            offset: 0,
            limit: 8,
        },
        NetstackRequest::Routes {
            offset: 0,
            limit: 8,
        },
    ] {
        assert_eq!(
            serve(
                &mut stack,
                &socket_service(),
                &admin(),
                &sink,
                &request.to_le_bytes(),
                &mut reply,
                t(2),
            ),
            Err(Errno::PermissionDenied)
        );
    }
    assert_eq!(sink.ids(), vec![16_002; 2]);
}

#[test]
fn loopback_v6_link_local_ping_round_trips_after_dad() {
    let mut stack = managed_stack();
    let mut region = rings_region();
    let mut fs = local_service(PeerNet::new(t(0)), &mut region);

    // Bring both link-local addresses through DAD: each probe waits out its
    // start delay, up to a second, then a second more.
    let mut events = Vec::new();
    for step in 0..3 {
        fs.net_mut().now = t(step);
        events.extend(
            stack
                .service_interface(name("wan"), &mut fs, t(step), ServiceHint::default())
                .expect("pump")
                .events,
        );
    }
    let ours = link_local(IID_A);
    assert!(events.contains(&StackEvent::AddressPreferred { addr: ours }));

    // Ping the peer's link-local address.
    fs.net_mut().now = t(3);
    let dest = link_local(IID_B);
    let mut out = StackOutput::default();
    stack
        .interface_mut(name("wan"))
        .expect("iface")
        .stack_mut()
        .send_echo_request(&probe(IpAddr::V6(dest), 0x42, 7, b"ping6"), t(3), &mut out)
        .expect("send echo");
    push_tx(&mut fs, &out.frames);
    let mut events = Vec::new();
    for _ in 0..4 {
        events.extend(
            stack
                .service_interface(name("wan"), &mut fs, t(3), ServiceHint::default())
                .expect("pump")
                .events,
        );
        if !events.is_empty() {
            break;
        }
    }
    assert!(events.contains(&StackEvent::EchoReply {
        source: IpAddr::V6(dest),
        identifier: 0x42,
        sequence: 7,
        hop_limit: tairix_net::ipv6::DEFAULT_HOP_LIMIT,
        payload: b"ping6".to_vec(),
    }));
}

fn link_local(iid: [u8; 8]) -> tairix_net::addr::Ipv6Addr {
    let mut octets = [0u8; 16];
    octets[0] = 0xFE;
    octets[1] = 0x80;
    octets[8..].copy_from_slice(&iid);
    tairix_net::addr::Ipv6Addr::from(octets)
}

fn v4_bytes(addr: Ipv4Addr) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&addr.octets());
    out
}

// --- The dispatcher: capability gates, audit, replies ----------------

#[test]
fn admin_surface_is_denied_without_net_admin() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    for request in [
        NetstackRequest::InterfaceList,
        NetstackRequest::AddrAdd {
            iface: name("wan"),
            family: NetAddrFamily::V4,
            prefix: 24,
            addr: v4_bytes(V4_A),
        },
        NetstackRequest::RouteAdd {
            iface: name("wan"),
            family: NetAddrFamily::V4,
            prefix: 0,
            dest: [0; 16],
            next_hop: Some(v4_bytes(V4_B)),
        },
    ] {
        // A broker capability does not open the admin surface.
        assert_eq!(
            serve(
                &mut stack,
                &socket_service(),
                &broker(),
                &sink,
                &request.to_le_bytes(),
                &mut reply,
                t(2),
            ),
            Err(Errno::PermissionDenied)
        );
    }
    assert_eq!(sink.ids(), vec![16_002; 3], "every denial is audited");
}

#[test]
fn broker_reads_are_denied_without_sysinfo_introspect() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    for request in [
        NetstackRequest::InterfaceFacts {
            offset: 0,
            limit: 8,
        },
        NetstackRequest::InterfaceState {
            offset: 0,
            limit: 8,
        },
        NetstackRequest::InterfaceCounters {
            offset: 0,
            limit: 8,
        },
        NetstackRequest::InterfaceRates {
            offset: 0,
            limit: 8,
            window: Duration64::from_secs(1),
        },
    ] {
        // An admin capability does not open the whole-state reads.
        assert_eq!(
            serve(
                &mut stack,
                &socket_service(),
                &admin(),
                &sink,
                &request.to_le_bytes(),
                &mut reply,
                t(2),
            ),
            Err(Errno::PermissionDenied)
        );
    }
    assert_eq!(sink.ids(), vec![16_002; 4]);
}

#[test]
fn addr_and_route_add_apply_and_are_audited() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let addr = NetstackRequest::AddrAdd {
        iface: name("wan"),
        family: NetAddrFamily::V4,
        prefix: 24,
        addr: v4_bytes(V4_A),
    };
    let len = serve(
        &mut stack,
        &socket_service(),
        &admin(),
        &sink,
        &addr.to_le_bytes(),
        &mut reply,
        t(1),
    )
    .expect("addr add");
    decode_status_reply(&reply[..len]).expect("ok status");
    let route = NetstackRequest::RouteAdd {
        iface: name("wan"),
        family: NetAddrFamily::V4,
        prefix: 0,
        dest: [0; 16],
        next_hop: Some(v4_bytes(V4_B)),
    };
    let len = serve(
        &mut stack,
        &socket_service(),
        &admin(),
        &sink,
        &route.to_le_bytes(),
        &mut reply,
        t(1),
    )
    .expect("route add");
    decode_status_reply(&reply[..len]).expect("ok status");
    assert_eq!(sink.ids(), vec![16_001; 2], "both mutations audited");

    // The state read reflects the assignment.
    let request = NetstackRequest::InterfaceState {
        offset: 0,
        limit: 8,
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetInterfaceStateRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 1);
    let record = NetInterfaceStateRecord::from_bytes(body).expect("record");
    assert_eq!(record.name, name("wan"));
    assert!(record.link_up);
    assert!((0..record.addr_count as usize).any(|i| {
        record.addrs[i].family == NetAddrFamily::V4 && record.addrs[i].addr == v4_bytes(V4_A)
    }));
}

#[test]
fn mutations_on_an_unknown_interface_are_refused_and_audited() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let request = NetstackRequest::AddrAdd {
        iface: name("lan9"),
        family: NetAddrFamily::V4,
        prefix: 24,
        addr: v4_bytes(V4_A),
    };
    assert_eq!(
        serve(
            &mut stack,
            &socket_service(),
            &admin(),
            &sink,
            &request.to_le_bytes(),
            &mut reply,
            t(1),
        ),
        Err(Errno::NotFound)
    );
    assert_eq!(sink.ids(), vec![16_004]);
}

#[test]
fn malformed_frames_are_refused_and_audited() {
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let mut bad = NetstackRequest::InterfaceList.to_le_bytes();
    bad[0] ^= 0xFF;
    assert_eq!(
        serve(
            &mut stack,
            &socket_service(),
            &admin(),
            &sink,
            &bad,
            &mut reply,
            t(1),
        ),
        Err(Errno::BadMagic)
    );
    assert_eq!(sink.ids(), vec![16_003]);
}

#[test]
fn interface_list_names_the_managed_interfaces() {
    let mut stack = managed_stack();
    stack
        .add_interface(name("lan0"), facts(MAC_B), 0, t(0))
        .expect("second interface");
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let len = serve_ok(
        &mut stack,
        &admin(),
        &NetstackRequest::InterfaceList,
        &mut reply,
    );
    let (count, body) =
        decode_page_reply(&reply[..len], IF_NAME_LEN, NETSTACK_LIST_LIMIT_MAX).expect("page");
    assert_eq!(count, 2);
    assert_eq!(&body[..IF_NAME_LEN], &name("wan"));
    assert_eq!(&body[IF_NAME_LEN..], &name("lan0"));
}

#[test]
fn facts_page_reports_the_device_report() {
    let mut stack = managed_stack();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let request = NetstackRequest::InterfaceFacts {
        offset: 0,
        limit: 8,
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetInterfaceFactsRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 1);
    let record = NetInterfaceFactsRecord::from_bytes(body).expect("record");
    assert_eq!(record.name, name("wan"));
    assert_eq!(record.kind, NetIfKind::Ethernet);
    assert_eq!(record.mac, MAC_A.0);
    assert_eq!(record.mtu, 1500);
    assert_eq!(record.rx_queues, 1);
}

#[test]
fn counters_page_round_trips() {
    let mut stack = managed_stack();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    // Counters are a broker read (SYSINFO_INTROSPECT), paged like state.
    let request = NetstackRequest::InterfaceCounters {
        offset: 0,
        limit: 8,
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetInterfaceCountersRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 1);
    let record = NetInterfaceCountersRecord::from_bytes(body).expect("record");
    assert_eq!(record.name, name("wan"));
    assert_eq!(record.counters.rx_frames, 0);
    assert_eq!(record.counters.tx_frames, 0);
}

#[test]
fn rates_page_round_trips_and_a_fresh_interface_reports_zero() {
    let mut stack = managed_stack();
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    // Rates are a broker read (SYSINFO_INTROSPECT), paged like counters.
    let request = NetstackRequest::InterfaceRates {
        offset: 0,
        limit: 8,
        window: Duration64::from_secs(1),
    };
    let len = serve_ok(&mut stack, &broker(), &request, &mut reply);
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetInterfaceRatesRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 1);
    let record = NetInterfaceRatesRecord::from_bytes(body).expect("record");
    assert_eq!(record.name, name("wan"));
    // A single query on a just-created interface has no earlier baseline,
    // so it reports a zero window and zero rates rather than a fabricated
    // figure.
    assert_eq!(record.window, Duration64::ZERO);
    assert_eq!(record.rx_pps, 0);
    assert_eq!(record.tx_bps, 0);
}

#[test]
fn duplicate_interface_aliases_are_refused() {
    let mut stack = managed_stack();
    assert_eq!(
        stack.add_interface(name("wan"), facts(MAC_B), 0, t(0)),
        Err(Errno::AlreadyExists)
    );
}

// --- The socket service ---------------------------------------------

/// A caller holding `CAP_NET` **and** `CAP_NET_BIND_PRIVILEGED`, keyed to
/// process instance `proc_byte` so tests can model distinct principals.
/// The privileged-bind grant lets these tests bind well-known ports (e.g.
/// the echo port 7); the *denial* of an unprivileged bind is covered by
/// its own test with a bare `CAP_NET` caller.
fn net_caller(proc_byte: u8) -> Caller {
    let mut summary = CapabilitySummary::EMPTY;
    summary.insert(CapabilityId::NET);
    summary.insert(CapabilityId::NET_BIND_PRIVILEGED);
    Caller::new(
        Origin::new(
            TrustDomain::User,
            1000,
            100,
            u64::from(proc_byte),
            ProcId::from_raw([proc_byte; 16]),
            summary,
            tairix_abi::ORIGIN_CONSOLE_NONE,
        ),
        served(),
    )
}

/// A deterministic entropy source for ephemeral-port and sequence draws.
fn seeded_entropy() -> impl FnMut() -> u32 {
    let mut rng = tairix_fuzzseed::Prng::new(0xC0FF_EE00);
    move || rng.next_u32()
}

fn encode_request(request: &SocketRequest<'_>) -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    let len = request.encode(&mut buf).expect("encode request");
    buf.truncate(len);
    buf
}

fn v4_addr(a: u8, b: u8, c: u8, d: u8, port: u16) -> SocketAddr {
    let mut addr = [0u8; 16];
    addr[..4].copy_from_slice(&[a, b, c, d]);
    SocketAddr {
        family: NetAddrFamily::V4,
        addr,
        port,
    }
}

/// A `Netstack` with `wan` configured with `V4_A/24` (a connected route
/// covering `V4_B`) so socket sends have somewhere to go.
fn routed_stack() -> Netstack {
    let mut stack = managed_stack();
    stack
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(1))
        .expect("addr add");
    stack
}

#[test]
fn socket_open_requires_cap_net() {
    let mut svc = socket_service();
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    // A caller with only CAP_NET_ADMIN cannot open a socket.
    assert_eq!(
        svc.serve(
            &mut stack,
            &admin(),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(sink.ids(), vec![16_006], "the denial is audited");
    assert!(svc.is_empty());
}

#[test]
fn socket_open_and_bind_assigns_a_port() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];

    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("socket id");
    assert_eq!(svc.len(), 1);

    // Bind to an explicit port.
    let request = encode_request(&SocketRequest::Bind {
        socket: id,
        local: v4_addr(0, 0, 0, 0, 7000),
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("bind");
    assert_eq!(decode_bind_reply(&reply[..out.len]).expect("port"), 7000);

    // A second socket cannot take the same port (globally unique).
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5001,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open 2");
    let id2 = decode_socket_reply(&reply[..out.len]).expect("id2");
    let request = encode_request(&SocketRequest::Bind {
        socket: id2,
        local: v4_addr(0, 0, 0, 0, 7000),
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::AddressInUse)
    );
}

#[test]
fn socket_open_rejects_zero_delivery_port() {
    let mut svc = socket_service();
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0,
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::OutOfRange)
    );
}

/// Socket events are posted with this service's identity, so a socket may
/// only deliver to a port its opener drains.
#[test]
fn socket_open_refuses_a_delivery_port_the_caller_does_not_own() {
    let mut svc = socket_service();
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: FOREIGN_PORT,
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn a_handle_is_scoped_to_its_creating_principal() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    // A different principal cannot touch the handle: absent, not denied.
    let request = encode_request(&SocketRequest::Bind {
        socket: id,
        local: v4_addr(0, 0, 0, 0, 7000),
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(2),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::NotFound)
    );
}

/// A budget whose per-principal share is exactly `sockets` idle sockets'
/// worth.
///
/// The share is a sixteenth of the budget, and an unconnected stream socket
/// is committed to nothing beyond its own structure — so this is the
/// arithmetic under test rather than a figure copied into the test.
fn budget_for_idle_sockets(sockets: u64) -> u64 {
    16 * sockets * PER_SOCKET_OVERHEAD
}

/// An open request for a socket committed to nothing but its own structure.
fn idle_socket_request() -> alloc::vec::Vec<u8> {
    encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Stream,
        deliver_port: 0x5000,
    })
}

#[test]
fn a_principals_share_is_bounded_in_bytes_not_in_sockets() {
    // Sized so one principal's share holds exactly eight idle sockets.
    let mut svc = socket_service();
    let mut stack = managed_stack();
    stack.apply_settings(settings_with_budget(budget_for_idle_sockets(8)), t(1));
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = idle_socket_request();
    let mut open = |svc: &mut SocketService, stack: &mut Netstack, who: u8| {
        svc.serve(
            stack,
            &net_caller(who),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
    };
    for _ in 0..8 {
        open(&mut svc, &mut stack, 1).expect("open within the principal's share");
    }
    // The refusal at the bound is unchanged: a typed `LimitExceeded`.
    assert_eq!(open(&mut svc, &mut stack, 1), Err(Errno::LimitExceeded));
    // A different principal still has its own share.
    open(&mut svc, &mut stack, 2).expect("other principal unaffected");
}

#[test]
fn the_same_budget_carries_many_idle_sockets_or_few_busy_ones() {
    // The claim the byte budget is built on, and the one a socket count
    // cannot make: what a principal may hold depends on what its sockets are
    // committed to, not on how many there are. One budget, two workloads.
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 256];
    let share = 16 * u64::try_from(MIN_CONNECTION_BUFFER_BYTES).expect("fits");
    let budget = 16 * share;
    let open = idle_socket_request();

    let mut idle = socket_service();
    let mut stack = managed_stack();
    stack.apply_settings(settings_with_budget(budget), t(1));
    let mut idle_count = 0u32;
    while idle
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(2),
        )
        .is_ok()
    {
        idle_count += 1;
    }
    assert_eq!(
        u64::from(idle_count),
        share / PER_SOCKET_OVERHEAD,
        "an idle socket costs its structure and nothing else"
    );

    // The same budget spent on connections, each committed to a send and two
    // receive buffers' worth: far fewer fit, and the stack says so rather
    // than admitting sockets whose buffers it could not afford.
    let mut busy = socket_service();
    let mut stack = routed_stack();
    stack.apply_settings(settings_with_budget(budget), t(1));
    let mut busy_count = 0u32;
    for i in 0..idle_count {
        let Ok(out) = busy.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(2),
        ) else {
            break;
        };
        let id = decode_socket_reply(&reply[..out.len]).expect("socket id");
        let connect = encode_request(&SocketRequest::Connect {
            socket: id,
            peer: v4_addr(10, 0, 2, 9, 9000 + u16::try_from(i % 5000).expect("fits")),
            interface: None,
        });
        if busy
            .serve(
                &mut stack,
                &net_caller(1),
                &sink,
                &mut ent,
                &connect,
                &mut reply,
                t(2),
            )
            .is_err()
        {
            break;
        }
        busy_count += 1;
    }
    assert!(busy_count >= 1, "at least one connection is affordable");
    assert!(
        idle_count > 100 * busy_count,
        "{idle_count} idle against {busy_count} connected"
    );
}

#[test]
fn a_connections_windows_are_sized_from_what_the_share_has_left() {
    // The ceilings handed out cannot sum past the share, which is what makes
    // the budget hold without clawing a buffer back: each connection is
    // given a quarter of what remains, capped at the speculation ceiling,
    // and refused outright once too little is left to work over.
    let mut svc = socket_service();
    let mut stack = routed_stack();
    stack.apply_settings(settings_with_budget(16 * 4 * 1024 * 1024), t(1));
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 256];
    let open = idle_socket_request();
    let share = stack.settings().socket_bytes_per_principal();
    let who = net_caller(1).origin().proc_id();
    let mut windows = alloc::vec::Vec::new();
    for i in 0..512u16 {
        let Ok(out) = svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(2),
        ) else {
            break;
        };
        let id = decode_socket_reply(&reply[..out.len]).expect("socket id");
        let connect = encode_request(&SocketRequest::Connect {
            socket: id,
            peer: v4_addr(10, 0, 2, 9, 9000 + i),
            interface: None,
        });
        if svc
            .serve(
                &mut stack,
                &net_caller(1),
                &sink,
                &mut ent,
                &connect,
                &mut reply,
                t(2),
            )
            .is_err()
        {
            break;
        }
        windows.push(svc.send_window_of(id).expect("a connected stream"));
        // The invariant the whole design rests on, checked at every step.
        assert!(
            svc.charged_to(who) <= share,
            "charged {} against a share of {share}",
            svc.charged_to(who)
        );
    }
    assert!(windows.len() > 2, "several connections were admitted");
    assert_eq!(
        windows[0], MAX_CONNECTION_BUFFER_BYTES,
        "the first is capped by the speculation ceiling, not by the share"
    );
    for pair in windows.windows(2) {
        assert!(
            pair[1] <= pair[0],
            "each later connection gets no more than the one before: {pair:?}"
        );
    }
    assert!(
        *windows.last().expect("non-empty") >= MIN_CONNECTION_BUFFER_BYTES,
        "no connection is admitted below the workable floor"
    );
}

#[test]
fn the_budget_bounds_the_whole_stack_across_principals() {
    // A budget with room for one idle socket per principal share: the
    // seventeenth principal meets the stack-wide budget rather than its own
    // share, which no per-principal check would have caught.
    let mut svc = socket_service();
    let mut stack = managed_stack();
    stack.apply_settings(settings_with_budget(budget_for_idle_sockets(1)), t(1));
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = idle_socket_request();
    let mut admitted = 0u8;
    for who in 1..=17u8 {
        if svc
            .serve(
                &mut stack,
                &net_caller(who),
                &sink,
                &mut ent,
                &request,
                &mut reply,
                t(2),
            )
            .is_ok()
        {
            admitted += 1;
        }
    }
    assert!(admitted >= 1, "the stack serves somebody");
    assert_eq!(
        usize::from(admitted),
        svc.len(),
        "every one is in the table"
    );
    // Fewer than the sockets' own charges alone would allow: the table and
    // index containers hold spare slots and growth headroom that no socket
    // asked for, and the budget is the stack's real memory, so that is
    // charged too.
    let naive = budget_for_idle_sockets(1) / PER_SOCKET_OVERHEAD;
    assert!(
        u64::from(admitted) < naive,
        "{admitted} admitted where the charges alone would allow {naive}"
    );
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(200),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::LimitExceeded)
    );

    // Raising the budget admits more at once: the bound is the live
    // delivered policy, never a figure frozen when the table was built.
    stack.apply_settings(settings_with_budget(budget_for_idle_sockets(64)), t(3));
    svc.serve(
        &mut stack,
        &net_caller(200),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(4),
    )
    .expect("a raised budget takes effect at once");
}

#[test]
fn enough_principals_cannot_jointly_outgrow_the_stack_budget() {
    // A share bounds one principal and sixteen shares come to the budget,
    // but a share does not shrink as others fill — so without bounding every
    // ceiling by what the *stack* has left too, enough principals each
    // taking their own share would together pass it.
    let mut svc = socket_service();
    let mut stack = routed_stack();
    stack.apply_settings(settings_with_budget(16 * 1024 * 1024), t(1));
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 256];
    let open = idle_socket_request();
    let budget = stack.settings().socket_budget_bytes;

    // Sixty-four distinct principals, far more than the sixteen the share
    // divides the budget among, each opening and connecting one stream.
    for who in 1..=64u8 {
        let Ok(out) = svc.serve(
            &mut stack,
            &net_caller(who),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(2),
        ) else {
            continue;
        };
        let id = decode_socket_reply(&reply[..out.len]).expect("socket id");
        let connect = encode_request(&SocketRequest::Connect {
            socket: id,
            peer: v4_addr(10, 0, 2, 9, 9000 + u16::from(who)),
            interface: None,
        });
        let _ = svc.serve(
            &mut stack,
            &net_caller(who),
            &sink,
            &mut ent,
            &connect,
            &mut reply,
            t(2),
        );
        assert!(
            svc.committed_bytes() <= budget,
            "committed {} against a budget of {budget} after principal {who}",
            svc.committed_bytes()
        );
    }
    assert!(svc.len() > 1, "the stack served more than one principal");
}

#[test]
fn closing_a_socket_returns_its_bytes_to_the_share() {
    // Accounting that only ever grew would turn a busy-then-idle principal
    // into a permanently exhausted one.
    let mut svc = socket_service();
    let mut stack = managed_stack();
    stack.apply_settings(settings_with_budget(budget_for_idle_sockets(4)), t(1));
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 256];
    let open = idle_socket_request();
    let who = net_caller(1).origin().proc_id();
    let mut ids = alloc::vec::Vec::new();
    for _ in 0..4 {
        let out = svc
            .serve(
                &mut stack,
                &net_caller(1),
                &sink,
                &mut ent,
                &open,
                &mut reply,
                t(2),
            )
            .expect("within the share");
        ids.push(decode_socket_reply(&reply[..out.len]).expect("socket id"));
    }
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(2)
        ),
        Err(Errno::LimitExceeded)
    );
    for id in &ids {
        let close = encode_request(&SocketRequest::Close { socket: *id });
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &close,
            &mut reply,
            t(3),
        )
        .expect("close");
    }
    assert_eq!(svc.charged_to(who), 0, "nothing is still charged");
    for _ in 0..4 {
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &open,
            &mut reply,
            t(4),
        )
        .expect("the closed sockets' bytes came back");
    }
}

#[test]
fn unicast_send_originates_frames() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    // Send to V4_B (on-link); the engine parks on ARP and emits the
    // resolution frame now, so `tx` is non-empty on `wan`.
    let request = encode_request(&SocketRequest::Send {
        socket: id,
        dest: Some(v4_addr(10, 0, 2, 2, 7)),
        interface: None,
        payload: b"hello",
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("send");
    assert_eq!(out.tx.len(), 1, "one interface carried it");
    assert_eq!(out.tx[0].0, name("wan"));
    assert!(!out.tx[0].1.is_empty(), "ARP request emitted");
}

#[test]
fn send_without_a_peer_or_dest_is_not_connected() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    let request = encode_request(&SocketRequest::Send {
        socket: id,
        dest: None,
        interface: None,
        payload: b"x",
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::NotConnected)
    );
}

#[test]
fn inbound_datagram_is_delivered_to_the_bound_socket() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    // Open + bind port 7 for delivery port 0x5000.
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    let request = encode_request(&SocketRequest::Bind {
        socket: id,
        local: v4_addr(0, 0, 0, 0, 7),
    });
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("bind");

    let event = StackEvent::UdpDatagram {
        source: IpAddr::V4(V4_B),
        destination: IpAddr::V4(V4_A),
        source_port: 40000,
        destination_port: 7,
        source_on_link: true,
        payload: b"payload".to_vec(),
    };
    let deliveries = svc.deliver(&event, name("eth0"), t(5));
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].deliver_port, 0x5000);
    let parsed = tairix_abi::net::SocketDatagram::parse(&deliveries[0].datagram).expect("datagram");
    assert_eq!(parsed.socket, id);
    assert_eq!(
        parsed.received_at,
        t(5),
        "stamped when the stack took it from its interface"
    );
    assert_eq!(parsed.source.port, 40000);
    assert_eq!(parsed.payload, b"payload");
    // The arrival interface and the stack's on-link verdict reach the
    // client exactly as the pump recorded them.
    assert_eq!(parsed.interface, name("eth0"));
    assert!(parsed.source_on_link);
    let off_link = StackEvent::UdpDatagram {
        source: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 50)),
        destination: IpAddr::V4(V4_A),
        source_port: 40000,
        destination_port: 7,
        source_on_link: false,
        payload: b"payload".to_vec(),
    };
    let deliveries = svc.deliver(&off_link, name("bond0"), t(0));
    let parsed = tairix_abi::net::SocketDatagram::parse(&deliveries[0].datagram).expect("datagram");
    assert_eq!(parsed.interface, name("bond0"));
    assert!(!parsed.source_on_link);

    // A datagram to an unbound port reaches no socket.
    let other = StackEvent::UdpDatagram {
        source: IpAddr::V4(V4_B),
        destination: IpAddr::V4(V4_A),
        source_port: 40000,
        destination_port: 9,
        source_on_link: true,
        payload: b"x".to_vec(),
    };
    assert!(svc.deliver(&other, name("eth0"), t(0)).is_empty());
}

/// A caller holding `CAP_NET` **and** `CAP_NET_RAW` (plus the privileged
/// bind grant), keyed to process instance `proc_byte` — the authority
/// required to open an ICMP echo socket (the `ping` path).
fn raw_caller(proc_byte: u8) -> Caller {
    let mut summary = CapabilitySummary::EMPTY;
    summary.insert(CapabilityId::NET);
    summary.insert(CapabilityId::NET_RAW);
    summary.insert(CapabilityId::NET_BIND_PRIVILEGED);
    Caller::new(
        Origin::new(
            TrustDomain::User,
            1000,
            100,
            u64::from(proc_byte),
            ProcId::from_raw([proc_byte; 16]),
            summary,
            tairix_abi::ORIGIN_CONSOLE_NONE,
        ),
        served(),
    )
}

#[test]
fn icmp_echo_socket_open_requires_cap_net_raw() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::IcmpEcho,
        deliver_port: 0x6000,
    });
    // A CAP_NET caller without CAP_NET_RAW cannot open an echo socket.
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::PermissionDenied)
    );
    assert!(svc.is_empty());
    // With CAP_NET_RAW the same open succeeds.
    svc.serve(
        &mut stack,
        &raw_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("open echo socket");
    assert_eq!(svc.len(), 1);
}

/// An ICMP echo socket delivering to port 0x6000, connected to `V4_B`: its
/// handle and its stack-assigned identifier.
fn connected_echo_socket(svc: &mut SocketService, stack: &mut Netstack) -> (SocketId, u16) {
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::IcmpEcho,
        deliver_port: 0x6000,
    });
    let out = svc
        .serve(
            stack,
            &raw_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    // An echo peer carries no port.
    let request = encode_request(&SocketRequest::Connect {
        socket: id,
        peer: v4_addr(10, 0, 2, 2, 0),
        interface: None,
    });
    svc.serve(
        stack,
        &raw_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("connect");
    // The stack-assigned identifier is the socket's local id, observable
    // through the listing record.
    let identifier = svc.socket_records(0, 8)[0].local_port;
    assert_ne!(identifier, 0);
    (id, identifier)
}

/// A program that opens sockets, and probes what nothing routes to, is told
/// so itself: neither is worth a record to whoever reads the log.
#[test]
fn opening_and_an_unroutable_probe_write_no_record() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let open = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::IcmpEcho,
        deliver_port: 0x6000,
    });
    let mut serve = |request: &[u8], reply: &mut [u8]| {
        svc.serve(
            &mut stack,
            &raw_caller(1),
            &sink,
            &mut ent,
            request,
            reply,
            t(2),
        )
        .map(|served| served.len)
    };
    let len = serve(&open, &mut reply).expect("open");
    let socket = decode_socket_reply(&reply[..len]).expect("id");
    let unroutable = encode_request(&SocketRequest::SendEcho {
        socket,
        dest: Some(v4_addr(192, 0, 2, 9, 0)),
        interface: None,
        sequence: 1,
        hop_limit: None,
        payload: b"probe",
    });
    assert_eq!(
        serve(&unroutable, &mut reply),
        Err(Errno::NetworkUnreachable)
    );
    assert!(sink.ids().is_empty(), "{:?}", sink.ids());
}

/// A datagram socket's connect says whether anything reaches the peer, which
/// is how a resolver tells a usable address from one of a family the network
/// does not route. A multicast peer and an echo target are judged at the send.
#[test]
fn a_datagram_connect_is_refused_a_peer_nothing_reaches() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut connect = |family, sock_type, addr: [u8; 16], port| {
        let mut serve = |request: SocketRequest<'_>| {
            let mut reply = [0u8; 64];
            svc.serve(
                &mut stack,
                &raw_caller(1),
                &sink,
                &mut ent,
                &encode_request(&request),
                &mut reply,
                t(2),
            )
            .map(|served| reply[..served.len].to_vec())
        };
        let opened = serve(SocketRequest::Socket {
            family,
            sock_type,
            deliver_port: 0x6000,
        })
        .expect("open");
        let socket = decode_socket_reply(&opened).expect("id");
        serve(SocketRequest::Connect {
            socket,
            peer: SocketAddr { family, addr, port },
            interface: None,
        })
        .map(drop)
    };
    let v4 = |a, b, c, d| v4_addr(a, b, c, d, 0).addr;
    let mut global = [0u8; 16];
    global[..4].copy_from_slice(&[0x20, 0x01, 0x0d, 0xb8]);
    let (udp, echo) = (SocketType::Datagram, SocketType::IcmpEcho);
    for (family, sock_type, addr, port, expected) in [
        (NetAddrFamily::V4, udp, v4(10, 0, 2, 2), 53, Ok(())),
        (
            NetAddrFamily::V4,
            udp,
            v4(192, 0, 2, 9),
            53,
            Err(Errno::NetworkUnreachable),
        ),
        (
            NetAddrFamily::V6,
            udp,
            global,
            53,
            Err(Errno::NetworkUnreachable),
        ),
        (NetAddrFamily::V4, udp, v4(239, 1, 1, 1), 53, Ok(())),
        (NetAddrFamily::V4, echo, v4(192, 0, 2, 9), 0, Ok(())),
    ] {
        assert_eq!(connect(family, sock_type, addr, port), expected, "{addr:?}");
    }
}

/// A link-local peer two links could carry is accepted: each send names its
/// link.
#[test]
fn a_datagram_connect_takes_a_link_local_peer_two_links_share() {
    let mut stack = two_link_local_stack();
    let mut addr = [0u8; 16];
    addr[..2].copy_from_slice(&[0xfe, 0x80]);
    addr[8..].copy_from_slice(&NEIGHBOUR_IID);
    let dest = tairix_abi::net_ipc::ip_from_parts(NetAddrFamily::V6, addr);
    assert_eq!(
        stack.egress_mss_for(dest, None, t(20)),
        Err(Errno::OutOfRange),
        "ambiguous without a link"
    );
    assert!(stack.reaches(dest, t(20)));
}

/// A refusal is recorded with the error the caller was given, so a reader
/// can tell an exhausted budget from a misused socket.
#[test]
fn a_refusal_is_recorded_with_its_error() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let open = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: FOREIGN_PORT,
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &raw_caller(1),
            &sink,
            &mut seeded_entropy(),
            &open,
            &mut [0u8; 64],
            t(2),
        )
        .map(|served| served.len),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        *sink.events.borrow(),
        [(Level::Warn, crate::events::SOCKET_REFUSED)]
    );
    assert_eq!(*sink.errors.borrow(), [Errno::PermissionDenied]);
}

/// Whoever can reach the machine sets how often it is pinged, so the log
/// takes a record per doubling, not one per ping.
#[test]
fn a_flood_of_pings_is_recorded_as_its_total_doubles() {
    let mut stack = routed_stack();
    let recorded: Vec<u64> = (0..1_000).filter_map(|_| stack.echo_served()).collect();
    assert_eq!(recorded, [1, 2, 4, 8, 16, 32, 64, 128, 256, 512]);
}

#[test]
fn echo_request_is_originated_and_the_reply_is_delivered() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let (id, identifier) = connected_echo_socket(&mut svc, &mut stack);
    // Send an echo request (sequence 1) to the connected peer.
    let request = encode_request(&SocketRequest::SendEcho {
        socket: id,
        dest: None,
        interface: None,
        sequence: 1,
        hop_limit: None,
        payload: b"ping",
    });
    let out = svc
        .serve(
            &mut stack,
            &raw_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("send_echo");
    decode_status_reply(&reply[..out.len]).expect("echo accepted");
    assert!(!out.tx.is_empty(), "the echo request produced frames");

    // A matching reply is delivered as a SocketEcho on the bound port,
    // carrying the TTL it arrived with.
    let event = StackEvent::EchoReply {
        source: IpAddr::V4(V4_B),
        identifier,
        sequence: 1,
        hop_limit: 57,
        payload: b"ping".to_vec(),
    };
    let deliveries = svc.deliver(&event, name("eth0"), t(0));
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].deliver_port, 0x6000);
    let echo = tairix_abi::net::SocketEcho::parse(&deliveries[0].datagram).expect("echo");
    assert_eq!(echo.socket, id);
    assert_eq!(echo.sequence, 1);
    assert_eq!(echo.reply_hop_limit, core::num::NonZeroU8::new(57));
    assert_eq!(echo.payload, b"ping");
    assert_eq!(echo.source.family, NetAddrFamily::V4);
    assert_eq!(&echo.source.addr[..4], &[10, 0, 2, 2]);

    // A reply bearing a different identifier reaches no socket.
    let stray = StackEvent::EchoReply {
        source: IpAddr::V4(V4_B),
        identifier: identifier ^ 0x1,
        sequence: 1,
        hop_limit: 64,
        payload: b"ping".to_vec(),
    };
    assert!(svc.deliver(&stray, name("eth0"), t(0)).is_empty());

    // A reply from a different source than the connected peer is filtered.
    let wrong_peer = StackEvent::EchoReply {
        source: IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)),
        identifier,
        sequence: 1,
        hop_limit: 64,
        payload: b"ping".to_vec(),
    };
    assert!(svc.deliver(&wrong_peer, name("eth0"), t(0)).is_empty());
}

#[test]
fn an_echo_error_reaches_only_the_socket_whose_request_it_quotes() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let (_, identifier) = connected_echo_socket(&mut svc, &mut stack);

    // A router's error about a request to the connected peer reaches the
    // socket, naming the router, with no payload.
    let router = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 1));
    let error = |destination: IpAddr, identifier: u16, kind: IcmpErrorKind| StackEvent::EchoError {
        reporter: router,
        destination,
        identifier,
        sequence: 4,
        kind,
    };
    let deliveries = svc.deliver(
        &error(
            IpAddr::V4(V4_B),
            identifier,
            IcmpErrorKind::TimeExceeded { code: 0 },
        ),
        name("eth0"),
        t(0),
    );
    assert_eq!(deliveries.len(), 1);
    let echo = tairix_abi::net::SocketEcho::parse(&deliveries[0].datagram).expect("echo");
    assert_eq!(echo.outcome, EchoOutcome::HopLimitExceeded);
    assert_eq!(echo.sequence, 4);
    assert_eq!(&echo.source.addr[..4], &[10, 0, 2, 1]);
    assert!(echo.payload.is_empty());

    let unreachable = svc.deliver(
        &error(
            IpAddr::V4(V4_B),
            identifier,
            IcmpErrorKind::DestinationUnreachable { code: 3 },
        ),
        name("eth0"),
        t(0),
    );
    let echo = tairix_abi::net::SocketEcho::parse(&unreachable[0].datagram).expect("echo");
    assert_eq!(echo.outcome, EchoOutcome::Unreachable { code: 3 });

    // Nothing reaches the socket from an error about another destination, a
    // foreign identifier, or a reassembly timeout, which no probe causes.
    for stray in [
        error(
            IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)),
            identifier,
            IcmpErrorKind::TimeExceeded { code: 0 },
        ),
        error(
            IpAddr::V4(V4_B),
            identifier ^ 0x1,
            IcmpErrorKind::TimeExceeded { code: 0 },
        ),
        error(
            IpAddr::V4(V4_B),
            identifier,
            IcmpErrorKind::TimeExceeded { code: 1 },
        ),
    ] {
        assert!(svc.deliver(&stray, name("eth0"), t(0)).is_empty());
    }
}

#[test]
fn echo_send_on_an_unconnected_socket_without_dest_is_refused() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::IcmpEcho,
        deliver_port: 0x6000,
    });
    let out = svc
        .serve(
            &mut stack,
            &raw_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    let request = encode_request(&SocketRequest::SendEcho {
        socket: id,
        dest: None,
        interface: None,
        sequence: 1,
        hop_limit: None,
        payload: b"ping",
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &raw_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2)
        ),
        Err(Errno::NotConnected)
    );
}

#[test]
fn a_connected_socket_only_receives_from_its_peer() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    let request = encode_request(&SocketRequest::Bind {
        socket: id,
        local: v4_addr(0, 0, 0, 0, 7),
    });
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("bind");
    let request = encode_request(&SocketRequest::Connect {
        socket: id,
        peer: v4_addr(10, 0, 2, 2, 40000),
        interface: None,
    });
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("connect");

    // From the connected peer: delivered.
    let from_peer = StackEvent::UdpDatagram {
        source: IpAddr::V4(V4_B),
        destination: IpAddr::V4(V4_A),
        source_port: 40000,
        destination_port: 7,
        source_on_link: true,
        payload: b"ok".to_vec(),
    };
    assert_eq!(svc.deliver(&from_peer, name("eth0"), t(0)).len(), 1);
    // From a stranger: dropped.
    let from_other = StackEvent::UdpDatagram {
        source: IpAddr::V4(Ipv4Addr::new(10, 0, 2, 9)),
        destination: IpAddr::V4(V4_A),
        source_port: 40000,
        destination_port: 7,
        source_on_link: true,
        payload: b"no".to_vec(),
    };
    assert!(svc.deliver(&from_other, name("eth0"), t(0)).is_empty());
}

#[test]
fn multicast_join_gates_group_delivery() {
    const GROUP: Ipv4Addr = Ipv4Addr::new(239, 1, 2, 3);
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    let request = encode_request(&SocketRequest::Bind {
        socket: id,
        local: v4_addr(0, 0, 0, 0, 7000),
    });
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &request,
        &mut reply,
        t(2),
    )
    .expect("bind");

    let event = StackEvent::UdpDatagram {
        source: IpAddr::V4(V4_B),
        destination: IpAddr::V4(GROUP),
        source_port: 5000,
        destination_port: 7000,
        source_on_link: true,
        payload: b"m".to_vec(),
    };
    // Not joined: no delivery even though the port matches.
    assert!(svc.deliver(&event, name("eth0"), t(0)).is_empty());
    // Join, then it is delivered; the join emitted an IGMP report.
    let request = encode_request(&SocketRequest::JoinMulticast {
        socket: id,
        group: local_group(GROUP),
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &request,
            &mut reply,
            t(2),
        )
        .expect("join");
    assert!(!out.tx.is_empty(), "IGMP report emitted on join");
    assert_eq!(svc.deliver(&event, name("eth0"), t(0)).len(), 1);
}

fn local_group(addr: Ipv4Addr) -> SocketAddr {
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&addr.octets());
    SocketAddr {
        family: NetAddrFamily::V4,
        addr: bytes,
        port: 0,
    }
}

/// Open a socket of `sock_type` for `who`, returning its handle.
fn open_socket(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    sock_type: SocketType,
) -> Result<u32, Errno> {
    open_in(svc, stack, who, NetAddrFamily::V4, sock_type)
}

/// Open a socket of `family`.
fn open_in(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    family: NetAddrFamily,
    sock_type: SocketType,
) -> Result<u32, Errno> {
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family,
        sock_type,
        deliver_port: 0x5000,
    });
    let out = svc.serve(stack, who, &sink, &mut ent, &request, &mut reply, t(2))?;
    decode_socket_reply(&reply[..out.len])
}

/// Serve one already-built request for `who`, discarding the reply frame.
fn serve_req(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    request: &SocketRequest<'_>,
) -> Result<(), Errno> {
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let bytes = encode_request(request);
    svc.serve(stack, who, &sink, &mut ent, &bytes, &mut reply, t(2))
        .map(|_| ())
}

#[test]
fn binding_a_privileged_port_requires_the_capability() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    // A bare CAP_NET principal; `caller` keys every summary to one ProcId,
    // so the privileged caller below owns the same socket.
    let bare = caller(&[CapabilityId::NET]);
    let id = open_socket(&mut svc, &mut stack, &bare, SocketType::Stream).expect("open");

    // Binding a well-known port without CAP_NET_BIND_PRIVILEGED is denied.
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &bare,
            &SocketRequest::Bind {
                socket: id,
                local: v4_addr(0, 0, 0, 0, 80),
            },
        ),
        Err(Errno::PermissionDenied),
    );
    // An ephemeral (port 0) bind is never privileged.
    serve_req(
        &mut svc,
        &mut stack,
        &bare,
        &SocketRequest::Bind {
            socket: id,
            local: v4_addr(0, 0, 0, 0, 0),
        },
    )
    .expect("ephemeral bind is unprivileged");

    // The same well-known bind succeeds for a principal holding the cap.
    let privd = caller(&[CapabilityId::NET, CapabilityId::NET_BIND_PRIVILEGED]);
    let id2 = open_socket(&mut svc, &mut stack, &privd, SocketType::Stream).expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &privd,
        &SocketRequest::Bind {
            socket: id2,
            local: v4_addr(0, 0, 0, 0, 80),
        },
    )
    .expect("privileged bind allowed with the capability");
}

/// The stack-wide defence counters must be monotonic: closing a listener
/// folds its totals into the stack's, so a flood that ended with its
/// target socket closing stays visible instead of vanishing from the count.
#[test]
fn defence_counters_survive_a_listener_close() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller(1);

    // No listeners yet: every counter reads zero, not an error.
    assert_eq!(
        svc.defence_counters(),
        tairix_abi::net_ipc::NetStackDefenceCounters::default()
    );

    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open st");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8090),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: st },
    )
    .expect("listen");

    // Drive one handshake so the listener has a non-zero total to keep.
    let secret = test_cookie_secret();
    let mut client = Tcb::connect(TcpConfig::default(), 51000, 8090, 0x1234, t(2));
    let mut seen = 0u64;
    for _ in 0..8 {
        let mut segments = Vec::new();
        client.poll_transmit(t(2), &mut Vec::new(), |seg| {
            let mut buf = vec![0u8; 128 + seg.payload.len()];
            let pseudo = Pseudo::V4 {
                source: V4_B,
                destination: V4_A,
            };
            let n = tairix_net::tcp::write(pseudo, &seg.meta, seg.payload, &mut buf)
                .expect("serialise");
            buf.truncate(n);
            segments.push(buf);
            true
        });
        if segments.is_empty() {
            break;
        }
        for frame in &segments {
            let io = svc.on_tcp_segment(
                &mut stack,
                name("wan"),
                IpAddr::V4(V4_B),
                IpAddr::V4(V4_A),
                tairix_net::addr::Ecn::NotEct,
                frame,
                t(2),
                &secret,
            );
            let _ = io;
        }
        seen = svc.defence_counters().half_open_started;
        // Feed whatever the listener answered back to the client.
        for (_iface, frames) in &svc.advance_streams(&mut stack, t(2)).tx {
            let _ = frames;
        }
    }
    assert!(
        seen > 0,
        "the listener recorded the inbound SYN it opened state for"
    );
    let before = svc.defence_counters();

    // Closing the listener must not lose its totals.
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Close { socket: st },
    )
    .expect("close listener");
    assert_eq!(
        svc.defence_counters(),
        before,
        "a closed listener's defence totals are retained by the stack"
    );
}

/// The SYN-flood brake is audited **once per listener**, on the transition:
/// a flood must not turn the audit log into its own amplifier.
#[test]
fn cookies_engaged_is_reported_once_per_listener() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller(1);
    let secret = test_cookie_secret();

    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open st");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8100),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: st },
    )
    .expect("listen");

    // Feed bare SYNs from distinct source ports until the bounded backlog
    // overflows and the listener falls back to cookies.
    let mut engaged_reports = 0usize;
    let mut cookies_seen = false;
    // Take the bound from the engine's own default so the two cannot drift.
    let backlog = tairix_net::tcp::listen::ListenConfig::default().max_half_open;
    for port in 0..(backlog + 8) {
        let source_port = 40_000u16.wrapping_add(u16::try_from(port).unwrap_or(0));
        let io = feed_bare_syn(&mut svc, &mut stack, source_port, 8100, &secret);
        if io {
            engaged_reports += 1;
        }
        if svc.defence_counters().syn_cookies_sent > 0 {
            cookies_seen = true;
        }
    }

    assert!(cookies_seen, "the backlog overflowed into the cookie path");
    assert_eq!(
        engaged_reports, 1,
        "the brake is audited once, not once per flooded SYN"
    );
}

/// Deliver one bare SYN to the listener on `dst_port`, returning whether the
/// service reported the cookie brake engaging on this pass.
fn feed_bare_syn(
    svc: &mut SocketService,
    stack: &mut Netstack,
    source_port: u16,
    dst_port: u16,
    secret: &crate::CryptoCookieSecret,
) -> bool {
    let meta = tairix_net::tcp::TcpSegmentMeta {
        source_port,
        destination_port: dst_port,
        seq: tairix_net::tcp::SeqNumber::new(0x1000 + u32::from(source_port)),
        ack: tairix_net::tcp::SeqNumber::new(0),
        flags: tairix_net::tcp::TcpFlags::SYN,
        window: 1024,
        urgent: 0,
        options: tairix_net::tcp::TcpOptions::default(),
    };
    let pseudo = Pseudo::V4 {
        source: V4_B,
        destination: V4_A,
    };
    let mut buf = vec![0u8; 128];
    let n = tairix_net::tcp::write(pseudo, &meta, &[], &mut buf).expect("serialise SYN");
    buf.truncate(n);
    svc.on_tcp_segment(
        stack,
        name("wan"),
        IpAddr::V4(V4_B),
        IpAddr::V4(V4_A),
        tairix_net::addr::Ecn::NotEct,
        &buf,
        t(2),
        secret,
    )
    .cookies_engaged
}

#[test]
fn listen_requires_a_bound_stream_socket() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller(1);

    // A datagram socket cannot listen.
    let dg = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open dg");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Listen { socket: dg }
        ),
        Err(Errno::OutOfRange),
    );

    // An unbound stream socket cannot listen.
    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open st");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Listen { socket: st }
        ),
        Err(Errno::AddressUnavailable),
    );

    // Bound, it listens; a second listen is refused (no longer a stream).
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8080),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: st },
    )
    .expect("listen");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Listen { socket: st }
        ),
        Err(Errno::OutOfRange),
    );
}

/// A half-close is a FIN, so only a *connected stream* socket has one to
/// send. Every other socket kind is refused with the typed error its role
/// implies, never silently accepted.
#[test]
fn shutdown_requires_a_connected_stream_socket() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = raw_caller(1);

    // A datagram socket has no half-close: wrong kind of socket.
    let dg = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open dg");
    // An echo socket likewise.
    let echo = open_socket(&mut svc, &mut stack, &who, SocketType::IcmpEcho).expect("open echo");
    for socket in [dg, echo] {
        assert_eq!(
            serve_req(
                &mut svc,
                &mut stack,
                &who,
                &SocketRequest::Shutdown {
                    socket,
                    how: ShutdownHow::Write,
                }
            ),
            Err(Errno::OutOfRange),
        );
    }

    // A stream socket that has never connected has no connection yet.
    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open st");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Shutdown {
                socket: st,
                how: ShutdownHow::Write,
            }
        ),
        Err(Errno::NotConnected),
    );

    // Nor does a listener: it demultiplexes connections, it is not one.
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8081),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: st },
    )
    .expect("listen");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Shutdown {
                socket: st,
                how: ShutdownHow::Read,
            }
        ),
        Err(Errno::NotConnected),
    );
}

#[test]
fn accept_without_a_ready_connection_would_block() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller(1);
    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8080),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: st },
    )
    .expect("listen");
    // Nothing has connected: accept is the retryable WouldBlock, not an error.
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Accept {
                socket: st,
                deliver_port: 0x6000,
            },
        ),
        Err(Errno::WouldBlock),
    );
    // Accept on a non-listening socket is refused.
    let dg = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open dg");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Accept {
                socket: dg,
                deliver_port: 0x6000,
            },
        ),
        Err(Errno::OutOfRange),
    );
}

// --- NetChannelClient ↔ NetChannelServer round-trip -----------------
//
// The cross-process `netchan-v1` control plane, proven in-process: the
// real `NetChannelClient` drives the real driver-side `NetChannelServer`
// over a loopback transport. In production the client's region and the
// driver's mapping alias one shm region; the host mock keeps a single
// region owned by the server rig and treats it as that shared truth, so a
// frame written on the stack side crosses the ring, through the device,
// and back — exactly what the two-process QEMU vertical exercises over a
// live kernel.

use crate::channel::NetChannelClient;
use alloc::rc::Rc;
use tairix_abi::driver::net_channel::NetChannelRequest;
use tairix_netchan::NetChannelServer;

/// The stack's first notify port, as it would `port_bind` it.
const NOTIFY_ENDPOINT: u64 =
    tairix_abi::driver::net_channel::notify_endpoint_for(STACK_ORIGIN.pid(), 0).expect("a slot");

/// The stack's attested origin, as the driver's serve loop reads it.
const STACK_ORIGIN: Origin = Origin::new(
    TrustDomain::User,
    tairix_abi::system_account::NETSTACK_UID,
    tairix_abi::system_account::NETSTACK_UID,
    1,
    ProcId::from_raw([0x14; 16]),
    CapabilitySummary::EMPTY,
    0,
);

/// An echo device: every frame the stack queues on TX is handed straight
/// back on RX, so one service call round-trips a raw frame through the
/// driver-side rings.
struct EchoNet;

impl Net for EchoNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let mut report = ServiceReport::default();
        let mut frame = vec![0u8; GEOMETRY.tx_slot_capacity() as usize];
        loop {
            match rings.tx.pop(ATTACHED, &mut frame) {
                Ok(Some(len)) => {
                    report.transmitted += 1;
                    let rx0 = rings.rx_ring(0).map_err(|_| DriverError::BadMagic)?;
                    match rx0.push(ATTACHED, &frame[..len]) {
                        Ok(()) => report.record_delivered(),
                        Err(Errno::NoSpace) => {
                            report.rx_ring_full = true;
                            break;
                        }
                        Err(_) => return Err(DriverError::BadMagic),
                    }
                }
                Ok(None) => break,
                Err(Errno::LengthOutOfRange) => {}
                Err(_) => return Err(DriverError::BadMagic),
            }
        }
        Ok(report)
    }
}

/// The driver-side rig: the server plus its mapping of the shared frame
/// region (the single source of truth the mock keeps coherent).
struct ChannelRig {
    server: NetChannelServer<EchoNet>,
    region: Vec<u8>,
}

/// A loopback channel transport: each `ipc_call` decodes the request and
/// runs one pass of the real `NetChannelServer` over the shared region,
/// exactly as the driver process would on a doorbell.
struct ChannelLoopback {
    rig: Rc<RefCell<ChannelRig>>,
    /// Service requests this transport carried, so a test can assert the
    /// pump did *not* ring the doorbell for a pure receive.
    services: Rc<RefCell<u32>>,
}

impl ChannelLoopback {
    fn new(rig: &Rc<RefCell<ChannelRig>>) -> Self {
        Self {
            rig: Rc::clone(rig),
            services: Rc::new(RefCell::new(0)),
        }
    }
}

impl crate::channel::NetChannelTransport for ChannelLoopback {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let req = NetChannelRequest::decode(request)?;
        let mut rig = self.rig.borrow_mut();
        // The driver's serve loop admits every call before it dispatches it.
        if let Err(reason) = rig.server.admit(&req, &STACK_ORIGIN) {
            return copy_reply(reply, &tairix_abi::reply::encode_status_reply(Err(reason)));
        }
        match req {
            NetChannelRequest::Facts => copy_reply(reply, &rig.server.facts_reply()),
            NetChannelRequest::Attach(params) => {
                copy_reply(reply, &rig.server.attach(params, STACK_ORIGIN.proc_id()))
            }
            NetChannelRequest::Service => {
                *self.services.borrow_mut() += 1;
                let ChannelRig { server, region } = &mut *rig;
                // The driver's own mapping is the exact geometry, so the
                // loopback hands the server the aligned cut of its backing
                // buffer, not the padded buffer.
                copy_reply(reply, &server.service_reply(region_of(region)))
            }
            NetChannelRequest::SetMulticast(groups) => {
                copy_reply(reply, &rig.server.set_multicast_reply(&groups))
            }
            NetChannelRequest::SetRxFilter(policy) => {
                copy_reply(reply, &rig.server.set_rx_filter_reply(policy))
            }
            NetChannelRequest::Detach => copy_reply(reply, &rig.server.detach()),
        }
    }
}

/// Copy an encoded reply into the caller's buffer and return its length,
/// failing closed if it cannot hold it — mirrors the kernel's `ipc_call`
/// length check.
fn copy_reply(reply: &mut [u8], out: &[u8]) -> Result<usize, Errno> {
    if reply.len() < out.len() {
        return Err(Errno::BufferTooSmall);
    }
    reply[..out.len()].copy_from_slice(out);
    Ok(out.len())
}

#[test]
fn net_channel_client_round_trips_a_frame_through_the_server() {
    // The stack sizes the geometry from the facts; the echo device's MTU
    // is Ethernet's, so a whole frame fits a `GEOMETRY` slot.
    let rig = Rc::new(RefCell::new(ChannelRig {
        server: NetChannelServer::new(EchoNet),
        region: rings_region(),
    }));
    let mut transport = ChannelLoopback::new(&rig);

    // Facts, then attach the region (the stack would `shm_grant` it; the
    // grant handle is opaque to the mock).
    let facts = NetChannelClient::query_facts(&mut transport).expect("facts");
    assert_eq!(facts.mtu, 1500);
    // The cross-process client's region is an `shm` mapping of the exact
    // geometry, so the test hands it the aligned cut rather than the
    // padded backing buffer.
    let mut view = rings_region();
    let mut client = NetChannelClient::attach(
        transport,
        region_of(&mut view),
        GEOMETRY,
        BufferClass::NonSensitive,
        0xC0FE,
        NOTIFY_ENDPOINT,
    )
    .expect("attach");

    // A frame written on the stack side (its mapping = the shared region)
    // crosses to the device and echoes back.
    {
        let mut rig = rig.borrow_mut();
        let mut rings = FrameRings::bind(
            region_of(&mut rig.region),
            GEOMETRY,
            BufferClass::NonSensitive,
        )
        .expect("bind");
        rings.tx.push(ATTACHED, &[0xEE; 128]).expect("queue tx");
    }
    let report = client.service().expect("doorbell");
    assert_eq!(report.transmitted, 1);
    assert_eq!(report.received, 1);
    {
        let mut rig = rig.borrow_mut();
        let mut rings = FrameRings::bind(
            region_of(&mut rig.region),
            GEOMETRY,
            BufferClass::NonSensitive,
        )
        .expect("bind");
        let mut out = vec![0u8; GEOMETRY.rx_slot_capacity() as usize];
        assert_eq!(
            rings.rx_ring(0).expect("rx0").pop(ATTACHED, &mut out),
            Ok(Some(128))
        );
        assert_eq!(&out[..128], &[0xEE; 128]);
    }

    client.detach().expect("detach");
    assert!(!rig.borrow().server.is_attached());
}

#[test]
fn a_receive_the_driver_already_harvested_costs_no_doorbell() {
    // The cross-process shape: the driver process fills the receive ring
    // from its own device interrupt before waking the stack, so a pump with
    // nothing to transmit must read the frame without an `ipc_call`. Two
    // process switches per received frame is exactly what this removes.
    let rig = Rc::new(RefCell::new(ChannelRig {
        server: NetChannelServer::new(EchoNet),
        region: rings_region(),
    }));
    let mut transport = ChannelLoopback::new(&rig);
    let services = Rc::clone(&transport.services);
    let facts = NetChannelClient::query_facts(&mut transport).expect("facts");
    assert_eq!(facts.mtu, 1500);
    let mut view = rings_region();
    let mut client = NetChannelClient::attach(
        transport,
        region_of(&mut view),
        GEOMETRY,
        BufferClass::NonSensitive,
        0xC0FE,
        NOTIFY_ENDPOINT,
    )
    .expect("attach");
    assert_eq!(
        *services.borrow(),
        0,
        "attach and facts are not service doorbells"
    );

    // Stand in for the driver's interrupt: it fills the shared receive ring
    // — the region the client holds a mapping of — before waking the stack.
    {
        let mut rings =
            FrameRings::bind(client.region(), GEOMETRY, BufferClass::NonSensitive).expect("bind");
        rings
            .rx_ring(0)
            .expect("rx0")
            .push(ATTACHED, &[0xAB; 64])
            .expect("driver-harvested frame");
    }
    assert!(
        !client.receive_needs_doorbell(),
        "a cross-process driver harvests on its own interrupt"
    );
    // Draining the ring is a local read of the shared region.
    {
        let mut rings =
            FrameRings::bind(client.region(), GEOMETRY, BufferClass::NonSensitive).expect("bind");
        let mut out = vec![0u8; GEOMETRY.rx_slot_capacity() as usize];
        assert_eq!(
            rings.rx_ring(0).expect("rx0").pop(ATTACHED, &mut out),
            Ok(Some(64))
        );
    }
    assert_eq!(
        *services.borrow(),
        0,
        "reading a harvested frame must not cost a doorbell"
    );
}

#[test]
fn net_channel_client_attach_rejects_a_short_region() {
    let rig = Rc::new(RefCell::new(ChannelRig {
        server: NetChannelServer::new(EchoNet),
        region: rings_region(),
    }));
    let transport = ChannelLoopback::new(&rig);
    // A stack view a byte short of the agreed geometry is refused before
    // any request is sent.
    let mut short = vec![0u8; GEOMETRY.region_len() - 1];
    assert_eq!(
        NetChannelClient::attach(
            transport,
            &mut short,
            GEOMETRY,
            BufferClass::NonSensitive,
            0xC0FE,
            NOTIFY_ENDPOINT,
        )
        .err(),
        Some(Errno::BufferTooSmall)
    );
    assert!(!rig.borrow().server.is_attached());
}

// --- TCP stream sockets end to end (N5c Layer 3) -----------------------
//
// A client `SocketService` + `Netstack` (one interface `wan`, V4_A) opens a
// stream socket and connects to a peer at V4_B:80. The peer is a
// `PeerTcpNet` echo server: a peer `Stack` whose TCP segments drive a
// passive `Tcb` that echoes every received byte. Frames flow through the
// real `service_interface` pump and the real `on_tcp_segment` /
// `advance_streams` paths, so the test exercises exactly the code the live
// `Run` binary drives.

use crate::iface::FrameBatch;
use tairix_net::checksum::Pseudo;
use tairix_net::tcp::conn::{Tcb, TcpConfig};
use tairix_net::tcp::TcpSegment;

/// A fixed key for the stack's neighbour-cache index, so a run's table layout
/// is reproducible.
const STACK_HASH_KEY: tairix_hash::HashSeed =
    tairix_hash::HashSeed::from_words(0x5354_4143_4B00_0001, 0x5354_4143_4B00_0002);

/// The client's async delivery port for stream events (the tests decode
/// the delivered frames directly rather than doing IPC).
const DELIVER_PORT: u64 = 0x9999;
/// The peer's listening port.
const PEER_PORT: u16 = 80;

/// A loopback [`Net`] whose "device" is a peer host running a passive TCP
/// server that echoes every byte it receives — the far end of the client's
/// connection.
struct PeerTcpNet {
    stack: Stack,
    tcb: Tcb,
    now: Duration64,
    scratch: Vec<u8>,
}

impl PeerTcpNet {
    fn new(now: Duration64) -> Self {
        let mut stack = Stack::new(
            &StackConfig::new(facts(MAC_B), IID_B, STACK_HASH_KEY),
            test_random_source(),
            now,
        )
        .expect("peer stack");
        stack.set_ipv4_config(V4_B, 24, None).expect("peer v4");
        Self {
            stack,
            // Passive open; the listener learns the client's port from the SYN.
            tcb: Tcb::listen(TcpConfig::default(), PEER_PORT, 0, 0x5000),
            now,
            scratch: vec![0u8; 2048],
        }
    }

    /// The same peer, but actively opening toward `port` — so the service
    /// under test is the *listener* and the accept path is exercised.
    fn connecting(now: Duration64, port: u16) -> Self {
        let mut peer = Self::new(now);
        peer.tcb = Tcb::connect(TcpConfig::default(), PEER_PORT, port, 0x5000, now);
        peer
    }

    /// Close the server's side of the connection, so its FIN follows the
    /// client's and the teardown can actually complete. The echo server
    /// never closes on its own, so a test that needs a finished teardown
    /// says so here.
    fn close(&mut self) {
        let _ = self.tcb.close(self.now);
    }

    /// Drain the server connection's outbound segments through the peer
    /// stack (folding the checksum toward the client), pushing the frames
    /// onto the receive ring.
    fn drive_egress(&mut self, rings: &mut FrameRings<'_>, report: &mut ServiceReport) {
        let Self {
            stack, tcb, now, ..
        } = self;
        let dest = IpAddr::V4(V4_A);
        let Some(source) = stack.source_for(dest) else {
            return;
        };
        tcb.poll_transmit(*now, &mut Vec::new(), |seg| {
            let mut out = StackOutput::default();
            if stack
                .send_tcp(
                    source,
                    dest,
                    &seg.meta,
                    seg.payload,
                    seg.gso_size,
                    seg.ecn,
                    *now,
                    &mut out,
                )
                .is_ok()
            {
                for frame in &out.frames {
                    if rings
                        .rx_ring(0)
                        .expect("rx0")
                        .push(ATTACHED, &frame.bytes)
                        .is_ok()
                    {
                        report.record_delivered();
                    }
                }
            }
            true
        });
    }
}

impl Net for PeerTcpNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(facts(MAC_B))
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let mut report = ServiceReport::default();
        let mut out = StackOutput::default();
        self.stack.advance(self.now, &mut out);
        for frame in &out.frames {
            if rings
                .rx_ring(0)
                .expect("rx0")
                .push(ATTACHED, &frame.bytes)
                .is_ok()
            {
                report.record_delivered();
            }
        }
        self.drive_egress(rings, &mut report);
        loop {
            match rings.tx.pop(ATTACHED, &mut self.scratch) {
                Ok(Some(len)) => {
                    report.transmitted += 1;
                    self.stack
                        .on_frame(&self.scratch[..len], self.now, &mut out);
                    for frame in &out.frames {
                        if rings
                            .rx_ring(0)
                            .expect("rx0")
                            .push(ATTACHED, &frame.bytes)
                            .is_ok()
                        {
                            report.record_delivered();
                        }
                    }
                    for event in &out.events {
                        if let StackEvent::TcpSegment {
                            source,
                            destination,
                            ecn,
                            segment,
                        } = event
                        {
                            if let (IpAddr::V4(s), IpAddr::V4(d)) = (source, destination) {
                                let pseudo = Pseudo::V4 {
                                    source: *s,
                                    destination: *d,
                                };
                                // Demultiplex as a real peer would: this
                                // fixture holds one connection, and feeding
                                // it a segment for another port would
                                // confuse the state machine under test.
                                if let Some(seg) = TcpSegment::parse(pseudo, segment) {
                                    if seg.destination_port == PEER_PORT {
                                        self.tcb.on_segment(&seg, *ecn, self.now);
                                    }
                                }
                            }
                        }
                    }
                    // Echo every received byte back to the client.
                    let mut buf = [0u8; 2048];
                    loop {
                        let n = self.tcb.recv(&mut buf);
                        if n == 0 {
                            break;
                        }
                        let _ = self.tcb.send(&buf[..n]);
                    }
                }
                Ok(None) => break,
                Err(_) => return Err(DriverError::BadMagic),
            }
        }
        self.drive_egress(rings, &mut report);
        Ok(report)
    }
}

fn local_service_tcp(net: PeerTcpNet, region: &mut [u8]) -> LocalFrameService<'_, PeerTcpNet> {
    LocalFrameService::new(net, region, GEOMETRY, BufferClass::NonSensitive).expect("frame service")
}

fn sockaddr_v4(addr: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr {
        family: NetAddrFamily::V4,
        addr: v4_bytes(addr),
        port,
    }
}

/// Serve one socket request against the client service, returning the
/// `SocketReply` (its `len` bytes written into `response`).
fn svc_serve(
    svc: &mut SocketService,
    ns: &mut Netstack,
    who: &Caller,
    entropy: &mut dyn FnMut() -> u32,
    request: SocketRequest<'_>,
    response: &mut [u8],
    now: Duration64,
) -> Result<crate::SocketReply, Errno> {
    let mut buf = vec![0u8; SocketRequest::MAX_WIRE_LEN];
    let n = request.encode(&mut buf).expect("encode request");
    let sink = RecordingSink::new();
    svc.serve(ns, who, &sink, entropy, &buf[..n], response, now)
}

/// Stage a frame batch onto the single interface's TX ring.
fn stage_batch(fs: &mut LocalFrameService<'_, PeerTcpNet>, batch: &FrameBatch) {
    for (_iface, frames) in batch {
        push_tx(fs, frames);
    }
}

/// Stage `batch` as the service carries one, handing what it was built in
/// back to the stack.
fn carry(ns: &mut Netstack, fs: &mut LocalFrameService<'_, PeerTcpNet>, batch: FrameBatch) {
    stage_batch(fs, &batch);
    ns.recycle_batch(batch);
}

/// Pump the client interface for a bounded number of rounds at `now`,
/// routing every engine event through the socket service (stream segments
/// and datagrams alike), posting the stream events each round leaves owed to
/// ports that always have room, and staging the resulting egress frames,
/// returning the deliveries.
fn pump_client(
    ns: &mut Netstack,
    svc: &mut SocketService,
    fs: &mut LocalFrameService<'_, PeerTcpNet>,
    now: Duration64,
) -> Vec<Delivery> {
    let mut posted = Vec::new();
    let mut datagrams = pump_client_into(ns, svc, fs, now, &mut |port, frame| {
        posted.push(Delivery {
            deliver_port: port,
            datagram: frame.to_vec(),
        });
        Ok(())
    });
    datagrams.extend(posted);
    datagrams
}

/// As [`pump_client`], stream events going through `post`, returning the
/// datagram deliveries. A doorbell may leave a SYN-ACK on the RX ring the same
/// `service_interface` did not re-harvest, so it iterates a fixed count
/// rather than stopping on a quiet round; at a fixed `now` the extra rounds
/// are idle.
fn pump_client_into(
    ns: &mut Netstack,
    svc: &mut SocketService,
    fs: &mut LocalFrameService<'_, PeerTcpNet>,
    now: Duration64,
    post: &mut Post<'_>,
) -> Vec<Delivery> {
    let secret = test_cookie_secret();
    let mut deliveries = Vec::new();
    for _ in 0..64 {
        let outcome = ns
            .service_interface(name("wan"), fs, now, ServiceHint::default())
            .expect("pump");
        let io = svc.advance_streams(ns, now);
        carry(ns, fs, io.tx);
        for event in &outcome.events {
            match event {
                StackEvent::UdpDatagram { .. } => {
                    deliveries.extend(svc.deliver(event, outcome.interface, now));
                }
                StackEvent::TcpSegment {
                    source,
                    destination,
                    ecn,
                    segment,
                } => {
                    let io = svc.on_tcp_segment(
                        ns,
                        outcome.interface,
                        *source,
                        *destination,
                        *ecn,
                        segment,
                        now,
                        &secret,
                    );
                    carry(ns, fs, io.tx);
                }
                _ => {}
            }
        }
        let tx = svc.deliver_owed(ns, now, post);
        carry(ns, fs, tx);
    }
    deliveries
}

/// Every `Data` payload delivered for `socket`, concatenated in order.
fn stream_data(deliveries: &[Delivery], socket: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for d in deliveries {
        if let Ok(SocketStreamEvent::Data { socket: s, payload }) =
            SocketStreamEvent::parse(&d.datagram)
        {
            if s == socket {
                out.extend_from_slice(payload);
            }
        }
    }
    out
}

/// Whether a one-shot `Closed` was delivered for `socket`.
fn stream_closed(deliveries: &[Delivery], socket: u32) -> bool {
    deliveries.iter().any(|d| {
        matches!(
            SocketStreamEvent::parse(&d.datagram),
            Ok(SocketStreamEvent::Closed { socket: s, .. }) if s == socket
        )
    })
}

/// The client stack, socket service, and peer TCP echo server wired
/// together over a loopback frame service — the fixture every stream test
/// drives, so none of them re-assembles it by hand.
struct StreamFixture<'r> {
    ns: Netstack,
    svc: SocketService,
    fs: LocalFrameService<'r, PeerTcpNet>,
    who: Caller,
    now: Duration64,
}

impl<'r> StreamFixture<'r> {
    fn new(region: &'r mut [u8]) -> Self {
        let now = t(2);
        Self {
            ns: routed_stack(),
            svc: socket_service(),
            fs: local_service_tcp(PeerTcpNet::new(now), region),
            who: caller(&[CapabilityId::NET]),
            now,
        }
    }

    /// The same fixture with the peer actively opening toward `port`, so
    /// the service under test serves the listening side.
    fn listening(region: &'r mut [u8], port: u16) -> Self {
        let now = t(2);
        Self {
            ns: routed_stack(),
            svc: socket_service(),
            fs: local_service_tcp(PeerTcpNet::connecting(now, port), region),
            who: caller(&[CapabilityId::NET]),
            now,
        }
    }

    /// Serve one request, writing its reply frame into `response`.
    fn serve(
        &mut self,
        request: SocketRequest<'_>,
        response: &mut [u8],
    ) -> Result<crate::SocketReply, Errno> {
        let mut entropy = || 0x1357_9BDFu32;
        svc_serve(
            &mut self.svc,
            &mut self.ns,
            &self.who,
            &mut entropy,
            request,
            response,
            self.now,
        )
    }

    /// Run the link to quiescence, returning the client deliveries.
    fn pump(&mut self) -> Vec<Delivery> {
        pump_client(&mut self.ns, &mut self.svc, &mut self.fs, self.now)
    }

    /// Run the link to quiescence, stream events going to a client port
    /// with room for `room` more of them; returns those it took.
    fn pump_into_room(&mut self, room: usize) -> Vec<Delivery> {
        let mut taken = Vec::new();
        pump_client_into(
            &mut self.ns,
            &mut self.svc,
            &mut self.fs,
            self.now,
            &mut |port, frame| {
                if taken.len() == room {
                    return Err(Errno::WouldBlock);
                }
                taken.push(Delivery {
                    deliver_port: port,
                    datagram: frame.to_vec(),
                });
                Ok(())
            },
        );
        taken
    }

    /// Run the link to quiescence, every stream event refused `refusal`.
    fn pump_refused(&mut self, refusal: Errno) {
        let _ = pump_client_into(
            &mut self.ns,
            &mut self.svc,
            &mut self.fs,
            self.now,
            &mut |_, _| Err(refusal),
        );
    }

    /// Offer `payload` to `socket` without pumping, returning how much of it
    /// the send buffer took.
    fn offer(&mut self, socket: u32, payload: &[u8]) -> usize {
        let mut response = [0u8; 64];
        let reply = self
            .serve(
                SocketRequest::Send {
                    socket,
                    dest: None,
                    interface: None,
                    payload,
                },
                &mut response,
            )
            .expect("send");
        stage_batch(&mut self.fs, &reply.tx);
        usize::try_from(decode_send_reply(&response[..reply.len]).expect("send answered"))
            .expect("accepted fits")
    }

    /// Close the peer's side of the connection.
    fn close_peer(&mut self) {
        self.fs.net_mut().close();
    }

    /// Drive the stream timers one pass, staging whatever they emit.
    fn advance(&mut self) {
        self.now = t(self.now.secs() + 60);
        let io = self.svc.advance_streams(&mut self.ns, self.now);
        stage_batch(&mut self.fs, &io.tx);
    }

    /// The local port of the fixture's one socket.
    fn sole_local_port(&self) -> u16 {
        let records = self.svc.socket_records(0, u16::MAX);
        assert_eq!(records.len(), 1, "the fixture holds one socket");
        records[0].local_port
    }

    /// Open a stream socket and drive it to ESTABLISHED against the peer
    /// echo server, returning its handle.
    fn established_stream(&mut self) -> u32 {
        let mut response = [0u8; 64];
        let reply = self
            .serve(
                SocketRequest::Socket {
                    family: NetAddrFamily::V4,
                    sock_type: SocketType::Stream,
                    deliver_port: DELIVER_PORT,
                },
                &mut response,
            )
            .expect("open");
        let sid = decode_socket_reply(&response[..reply.len]).expect("socket id");

        // Connect: the SYN is emitted (parking on ARP); pump to established.
        let reply = self
            .serve(
                SocketRequest::Connect {
                    socket: sid,
                    peer: sockaddr_v4(V4_B, PEER_PORT),
                    interface: None,
                },
                &mut response,
            )
            .expect("connect");
        decode_status_reply(&response[..reply.len]).expect("connect ok");
        stage_batch(&mut self.fs, &reply.tx);
        let deliveries = self.pump();
        assert!(
            deliveries.iter().any(|d| matches!(
                SocketStreamEvent::parse(&d.datagram),
                Ok(SocketStreamEvent::Connected { socket }) if socket == sid
            )),
            "client observed the connection establish"
        );
        sid
    }

    /// Open a socket of `sock_type` and return its handle.
    fn open(&mut self, sock_type: SocketType) -> u32 {
        let mut response = [0u8; 64];
        let reply = self
            .serve(
                SocketRequest::Socket {
                    family: NetAddrFamily::V4,
                    sock_type,
                    deliver_port: DELIVER_PORT,
                },
                &mut response,
            )
            .expect("open");
        decode_socket_reply(&response[..reply.len]).expect("socket id")
    }

    /// Connect `socket` to the peer echo server over `interface`.
    fn connect_over(
        &mut self,
        socket: u32,
        interface: Option<[u8; IF_NAME_LEN]>,
    ) -> Result<crate::SocketReply, Errno> {
        let mut response = [0u8; 64];
        let reply = self.serve(
            SocketRequest::Connect {
                socket,
                peer: sockaddr_v4(V4_B, PEER_PORT),
                interface,
            },
            &mut response,
        )?;
        decode_status_reply(&response[..reply.len])?;
        Ok(reply)
    }

    /// Send `payload` on `socket`, asserting the whole of it was accepted,
    /// and pump the link.
    fn send_and_pump(&mut self, socket: u32, payload: &[u8]) -> Vec<Delivery> {
        let mut response = [0u8; 64];
        let reply = self
            .serve(
                SocketRequest::Send {
                    socket,
                    dest: None,
                    interface: None,
                    payload,
                },
                &mut response,
            )
            .expect("send");
        let accepted = decode_send_reply(&response[..reply.len]).expect("send accepted");
        assert_eq!(
            usize::try_from(accepted).expect("accepted fits"),
            payload.len(),
            "the whole payload was accepted"
        );
        stage_batch(&mut self.fs, &reply.tx);
        self.pump()
    }

    /// Half-close `socket`, staging whatever the shutdown flushed and
    /// reporting whether that included any egress (the FIN, on the first
    /// write-direction shutdown).
    fn shutdown(&mut self, socket: u32, how: ShutdownHow) -> Result<bool, Errno> {
        let mut response = [0u8; 64];
        let reply = self.serve(SocketRequest::Shutdown { socket, how }, &mut response)?;
        decode_status_reply(&response[..reply.len]).expect("shutdown status");
        let flushed = !reply.tx.is_empty();
        stage_batch(&mut self.fs, &reply.tx);
        Ok(flushed)
    }

    /// Attempt a send, returning the error the service refused it with.
    fn send_err(&mut self, socket: u32, payload: &[u8]) -> Option<Errno> {
        let mut response = [0u8; 64];
        self.serve(
            SocketRequest::Send {
                socket,
                dest: None,
                interface: None,
                payload,
            },
            &mut response,
        )
        .err()
    }
}

/// Regression: a stream send copied each segment's payload out of its
/// connection into a vector of its own and built its batch afresh, so a
/// steady stream allocated for every segment it sent.
#[test]
fn a_steady_stream_send_allocates_nothing() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let socket = fx.established_stream();
    let payload = [0x5Au8; 512];
    let mut request = [0u8; SocketRequest::MAX_WIRE_LEN];
    let len = SocketRequest::Send {
        socket,
        dest: None,
        interface: None,
        payload: &payload,
    }
    .encode(&mut request)
    .expect("encode request");
    let sink = RecordingSink::new();
    let mut entropy = || 0x1357_9BDFu32;
    let mut response = [0u8; 64];
    let mut send = |fx: &mut StreamFixture<'_>| {
        fx.svc
            .serve(
                &mut fx.ns,
                &fx.who,
                &sink,
                &mut entropy,
                &request[..len],
                &mut response,
                fx.now,
            )
            .expect("send")
    };
    // The first sends size every buffer the stream's segments are built in.
    for _ in 0..4 {
        let reply = send(&mut fx);
        carry(&mut fx.ns, &mut fx.fs, reply.tx);
        fx.pump();
    }
    let (reply, metering) = metered(|| send(&mut fx));
    assert_eq!(metering.allocations, 0, "{metering:?}");
    assert!(!reply.tx.is_empty(), "the send went out");
}

#[test]
fn a_closed_stream_releases_its_port_and_its_demux_row() {
    // The table is indexed, so a socket that goes away has to take its
    // index rows with it. Nothing else in the suite drives an established
    // stream all the way to removal, and a stale four-tuple row there
    // would route a later connection's segments to freed state.
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let mut response = [0u8; 64];

    let sid = fx.established_stream();
    let port = fx.sole_local_port();
    assert!(
        fx.svc.port_is_held(port),
        "an established stream holds its port"
    );

    let reply = fx
        .serve(SocketRequest::Close { socket: sid }, &mut response)
        .expect("close");
    // The FIN reaches the peer, then the link and the timers run until
    // TIME-WAIT (2·MSL) lapses and the socket is reaped.
    stage_batch(&mut fx.fs, &reply.tx);
    fx.close_peer();
    for _ in 0..8 {
        fx.pump();
        fx.advance();
        if fx.svc.is_empty() {
            break;
        }
    }
    assert_eq!(fx.svc.len(), 0, "the closed stream was reaped");
    assert!(
        !fx.svc.port_is_held(port),
        "a reaped stream releases the port it held"
    );

    // The handle is gone rather than merely orphaned.
    assert_eq!(
        fx.serve(SocketRequest::Close { socket: sid }, &mut response),
        Err(Errno::NotFound)
    );
}

#[test]
fn closing_a_socket_leaves_every_survivor_addressable() {
    // The table is a vector whose hole a removal fills from the end, so a
    // socket after the closed one changes position. A handle left pointing
    // at the old position would address whichever socket moved into it —
    // the same principal's, so the ownership check would not catch it.
    let mut svc = socket_service();
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let mut serve =
        |svc: &mut SocketService, stack: &mut Netstack, req: &[u8], reply: &mut [u8; 64]| {
            svc.serve(stack, &net_caller(1), &sink, &mut ent, req, reply, t(2))
        };
    let open = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let mut ids = Vec::new();
    for port in [4100u16, 4101, 4102] {
        serve(&mut svc, &mut stack, &open, &mut reply).expect("open");
        let sid = decode_socket_reply(&reply).expect("socket id");
        let bind = encode_request(&SocketRequest::Bind {
            socket: sid,
            local: sockaddr_v4(Ipv4Addr::UNSPECIFIED, port),
        });
        serve(&mut svc, &mut stack, &bind, &mut reply).expect("bind");
        ids.push((sid, port));
    }

    // Close the middle one; the last socket takes its place in the table.
    let (closed, closed_port) = ids.remove(1);
    let close = encode_request(&SocketRequest::Close { socket: closed });
    serve(&mut svc, &mut stack, &close, &mut reply).expect("close");
    assert!(
        !svc.port_is_held(closed_port),
        "the closed socket's port went"
    );
    assert_eq!(
        serve(
            &mut svc,
            &mut stack,
            &encode_request(&SocketRequest::Close { socket: closed }),
            &mut reply
        ),
        Err(Errno::NotFound),
        "a closed handle is gone"
    );

    // Each survivor still answers on its own handle, with its own port —
    // not the one that moved into its former slot.
    for (sid, port) in ids {
        assert!(svc.port_is_held(port), "survivor keeps its port");
        let records = svc.socket_records(0, u16::MAX);
        let mine = records
            .iter()
            .find(|r| r.local_port == port)
            .expect("survivor listed");
        assert_eq!(mine.local_port, port);
        // Reachable by handle: a stale position would address the socket
        // that moved, or run off the end of a now-shorter table.
        serve(
            &mut svc,
            &mut stack,
            &encode_request(&SocketRequest::Close { socket: sid }),
            &mut reply,
        )
        .expect("survivor closes on its own handle");
        assert!(!svc.port_is_held(port), "and releases its own port");
    }
    assert!(svc.is_empty());
}

#[test]
fn a_bound_socket_is_never_rebound() {
    // Moving a bound socket's port would strand the port it holds and,
    // once connected, cut its inbound segments adrift from the four-tuple
    // they are demultiplexed by.
    let mut svc = socket_service();
    let mut stack = managed_stack();
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let open = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &open,
        &mut reply,
        t(2),
    )
    .expect("open");
    let sid = decode_socket_reply(&reply).expect("socket id");
    let bind = |port| {
        encode_request(&SocketRequest::Bind {
            socket: sid,
            local: sockaddr_v4(Ipv4Addr::UNSPECIFIED, port),
        })
    };
    svc.serve(
        &mut stack,
        &net_caller(1),
        &sink,
        &mut ent,
        &bind(4000),
        &mut reply,
        t(2),
    )
    .expect("first bind");
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &bind(4001),
            &mut reply,
            t(2)
        ),
        Err(Errno::AlreadyExists)
    );
    assert!(svc.port_is_held(4000), "the original port is still held");
    assert!(!svc.port_is_held(4001), "the refused port was never taken");
}

#[test]
fn stream_connect_and_echo_over_the_pump() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);

    let sid = fx.established_stream();
    let deliveries = fx.send_and_pump(sid, b"hello over tcp");
    assert_eq!(
        stream_data(&deliveries, sid),
        b"hello over tcp",
        "the peer echoed the stream bytes"
    );
}

/// Regression: a connection outlived the address it was opened from: its
/// segments left from whichever address the interface held next, carrying
/// one network's connection onto another.
#[test]
fn a_connection_ends_with_the_address_it_was_opened_from() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    let moved = Ipv4Addr::new(10, 0, 2, 99);
    fx.ns
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(moved), fx.now)
        .expect("the address moves");
    let io = fx.svc.abort_unheld(&mut fx.ns, fx.now);
    assert!(io.tx.is_empty(), "nothing leaves from an address let go");
    let deliveries = fx.pump();
    assert!(
        deliveries.iter().any(|d| matches!(
            SocketStreamEvent::parse(&d.datagram),
            Ok(SocketStreamEvent::Closed { socket, .. }) if socket == sid
        )),
        "the client learns its connection ended"
    );
}

/// A connection already ended waits only for its client to close it: a
/// later withdrawal does not end it again, nor tell its client twice.
#[test]
fn a_connection_ended_with_its_address_is_not_ended_again() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    fx.ns
        .addr_add(
            name("wan"),
            NetAddrFamily::V4,
            24,
            v4_bytes(Ipv4Addr::new(10, 0, 2, 99)),
            fx.now,
        )
        .expect("the address moves");
    let closed = |deliveries: &[Delivery]| {
        deliveries
            .iter()
            .filter(|d| {
                matches!(
                    SocketStreamEvent::parse(&d.datagram),
                    Ok(SocketStreamEvent::Closed { socket, .. }) if socket == sid
                )
            })
            .count()
    };
    let _ = fx.svc.abort_unheld(&mut fx.ns, fx.now);
    assert_eq!(closed(&fx.pump()), 1);
    let again = fx.svc.abort_unheld(&mut fx.ns, fx.now);
    assert!(again.tx.is_empty());
    assert_eq!(closed(&fx.pump()), 0, "its client was told once");
}

#[test]
fn a_send_from_an_address_let_go_ends_the_connection() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    fx.ns
        .addr_add(
            name("wan"),
            NetAddrFamily::V4,
            24,
            v4_bytes(Ipv4Addr::new(10, 0, 2, 99)),
            fx.now,
        )
        .expect("the address moves");
    let mut response = [0u8; 64];
    let reply = fx
        .serve(
            SocketRequest::Send {
                socket: sid,
                dest: None,
                interface: None,
                payload: b"after the move",
            },
            &mut response,
        )
        .expect("send");
    assert!(
        reply.tx.is_empty(),
        "no segment leaves from the old address"
    );
    assert!(stream_closed(&fx.pump(), sid));
}

/// The `Room` events delivered for `socket`.
fn rooms_for(deliveries: &[Delivery], socket: u32) -> usize {
    deliveries
        .iter()
        .filter(|d| SocketStreamEvent::parse(&d.datagram) == Ok(SocketStreamEvent::Room { socket }))
        .count()
}

/// Bytes the client's port has no room for stay in the connection, shutting
/// its window on the peer, and reach the client whole and in order as the
/// port drains. Draining them into posts the port refused lost them, though
/// the peer had them acknowledged.
#[test]
fn received_bytes_a_full_port_cannot_take_stay_in_the_connection_and_arrive_whole() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    let payload: Vec<u8> = (0..=250u8).cycle().take(48 * 1024).collect();
    let mut sent = 0;
    while sent < payload.len() {
        let end = (sent + SOCKET_MAX_DATAGRAM).min(payload.len());
        sent += fx.offer(sid, &payload[sent..end]);
    }

    let first = fx.pump_into_room(2);
    assert_eq!(first.len(), 2, "the port took what it had room for");
    assert_eq!(
        fx.svc.owed_ports(),
        [DELIVER_PORT],
        "the rest is still owed"
    );

    let mut received = stream_data(&first, sid);
    for _ in 0..256 {
        if received.len() >= payload.len() {
            break;
        }
        received.extend(stream_data(&fx.pump_into_room(2), sid));
    }
    assert_eq!(received, payload, "every echoed byte arrived, in order");
    assert!(fx.svc.owed_ports().is_empty());
}

/// Bytes a post refused for the stack's own IPC budget stay in the
/// connection and the port is watched for room as a full one is — the kernel
/// wakes the member as the budget frees — so they arrive whole once it does.
/// Taking the refusal for a delivery consumed bytes the client never had.
#[test]
fn received_bytes_the_stacks_budget_refused_stay_owed_and_arrive_whole() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    assert_eq!(fx.offer(sid, b"echo me"), 7);
    fx.pump_refused(Errno::LimitExceeded);
    assert_eq!(fx.svc.owed_ports(), [DELIVER_PORT], "watched for room");
    assert!(
        !fx.svc.take_starved(),
        "the budget is the room wake's to report"
    );
    assert_eq!(
        fx.svc.socket_records(0, u16::MAX)[0].recv_q,
        7,
        "nothing left the connection"
    );
    let delivered = fx.pump_into_room(usize::MAX);
    assert_eq!(stream_data(&delivered, sid), b"echo me");
    assert!(fx.svc.owed_ports().is_empty());
}

/// A post the kernel had no memory for leaves the bytes owed too, but no
/// port's room reports memory freeing: the stack says a retry is owed, arms
/// no room wake that would fire at once, and the retry delivers them.
#[test]
fn received_bytes_refused_for_kernel_memory_stay_owed_for_the_retry() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    assert_eq!(fx.offer(sid, b"echo me"), 7);
    fx.pump_refused(Errno::OutOfMemory);
    assert!(fx.svc.take_starved(), "a retry is owed");
    assert!(!fx.svc.take_starved(), "asked for once a pass");
    assert_eq!(
        fx.svc.socket_records(0, u16::MAX)[0].recv_q,
        7,
        "nothing left the connection"
    );
    let delivered = fx.pump_into_room(usize::MAX);
    assert_eq!(stream_data(&delivered, sid), b"echo me");
    assert!(!fx.svc.take_starved());
}

/// A post a port refuses for good gives its event up rather than holding it
/// for ever, nothing waiting on a port that will never take it, and the loss
/// is counted for the report.
#[test]
fn an_event_a_port_refuses_for_good_is_given_up_and_counted() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    assert_eq!(fx.offer(sid, b"echo me"), 7);
    fx.pump_refused(Errno::MessageTooLarge);
    assert!(fx.svc.owed_ports().is_empty());
    assert!(fx.svc.lost_to_report().is_some(), "the loss is reported");
    assert_eq!(fx.svc.lost_to_report(), None, "once, until it doubles");
}

/// A send the stack took only part of owes the client one `Room` once at
/// least half the send buffer is free again, so the sender waits on its port
/// for the rest rather than retrying on a timer.
#[test]
fn a_send_the_stack_took_only_part_of_owes_one_room_once_half_the_buffer_is_free() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    let limit = fx.svc.send_window_of(sid).expect("a connected stream");
    let chunk = vec![0x5Au8; SOCKET_MAX_DATAGRAM];
    let mut queued = 0;
    while queued < limit {
        queued += fx.offer(sid, &chunk);
    }
    assert_eq!(fx.offer(sid, &chunk), 0, "a full send buffer takes nothing");

    let deliveries = fx.pump();
    assert_eq!(
        rooms_for(&deliveries, sid),
        1,
        "one Room answers the short sends"
    );
    assert_eq!(rooms_for(&fx.pump(), sid), 0, "and no more follow it");
}

/// A `Room` a full port cannot take stays owed and lands once it drains.
#[test]
fn a_room_a_full_port_cannot_take_lands_once_it_drains() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    let limit = fx.svc.send_window_of(sid).expect("a connected stream");
    let chunk = vec![0x5Au8; SOCKET_MAX_DATAGRAM];
    let mut queued = 0;
    while queued < limit {
        queued += fx.offer(sid, &chunk);
    }
    assert_eq!(fx.offer(sid, &chunk), 0, "a full send buffer takes nothing");

    let held = fx.pump_into_room(0);
    assert!(held.is_empty());
    assert_eq!(
        fx.svc.owed_ports(),
        [DELIVER_PORT],
        "the Room is still owed"
    );
    let mut rooms = 0;
    for _ in 0..64 {
        rooms += rooms_for(&fx.pump_into_room(usize::MAX), sid);
        if fx.svc.owed_ports().is_empty() {
            break;
        }
    }
    assert_eq!(rooms, 1);
}

/// Shutting the receive side drops what a full port left held, so the window
/// reopens with the shutdown rather than at the peer's next probe.
#[test]
fn a_read_shutdown_drops_what_a_full_port_left_held_and_reopens_the_window() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    assert_eq!(fx.offer(sid, b"echo me"), 7);
    assert!(
        fx.pump_into_room(0).is_empty(),
        "the echo is held for a full port"
    );
    assert_eq!(fx.svc.owed_ports(), [DELIVER_PORT]);

    assert_eq!(
        fx.shutdown(sid, ShutdownHow::Read),
        Ok(true),
        "the reopened window goes out with the shutdown"
    );
    let delivered = fx.pump_into_room(usize::MAX);
    assert!(
        stream_data(&delivered, sid).is_empty(),
        "a shut receive side delivers nothing"
    );
    assert!(fx.svc.owed_ports().is_empty());
}

/// POSIX `shutdown(SHUT_WR)`: the FIN goes out, the socket survives, and the
/// peer's reply still reaches the client. This is the request/response shape
/// `Close` cannot express — it would drop the socket before the answer.
#[test]
fn shutdown_write_half_closes_and_keeps_reading() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let mut response = [0u8; 64];

    let sid = fx.established_stream();
    let before = fx.svc.len();

    // The request goes out, then the client says "that is all I will send".
    let reply = fx
        .serve(
            SocketRequest::Send {
                socket: sid,
                dest: None,
                interface: None,
                payload: b"request",
            },
            &mut response,
        )
        .expect("send");
    stage_batch(&mut fx.fs, &reply.tx);
    assert!(
        fx.shutdown(sid, ShutdownHow::Write)
            .expect("shutdown write"),
        "the FIN is flushed by the shutdown itself, not left queued"
    );

    // The socket is still the client's: half-closed, not reaped.
    assert_eq!(fx.svc.len(), before, "a half-closed socket is not released");

    // The peer answers after our FIN, and the client still receives it.
    let deliveries = fx.pump();
    assert_eq!(
        stream_data(&deliveries, sid),
        b"request",
        "the peer's reply arrives after the client's FIN"
    );
    assert!(
        !stream_closed(&deliveries, sid),
        "the peer has not closed, so no end-of-stream is reported"
    );

    // No further send is accepted once the FIN is queued.
    assert_eq!(
        fx.send_err(sid, b"after the fin"),
        Some(Errno::NotConnected)
    );

    // Repeating the direction succeeds, as POSIX requires.
    fx.shutdown(sid, ShutdownHow::Write)
        .expect("a repeated shutdown is not an error");
}

/// POSIX `shutdown(SHUT_RD)`: received bytes stop being delivered but are
/// still drained, so the advertised window stays open and a peer that keeps
/// sending is never stalled.
#[test]
fn shutdown_read_discards_inbound_data_without_stalling_the_peer() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);

    let sid = fx.established_stream();
    fx.shutdown(sid, ShutdownHow::Read).expect("shutdown read");

    // The peer echoes, twice, and none of it is delivered.
    for _ in 0..2 {
        let deliveries = fx.send_and_pump(sid, b"discarded");
        assert!(
            stream_data(&deliveries, sid).is_empty(),
            "a read-shutdown socket delivers no data"
        );
    }

    // Drained rather than buffered: the receive queue is empty, so the
    // window never shrank and the second send was not stalled.
    let records = fx.svc.socket_records(0, 8);
    let record = records
        .iter()
        .find(|r| r.state == NetSockState::Established || r.state == NetSockState::CloseWait)
        .expect("the half-closed stream is still listed");
    assert_eq!(record.recv_q, 0, "received bytes were drained, not held");
}

/// `ShutdownHow::Both` is the two directions at once: the FIN goes out and
/// inbound data stops being delivered.
#[test]
fn shutdown_both_closes_write_and_discards_reads() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);

    let sid = fx.established_stream();
    let deliveries = fx.send_and_pump(sid, b"last request");
    assert_eq!(stream_data(&deliveries, sid), b"last request");

    fx.shutdown(sid, ShutdownHow::Both).expect("shutdown both");
    let deliveries = fx.pump();
    assert!(
        stream_data(&deliveries, sid).is_empty(),
        "nothing more is delivered after a both-direction shutdown"
    );
    assert_eq!(fx.send_err(sid, b"refused"), Some(Errno::NotConnected));
}

#[test]
fn socket_listing_reports_open_sockets_and_is_broker_gated() {
    let mut ns = managed_stack();
    ns.addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(1))
        .expect("addr add");
    let mut svc = socket_service();
    let who = caller(&[CapabilityId::NET]);
    let mut entropy = || 0x2468_ACE0u32;
    let mut response = [0u8; 64];

    // Open and bind a datagram socket.
    let reply = svc_serve(
        &mut svc,
        &mut ns,
        &who,
        &mut entropy,
        SocketRequest::Socket {
            family: NetAddrFamily::V4,
            sock_type: SocketType::Datagram,
            deliver_port: DELIVER_PORT,
        },
        &mut response,
        t(2),
    )
    .expect("open");
    let sid = decode_socket_reply(&response[..reply.len]).expect("socket id");
    svc_serve(
        &mut svc,
        &mut ns,
        &who,
        &mut entropy,
        SocketRequest::Bind {
            socket: sid,
            local: sockaddr_v4(V4_A, 0),
        },
        &mut response,
        t(2),
    )
    .expect("bind");

    // The snapshot names the socket, keyed to the owning pid (10).
    let records = svc.socket_records(0, 32);
    assert_eq!(records.len(), 1);
    let record = records[0];
    assert_eq!(record.proto, NetSockProto::Udp);
    assert_eq!(record.state, NetSockState::Unconnected);
    assert_eq!(record.family, NetAddrFamily::V4);
    assert_ne!(record.local_port, 0, "bind assigned an ephemeral port");
    assert_eq!(record.owner, 10, "the owning pid is reported");

    // The `Sockets` dispatch is a broker read: SYSINFO_INTROSPECT succeeds,
    // an admin capability does not.
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let request = NetstackRequest::Sockets {
        offset: 0,
        limit: 32,
    };
    let sink = RecordingSink::new();
    let len = serve(
        &mut ns,
        &svc,
        &broker(),
        &sink,
        &request.to_le_bytes(),
        &mut reply,
        t(2),
    )
    .expect("broker read");
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetSocketRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 1);
    let decoded = NetSocketRecord::from_bytes(body).expect("record");
    assert_eq!(
        decoded, record,
        "the wire record round-trips through the page"
    );

    assert_eq!(
        serve(
            &mut ns,
            &svc,
            &admin(),
            &sink,
            &request.to_le_bytes(),
            &mut reply,
            t(2),
        ),
        Err(Errno::PermissionDenied),
        "an admin capability does not open the socket listing"
    );
}

#[test]
fn resolver_servers_is_a_broker_read_and_frames_a_page() {
    // With no DHCP lease learned, the active resolver set is empty; the
    // dispatcher still frames a well-formed (count 0) page.
    let mut ns = managed_stack();
    let sockets = socket_service();
    let request = NetstackRequest::ResolverServers;
    let mut reply = [0u8; NETSTACK_MAX_REPLY];

    let sink = RecordingSink::new();
    let len = serve(
        &mut ns,
        &sockets,
        &broker(),
        &sink,
        &request.to_le_bytes(),
        &mut reply,
        t(2),
    )
    .expect("broker read");
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetServerAddr::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 0, "no servers learned yet");
    assert!(body.is_empty());

    // It is a broker read (SYSINFO_INTROSPECT), not an admin op: an admin
    // capability does not open it.
    assert_eq!(
        serve(
            &mut ns,
            &sockets,
            &admin(),
            &sink,
            &request.to_le_bytes(),
            &mut reply,
            t(2),
        ),
        Err(Errno::PermissionDenied),
        "an admin capability does not open the resolver-server read"
    );
}

#[test]
fn statically_configured_dns_servers_join_the_resolver_set() {
    // Applying an interface config with a static DNS list surfaces those
    // servers, in order, in the active resolver set.
    let mut ns = managed_stack();
    let dns = NetDnsServers::from_servers(&[
        NetServerAddr {
            family: NetAddrFamily::V4,
            addr: {
                let mut a = [0u8; 16];
                a[..4].copy_from_slice(&[9, 9, 9, 9]);
                a
            },
        },
        NetServerAddr {
            family: NetAddrFamily::V6,
            addr: Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).octets(),
        },
    ])
    .expect("two fit");
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns,
        discovery: DiscoveryPosture::Browse,
    };
    ns.apply_interface_config(&msg, t(2)).expect("applied");
    let servers = ns.resolver_servers();
    assert_eq!(servers.len(), 2);
    assert_eq!(servers[0].family, NetAddrFamily::V4);
    assert_eq!(&servers[0].addr[..4], &[9, 9, 9, 9]);
    assert_eq!(servers[1].family, NetAddrFamily::V6);

    // Re-applying with no DNS list clears the static servers (the last
    // delivered list wins), so the set empties (no DHCP lease here).
    let cleared = NetInterfaceConfigMsg {
        dns: NetDnsServers::EMPTY,
        ..msg
    };
    ns.apply_interface_config(&cleared, t(3)).expect("applied");
    assert!(ns.resolver_servers().is_empty());
}

// --- N9b-2: net.* settings delivery + enforcement -------------------

#[test]
fn apply_network_settings_requires_cap_net_admin() {
    let mut stack = managed_stack();
    let sockets = socket_service();
    let sink = RecordingSink::new();
    let request = NetstackRequest::ApplyNetworkSettings(NetworkSettings {
        ipv4_enabled: true,
        ipv6_enabled: false,
        syncookies_always: true,
        ipv6_privacy: false,
        tcp_keepalive: false,
        tcp_ecn: false,
        socket_budget_bytes: 128 * 1024 * 1024,
    });
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    // A broker capability (introspect) is not admin authority.
    assert_eq!(
        serve(
            &mut stack,
            &sockets,
            &broker(),
            &sink,
            &request.to_le_bytes(),
            &mut reply,
            t(2),
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(sink.ids(), vec![16_002], "the denial is audited");
    // The policy was not applied: the default (both families on) stands.
    assert!(stack.settings().ipv6_enabled);
}

#[test]
fn apply_network_settings_is_applied_and_audited() {
    let mut stack = managed_stack();
    let sockets = socket_service();
    let sink = RecordingSink::new();
    let request = NetstackRequest::ApplyNetworkSettings(NetworkSettings {
        ipv4_enabled: false,
        ipv6_enabled: true,
        syncookies_always: true,
        ipv6_privacy: false,
        tcp_keepalive: true,
        tcp_ecn: true,
        socket_budget_bytes: 128 * 1024 * 1024,
    });
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let len = serve(
        &mut stack,
        &sockets,
        &admin(),
        &sink,
        &request.to_le_bytes(),
        &mut reply,
        t(2),
    )
    .expect("served");
    assert_eq!(decode_status_reply(&reply[..len]), Ok(()));
    assert_eq!(sink.ids(), vec![16_015], "the apply is audited");
    let settings = stack.settings();
    assert!(!settings.ipv4_enabled);
    assert!(settings.ipv6_enabled);
    assert!(settings.syncookies_always);
    assert!(settings.tcp_ecn);
}

#[test]
fn disabling_a_family_refuses_a_socket_open_for_it() {
    let mut svc = socket_service();
    let mut stack = managed_stack();
    stack.apply_settings(
        NetworkSettings {
            ipv4_enabled: true,
            ipv6_enabled: false,
            syncookies_always: false,
            ipv6_privacy: false,
            tcp_keepalive: false,
            tcp_ecn: false,
            socket_budget_bytes: 128 * 1024 * 1024,
        },
        t(2),
    );
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];

    // A v6 socket open is refused fail-closed for the disabled family.
    let v6 = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V6,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    assert_eq!(
        svc.serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &v6,
            &mut reply,
            t(2)
        ),
        Err(Errno::NotSupported)
    );
    assert!(svc.is_empty(), "no socket is created for a disabled family");

    // The still-enabled v4 family opens normally.
    let v4 = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(
            &mut stack,
            &net_caller(1),
            &sink,
            &mut ent,
            &v4,
            &mut reply,
            t(2),
        )
        .expect("v4 open");
    decode_socket_reply(&reply[..out.len]).expect("socket id");
    assert_eq!(svc.len(), 1);
}

#[test]
fn applying_settings_reconfigures_an_existing_interface() {
    let mut stack = managed_stack();
    // The interface came up with its IPv6 link-local (still tentative).
    assert!(stack
        .interface(name("wan"))
        .expect("iface")
        .stack()
        .iface()
        .ipv6_addresses()
        .next()
        .is_some());
    // Disabling IPv6 flushes it from the already-managed interface.
    stack.apply_settings(
        NetworkSettings {
            ipv4_enabled: true,
            ipv6_enabled: false,
            syncookies_always: false,
            ipv6_privacy: false,
            tcp_keepalive: false,
            tcp_ecn: false,
            socket_budget_bytes: 128 * 1024 * 1024,
        },
        t(2),
    );
    assert!(stack
        .interface(name("wan"))
        .expect("iface")
        .stack()
        .iface()
        .ipv6_addresses()
        .next()
        .is_none());
    // Re-enabling brings the link-local back.
    stack.apply_settings(NetworkSettings::default(), t(3));
    assert!(stack
        .interface(name("wan"))
        .expect("iface")
        .stack()
        .iface()
        .ipv6_addresses()
        .next()
        .is_some());
}

/// The device MAC of `managed_stack`'s single `wan` interface, as the wire
/// octets a [`NetInterfaceConfigMsg`] MAC selector carries.
const MAC_A_OCTETS: [u8; 6] = [0x02, 0xAA, 0, 0, 0, 0x01];

#[test]
fn interface_config_matches_by_mac_and_renames() {
    let mut stack = managed_stack();
    let msg = NetInterfaceConfigMsg {
        alias: name("lan0"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: Some([10, 0, 2, 2]),
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(2)).expect("applied");
    // The MAC-matched interface was renamed to the admin alias.
    assert!(stack.interface(name("wan")).is_none());
    let iface = stack.interface(name("lan0")).expect("renamed to lan0");
    assert_eq!(
        iface.stack().iface().ipv4(),
        Some((Ipv4Addr::new(10, 0, 2, 15), 24))
    );
}

#[test]
fn interface_config_matches_by_hardware_node_and_renames() {
    // An interface bound at a known hardware location (its register-window
    // base), auto-named `net0` at bind, is renamed by a `match.node`
    // configuration that names that same location — independent of MAC.
    let mut stack = empty_stack();
    stack
        .add_interface(name("net0"), facts(MAC_A), 0x0a00_3e00, t(0))
        .expect("net0");
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: Some(0x0a00_3e00),
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(1)).expect("applied");
    assert!(stack.interface(name("net0")).is_none());
    let iface = stack.interface(name("wan")).expect("renamed to wan");
    assert_eq!(
        iface.stack().iface().ipv4(),
        Some((Ipv4Addr::new(10, 0, 2, 15), 24))
    );
    // A configuration naming an unresolved hardware location matches no
    // interface (fail closed) rather than falling back to the alias.
    let miss = NetInterfaceConfigMsg {
        alias: name("lan"),
        match_mac: None,
        match_node: Some(0xdead_beef),
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&miss, t(1)),
        Err(Errno::NotFound)
    );
}

#[test]
fn interface_config_applies_by_alias_and_overrides_mtu() {
    let mut stack = managed_stack();
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [192, 168, 1, 10],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 9000,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(2)).expect("applied");
    let iface = stack.interface(name("wan")).expect("still wan");
    assert_eq!(
        iface.stack().iface().ipv4(),
        Some((Ipv4Addr::new(192, 168, 1, 10), 24))
    );
}

#[test]
fn interface_config_dhcp_starts_and_stops_the_client() {
    let mut stack = managed_stack();
    // Selecting DHCPv4 starts the client (IPv4 enabled, no address yet).
    let dhcp = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Dhcp,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&dhcp, t(1)).expect("applied");
    {
        let iface = stack.interface(name("wan")).expect("wan");
        assert!(iface.stack().dhcp_active(), "the DHCP client is running");
        assert!(iface.stack().iface().ipv4().is_none(), "no lease yet");
    }
    // Re-applying the same DHCP config is idempotent (client stays up).
    stack
        .apply_interface_config(&dhcp, t(2))
        .expect("re-applied");
    assert!(stack
        .interface(name("wan"))
        .expect("wan")
        .stack()
        .dhcp_active());
    // Switching to a static address stops the client.
    let static_cfg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack
        .apply_interface_config(&static_cfg, t(3))
        .expect("applied static");
    let iface = stack.interface(name("wan")).expect("wan");
    assert!(!iface.stack().dhcp_active(), "the DHCP client is stopped");
    assert_eq!(
        iface.stack().iface().ipv4(),
        Some((Ipv4Addr::new(10, 0, 2, 15), 24))
    );
}

#[test]
fn interface_config_dhcp6_starts_and_stops_the_client() {
    let mut stack = managed_stack();
    // Selecting DHCPv6 starts the client (IPv6 enabled — the link-local it
    // rides on forms — with no leased address yet).
    let dhcp6 = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Dhcp,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&dhcp6, t(1)).expect("applied");
    assert!(
        stack
            .interface(name("wan"))
            .expect("wan")
            .stack()
            .dhcp6_active(),
        "the DHCPv6 client is running"
    );
    // Re-applying the same DHCPv6 config is idempotent (client stays up).
    stack
        .apply_interface_config(&dhcp6, t(2))
        .expect("re-applied");
    assert!(stack
        .interface(name("wan"))
        .expect("wan")
        .stack()
        .dhcp6_active());
    // Switching to SLAAC stops the client.
    let slaac = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack
        .apply_interface_config(&slaac, t(3))
        .expect("applied slaac");
    assert!(
        !stack
            .interface(name("wan"))
            .expect("wan")
            .stack()
            .dhcp6_active(),
        "the DHCPv6 client is stopped"
    );
}

#[test]
fn interface_config_assigns_a_static_ipv6_address() {
    let mut stack = managed_stack();
    let addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Static {
            addr: addr.octets(),
            prefix: 64,
            gateway: None,
        },
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(2)).expect("applied");
    let has_addr = stack
        .interface(name("wan"))
        .expect("iface")
        .stack()
        .iface()
        .ipv6_addresses()
        .any(|info| info.addr == addr && info.prefix_len == 64);
    assert!(has_addr, "the static IPv6 address is assigned");
}

/// `wan`'s configuration taking `ipv4` and `ipv6`, naming it by alias.
fn wan_config(ipv4: NetIpv4Config, ipv6: NetIpv6Config) -> NetInterfaceConfigMsg {
    NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4,
        ipv6,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    }
}

/// The stack-wide policy with each family as given.
fn families(ipv4_enabled: bool, ipv6_enabled: bool) -> NetworkSettings {
    NetworkSettings {
        ipv4_enabled,
        ipv6_enabled,
        ..NetworkSettings::default()
    }
}

const STATIC_V4_A: NetIpv4Config = NetIpv4Config::Static {
    addr: [192, 168, 1, 10],
    prefix: 24,
    gateway: None,
};

/// A family is in effect only where the policy and the interface both have it,
/// whichever of the two is delivered last.
#[test]
fn a_family_needs_both_the_policy_and_the_interface() {
    let mut stack = managed_stack();
    stack.apply_settings(families(false, true), t(1));
    stack
        .apply_interface_config(&wan_config(NetIpv4Config::Dhcp, NetIpv6Config::Slaac), t(2))
        .expect("applied");
    let wan = |stack: &Netstack| {
        let engine = stack.interface(name("wan")).expect("wan").stack();
        (engine.ipv4_enabled(), engine.dhcp_active())
    };
    assert_eq!(wan(&stack), (false, false), "the policy has no IPv4");
    stack.apply_settings(families(true, true), t(3));
    assert_eq!(wan(&stack), (true, true), "and now it has");
    stack.apply_settings(families(false, true), t(4));
    assert_eq!(wan(&stack), (false, false), "its client stopped with it");

    stack.apply_settings(families(true, true), t(5));
    stack
        .apply_interface_config(
            &wan_config(NetIpv4Config::Disabled, NetIpv6Config::Slaac),
            t(6),
        )
        .expect("applied");
    stack.apply_settings(families(true, false), t(7));
    stack.apply_settings(families(true, true), t(8));
    assert_eq!(wan(&stack), (false, false), "the interface has no IPv4");
}

#[test]
fn a_static_address_returns_with_its_family() {
    const V6: [u8; 16] = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5];
    let mut stack = managed_stack();
    let config = wan_config(
        STATIC_V4_A,
        NetIpv6Config::Static {
            addr: V6,
            prefix: 64,
            gateway: None,
        },
    );
    stack
        .apply_interface_config(&config, t(1))
        .expect("applied");
    stack.apply_settings(families(false, false), t(2));
    let held = |stack: &Netstack| {
        let iface = stack.interface(name("wan")).expect("wan").stack().iface();
        (
            iface.ipv4().is_some(),
            iface
                .ipv6_addresses()
                .any(|held| held.addr == Ipv6Addr::from(V6)),
        )
    };
    assert_eq!(held(&stack), (false, false));
    stack.apply_settings(families(true, true), t(3));
    assert_eq!(held(&stack), (true, true));

    // Reconfigured without it, the address goes.
    stack
        .apply_interface_config(&wan_config(STATIC_V4_A, NetIpv6Config::Slaac), t(4))
        .expect("applied");
    assert_eq!(held(&stack), (true, false));
}

#[test]
fn an_address_given_by_hand_replaces_a_lease_and_returns_with_its_family() {
    let mut stack = managed_stack();
    stack
        .apply_interface_config(&wan_config(NetIpv4Config::Dhcp, NetIpv6Config::Slaac), t(1))
        .expect("applied");
    stack
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(2))
        .expect("assigned");
    stack.apply_settings(families(false, true), t(3));
    stack.apply_settings(families(true, true), t(4));
    let engine = stack.interface(name("wan")).expect("wan").stack();
    assert!(!engine.dhcp_active());
    assert_eq!(engine.iface().ipv4(), Some((V4_A, 24)));
}

#[test]
fn withdrawing_an_mtu_restores_the_devices_own() {
    let mut stack = managed_stack();
    let config = |mtu| NetInterfaceConfigMsg {
        mtu,
        ..wan_config(STATIC_V4_A, NetIpv6Config::Slaac)
    };
    let mss = |stack: &mut Netstack| {
        stack
            .interface_mut(name("wan"))
            .expect("wan")
            .stack_mut()
            .tcp_local_mss(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 11)), t(9))
    };
    stack
        .apply_interface_config(&config(1400), t(1))
        .expect("applied");
    assert_eq!(mss(&mut stack), Some(1360));
    stack
        .apply_interface_config(&config(0), t(2))
        .expect("applied");
    assert_eq!(mss(&mut stack), Some(1460));
}

#[test]
fn interface_config_reports_the_rename_it_performs() {
    // A driver channel is bound to an interface by name, so the service
    // layer must learn of a rename to retarget it — otherwise the renamed
    // interface can never be pumped again. The engine reports the rename;
    // this is the regression guard for that contract.
    let mut stack = empty_stack();
    stack
        .add_interface(name("net0"), facts(MAC_A), 0, t(0))
        .expect("add interface");
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    // The first apply renames the MAC-matched `net0` to its admin alias.
    let renamed = stack.apply_interface_config(&msg, t(2)).expect("applied");
    assert_eq!(renamed, Some((name("net0"), name("wan"))));
    // Re-applying the same config (the interface already bears `wan`) is a
    // no-op rename, so the service layer retargets nothing.
    let again = stack.apply_interface_config(&msg, t(3)).expect("applied");
    assert_eq!(again, None);
}

#[test]
fn interface_config_disables_both_families() {
    let mut stack = managed_stack();
    // Start with a v4 assignment so disabling actually removes something.
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 0, 2],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Slaac,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(2),
        )
        .expect("seed");
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Disabled,
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(3),
        )
        .expect("disable");
    let iface = stack.interface(name("wan")).expect("iface");
    assert_eq!(iface.stack().iface().ipv4(), None);
    assert!(iface.stack().iface().ipv6_addresses().next().is_none());
}

#[test]
fn interface_config_selects_a_radio_by_its_own_address_not_its_private_one() {
    let mut stack = empty_stack();
    let radio = DeviceFacts {
        medium: LinkMedium::Wireless,
        permanent: MAC_A,
        ..facts(MAC_B)
    };
    stack
        .add_interface(name("wlan0"), radio, 0, t(0))
        .expect("add interface");
    let config = |mac: MacAddress| NetInterfaceConfigMsg {
        alias: name("wifi"),
        match_mac: Some(*mac.as_octets()),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&config(MAC_B), t(1)),
        Err(Errno::NotFound),
        "the address it sends from on this network names nothing"
    );
    assert_eq!(
        stack.apply_interface_config(&config(MAC_A), t(2)),
        Ok(Some((name("wlan0"), name("wifi"))))
    );
}

#[test]
fn interface_config_not_found_for_an_unknown_mac() {
    let mut stack = managed_stack();
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: Some([0xde, 0xad, 0xbe, 0xef, 0, 0]),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&msg, t(2)),
        Err(Errno::NotFound)
    );
}

#[test]
fn interface_config_leaves_state_untouched_on_a_refusal() {
    let mut stack = managed_stack();
    // A first, valid application.
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 2, 15],
                    prefix: 24,
                    gateway: Some([10, 0, 2, 2]),
                },
                ipv6: NetIpv6Config::Slaac,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(2),
        )
        .expect("first apply");
    // A second application with an off-subnet gateway fails validation
    // before any state is touched.
    let bad = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 20],
            prefix: 24,
            gateway: Some([10, 9, 9, 9]),
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&bad, t(3)),
        Err(Errno::OutOfRange)
    );
    // The first assignment is intact — the refusal was atomic.
    assert_eq!(
        stack
            .interface(name("wan"))
            .expect("iface")
            .stack()
            .iface()
            .ipv4(),
        Some((Ipv4Addr::new(10, 0, 2, 15), 24))
    );
}

#[test]
fn interface_config_is_idempotent() {
    let mut stack = managed_stack();
    let addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 5);
    let msg = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Static {
            addr: addr.octets(),
            prefix: 64,
            gateway: None,
        },
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&msg, t(2)).expect("first");
    stack
        .apply_interface_config(&msg, t(3))
        .expect("re-applying the same config is a success, not a duplicate");
    let count = stack
        .interface(name("wan"))
        .expect("iface")
        .stack()
        .iface()
        .ipv6_addresses()
        .filter(|info| info.addr == addr)
        .count();
    assert_eq!(count, 1, "the static address is present exactly once");
}

#[test]
fn interface_config_rejects_an_alias_already_taken() {
    let mut stack = empty_stack();
    stack
        .add_interface(name("wan"), facts(MAC_A), 0, t(0))
        .expect("wan");
    stack
        .add_interface(name("eth1"), facts(MAC_B), 0, t(0))
        .expect("eth1");
    // Renaming MAC_A's interface to the already-taken `eth1` alias fails.
    let msg = NetInterfaceConfigMsg {
        alias: name("eth1"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&msg, t(1)),
        Err(Errno::AlreadyExists)
    );
    // Both interfaces keep their names (the refusal changed nothing).
    assert!(stack.interface(name("wan")).is_some());
    assert!(stack.interface(name("eth1")).is_some());
}

#[test]
fn listen_config_maps_the_syncookie_keepalive_and_ecn_policy() {
    use crate::socket::listen_config;
    use tairix_net::tcp::listen::ListenConfig;
    // `always` holds no half-open state (every SYN → stateless cookie); with
    // keepalive and ECN on, accepted connections carry both in their template.
    let always = listen_config(
        NetworkSettings {
            ipv4_enabled: true,
            ipv6_enabled: true,
            syncookies_always: true,
            ipv6_privacy: false,
            tcp_keepalive: true,
            tcp_ecn: true,
            socket_budget_bytes: 128 * 1024 * 1024,
        },
        u64::from(u32::MAX),
    )
    .expect("a generous allowance affords a listener");
    assert_eq!(always.max_half_open, 0);
    assert!(
        always.template.enable_keepalive,
        "net.tcp.keepalive true enables keepalive on accepted connections"
    );
    assert!(
        always.template.enable_ecn,
        "net.tcp.ecn true negotiates ECN on accepted connections"
    );
    // `auto` keeps the bounded default backlog; keepalive and ECN off leave
    // the template's keepalive disabled (RFC 1122 §4.2.3.6 default) and the
    // connection Not-ECT.
    let auto = listen_config(
        NetworkSettings {
            ipv4_enabled: true,
            ipv6_enabled: true,
            syncookies_always: false,
            ipv6_privacy: false,
            tcp_keepalive: false,
            tcp_ecn: false,
            socket_budget_bytes: 128 * 1024 * 1024,
        },
        u64::from(u32::MAX),
    )
    .expect("a generous allowance affords a listener");
    assert_eq!(auto.max_half_open, ListenConfig::default().max_half_open);
    assert!(
        !auto.template.enable_keepalive,
        "net.tcp.keepalive false leaves accepted connections unprobed"
    );
    assert!(
        !auto.template.enable_ecn,
        "net.tcp.ecn false leaves accepted connections Not-ECT"
    );
}

// --- Link aggregation (bonds) ---------------------------------------

const MAC_C: MacAddress = MacAddress([0x02, 0xCC, 0, 0, 0, 0x03]);

/// Build a bond-configuration message over the named members.
fn bond_cfg(
    members: &[&str],
    mode: NetBondMode,
    monitor_secs: i64,
    primary: Option<&str>,
) -> NetBondConfigMsg {
    let mut table = [[0u8; IF_NAME_LEN]; NET_BOND_MAX_MEMBERS];
    for (index, member) in members.iter().enumerate() {
        table[index] = name(member);
    }
    NetBondConfigMsg {
        alias: name("bond0"),
        mode,
        monitor_interval: Duration64::from_secs(monitor_secs),
        primary: primary.map(name),
        members: table,
        member_count: u8::try_from(members.len()).expect("member count fits u8"),
    }
}

/// A `Netstack` with `eth0`/`eth1` composed into an active-backup `bond0`
/// (primary `eth0`, 1 s monitor) and **no** address on the bond, with
/// neither member yet admitted.
fn two_member_bond_unaddressed() -> Netstack {
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
        .expect("eth0");
    stack
        .add_interface(name("eth1"), facts(MAC_B), 0, t(0))
        .expect("eth1");
    stack
        .apply_bond_config(
            &bond_cfg(
                &["eth0", "eth1"],
                NetBondMode::ActiveBackup,
                1,
                Some("eth0"),
            ),
            t(0),
        )
        .expect("compose bond");
    stack
}

/// [`two_member_bond_unaddressed`] plus a static IPv4 address on the bond,
/// with both members admitted past the up-delay.
fn two_member_bond() -> Netstack {
    let mut stack = two_member_bond_unaddressed();
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("bond0"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 2, 15],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(0),
        )
        .expect("bond address");
    // Admit both members past the anti-flap up-delay.
    stack.advance_bonds(t(2));
    stack
}

/// Pump `iface` until the engine stops producing frames, so a following
/// pump is genuinely receive-only and rings no doorbell.
fn settle<F: FrameService>(stack: &mut Netstack, iface: &[u8; IF_NAME_LEN], fs: &mut F) {
    for step in 0..8 {
        stack
            .service_interface(*iface, fs, t(step), ServiceHint::default())
            .expect("settle pump");
    }
}

#[test]
fn a_pump_names_the_logical_interface_its_events_arrived_on() {
    // A member NIC has no stack of its own, so a datagram it carries
    // arrived on the bond; a plain interface names itself.
    let mut bonded = two_member_bond();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    let outcome = bonded
        .service_interface(name("eth1"), &mut fs, t(3), ServiceHint::default())
        .expect("member pump");
    assert_eq!(outcome.interface, name("bond0"));

    let mut plain = managed_stack();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    let outcome = plain
        .service_interface(name("wan"), &mut fs, t(1), ServiceHint::default())
        .expect("plain pump");
    assert_eq!(outcome.interface, name("wan"));
}

#[test]
fn binding_a_datagram_socket_widens_the_broadcast_ports_the_driver_admits() {
    // The publish chain a bound socket depends on: the socket table names
    // the port, the interface engine takes it, and the pump pushes it to
    // the device's pre-filter — so a broadcast datagram to that port is no
    // longer shed a hop before the stack could deliver it.
    let mut stack = managed_stack();
    let mut svc = socket_service();
    let mut ent = || 0x2222_u32;
    let mut reply = vec![0u8; 256];
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    let before = fs.rx_filter.expect("a policy is pushed at settle");
    assert!(!before.admits_broadcast_port(9999));

    let out = svc_serve(
        &mut svc,
        &mut stack,
        &net_caller(1),
        &mut ent,
        SocketRequest::Socket {
            family: NetAddrFamily::V4,
            sock_type: SocketType::Datagram,
            deliver_port: 0x5000,
        },
        &mut reply,
        t(1),
    )
    .expect("open");
    let id = decode_socket_reply(&reply[..out.len]).expect("id");
    svc_serve(
        &mut svc,
        &mut stack,
        &net_caller(1),
        &mut ent,
        SocketRequest::Bind {
            socket: id,
            local: v4_addr(0, 0, 0, 0, 9999),
        },
        &mut reply,
        t(1),
    )
    .expect("bind");

    settle(&mut stack, &name("wan"), &mut fs);
    let after = fs.rx_filter.expect("policy");
    assert!(
        after.admits_broadcast_port(9999),
        "the bound port must reach the device filter"
    );

    // Closing it narrows the filter again, so a port nothing holds stops
    // costing a wake.
    svc_serve(
        &mut svc,
        &mut stack,
        &net_caller(1),
        &mut ent,
        SocketRequest::Close { socket: id },
        &mut reply,
        t(2),
    )
    .expect("close");
    settle(&mut stack, &name("wan"), &mut fs);
    assert!(!fs.rx_filter.expect("policy").admits_broadcast_port(9999));
}

/// A managed `wan` with a static address and no IPv6: it has nothing of its
/// own to send, so a pump of it is genuinely receive-only.
fn receive_only_wan() -> Netstack {
    let mut stack = managed_stack();
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 2, 15],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(0),
        )
        .expect("static address");
    stack
}

/// A notify saying the link changed makes the pump doorbell and take the link
/// from the reply, the one report ordered with the stack's own calls; with no
/// change notified the link stays as recorded and no doorbell rings.
///
/// Regression: the link rode the notify, so one that waited in the port
/// behind a newer `Service` reply set the older link over it.
#[test]
fn a_notified_link_change_is_learned_from_the_doorbells_reply() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut up = HarvestedService::new(LinkNet::new(), &mut region);
    settle(&mut stack, &name("wan"), &mut up);
    let mut pulled = LinkNet::new();
    pulled.set_link(LinkState::Down);
    let mut region = rings_region();
    let mut down = HarvestedService::new(pulled, &mut region);
    stack
        .service_interface(name("wan"), &mut down, t(9), ServiceHint::default())
        .expect("a pump with nothing notified");
    assert_eq!(down.doorbells, 0);
    assert!(recorded_up(&stack, "wan"), "nothing reported a change");
    stack
        .service_interface(
            name("wan"),
            &mut down,
            t(10),
            ServiceHint {
                link_changed: true,
                ..ServiceHint::default()
            },
        )
        .expect("a pump told the link changed");
    assert_eq!(down.doorbells, 1, "the change is learned from a reply");
    assert!(!recorded_up(&stack, "wan"));
}

/// The reply to the frames a rejoin sends reports the link too, so one that
/// went down as they went is followed.
///
/// Regression: that reply was dropped, and a driver that has reported a link
/// does not report it again.
#[test]
fn a_link_lost_as_the_rejoin_sends_is_followed() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(LinkNet::new(), &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    fs.inner.net_mut().attach(7, false, MAC_A);
    fs.inner.net_mut().drops_on_send = true;
    stack
        .service_interface(
            name("wan"),
            &mut fs,
            t(9),
            ServiceHint {
                link_changed: true,
                ..ServiceHint::default()
            },
        )
        .expect("a pump told the link moved");
    assert!(!fs.inner.net().drops_on_send, "the rejoin sent");
    assert!(!recorded_up(&stack, "wan"), "the rejoin's reply said down");
}

/// A channel that answers again after it stopped serving learns its link
/// afresh from the reply, since nothing recorded it while it was gone.
///
/// Regression: the first pump after the loss trusted the link recorded down
/// and rang no doorbell, so a channel that only received stayed down.
#[test]
fn a_channel_back_after_a_loss_learns_its_link_afresh() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(LinkNet::new(), &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    let _ = stack.on_link_change(name("wan"), LinkState::Down, t(9));
    stack
        .service_interface(name("wan"), &mut fs, t(10), ServiceHint::default())
        .expect("a pump told nothing");
    assert!(!recorded_up(&stack, "wan"), "no reply said otherwise");
    stack
        .service_interface(
            name("wan"),
            &mut fs,
            t(11),
            ServiceHint::default().after_loss(),
        )
        .expect("the first pump after the loss");
    assert!(recorded_up(&stack, "wan"), "the reply's link");
}

#[test]
fn only_a_momentary_refusal_leaves_a_channel_in_place() {
    for momentary in [
        Errno::WouldBlock,
        Errno::Busy,
        Errno::TimedOut,
        Errno::OutOfMemory,
    ] {
        assert!(pump_retries(momentary), "{momentary:?}");
    }
    for gone in [
        Errno::NotFound,
        Errno::BrokenPipe,
        Errno::NotConnected,
        Errno::DeviceFault,
        Errno::BadMagic,
    ] {
        assert!(!pump_retries(gone), "{gone:?}");
    }
}

/// The pre-filter count only grows over a channel's life, so a notify that
/// waited in the port behind a newer report cannot take it back.
#[test]
fn a_notify_behind_a_newer_count_cannot_take_it_back() {
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    for (at, filtered) in [(9, 100), (10, 90)] {
        stack
            .service_interface(
                name("wan"),
                &mut fs,
                t(at),
                ServiceHint {
                    filtered: Some(filtered),
                    ..ServiceHint::default()
                },
            )
            .expect("notify-driven pump");
    }
    assert_eq!(stack.counters_records(0, 8)[0].counters.rx_filtered, 100);
}

#[test]
fn a_notify_refreshes_the_pre_filter_count_with_no_doorbell() {
    // The defect this closes: a pure receive deliberately rings no
    // doorbell, so a count carried only on the `Service` reply left
    // `stats:net/<iface>/rx.filtered` frozen at whatever the last transmit
    // happened to observe — which is the only figure an operator has for
    // what the filter is shedding.
    let mut stack = receive_only_wan();
    let mut region = rings_region();
    let mut fs = HarvestedService::new(QuietNet, &mut region);
    settle(&mut stack, &name("wan"), &mut fs);
    let before = fs.doorbells;

    stack
        .service_interface(
            name("wan"),
            &mut fs,
            t(9),
            ServiceHint {
                filtered: Some(4242),
                ..ServiceHint::default()
            },
        )
        .expect("notify-driven pump");

    assert_eq!(
        fs.doorbells, before,
        "a receive-only pump rings no doorbell"
    );
    assert_eq!(
        stack.counters_records(0, 8)[0].counters.rx_filtered,
        4242,
        "so the notify is the only thing that can refresh the count"
    );
}

#[test]
fn a_bond_reports_the_sum_of_its_members_pre_filter_counts() {
    // A bond has no device of its own and every other counter on its record
    // aggregates its members, so recording one member's cumulative figure
    // on the bond made it oscillate between them and left the member rows
    // reading zero.
    let mut stack = two_member_bond();
    for (member, filtered) in [("eth0", 5u64), ("eth1", 7u64)] {
        let mut region = rings_region();
        let mut fs = HarvestedService::new(QuietNet, &mut region);
        stack
            .service_interface(
                name(member),
                &mut fs,
                t(3),
                ServiceHint {
                    filtered: Some(filtered),
                    ..ServiceHint::default()
                },
            )
            .expect("member pump");
    }

    let by_name = |want: &str| {
        stack
            .counters_records(0, 8)
            .into_iter()
            .find(|r| r.name == name(want))
            .expect("record")
            .counters
            .rx_filtered
    };
    assert_eq!(by_name("eth0"), 5);
    assert_eq!(by_name("eth1"), 7);
    assert_eq!(by_name("bond0"), 12, "the bond sums its members' devices");
}

#[test]
fn a_bond_composes_and_admits_its_members_after_the_up_delay() {
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
        .expect("eth0");
    stack
        .add_interface(name("eth1"), facts(MAC_B), 0, t(0))
        .expect("eth1");
    stack
        .apply_bond_config(
            &bond_cfg(
                &["eth0", "eth1"],
                NetBondMode::ActiveBackup,
                1,
                Some("eth0"),
            ),
            t(0),
        )
        .expect("compose");
    // The anti-flap up-delay keeps the bond down until a member has been
    // continuously up for the monitor interval.
    assert_eq!(stack.bond_active_member(name("bond0")), None);
    assert_eq!(stack.channel_for(name("bond0")), None);
    // The monitor's deadline is armed (a member awaits admission).
    assert!(stack.next_deadline().is_some());
    // After the interval both are admitted; the primary carries the path.
    stack.advance_bonds(t(2));
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth0")));
    assert_eq!(stack.channel_for(name("bond0")), Some(name("eth0")));
}

#[test]
fn a_bond_config_defers_until_all_members_are_present() {
    let mut stack = empty_stack();
    stack
        .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
        .expect("eth0");
    // eth1 has not bound yet: the bond composition retries (NotFound).
    assert_eq!(
        stack.apply_bond_config(
            &bond_cfg(&["eth0", "eth1"], NetBondMode::ActiveBackup, 1, None),
            t(0),
        ),
        Err(Errno::NotFound)
    );
    assert!(stack.interface(name("bond0")).is_none());
}

#[test]
fn a_bond_is_reported_as_a_bond_and_its_members_hold_no_addresses() {
    let stack = two_member_bond();
    let facts = stack.facts_records(0, 8);
    assert!(facts
        .iter()
        .any(|f| f.name == name("bond0") && f.kind == NetIfKind::Bond));
    let state = stack.state_records(0, 8);
    // The bond owns the address; the members hold none.
    let bond = state
        .iter()
        .find(|s| s.name == name("bond0"))
        .expect("bond");
    assert!(bond.link_up);
    assert!(bond.addr_count >= 1);
    for member in ["eth0", "eth1"] {
        let record = state
            .iter()
            .find(|s| s.name == name(member))
            .expect("member");
        assert_eq!(record.addr_count, 0, "a member holds no addresses");
    }
}

#[test]
fn a_bond_member_refuses_direct_addressing() {
    let mut stack = two_member_bond();
    assert_eq!(
        stack.addr_add(name("eth0"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(3)),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        stack.route_add(
            name("eth0"),
            NetAddrFamily::V4,
            0,
            [0; 16],
            Some(v4_bytes(V4_B))
        ),
        Err(Errno::PermissionDenied)
    );
    let msg = NetInterfaceConfigMsg {
        alias: name("eth0"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: [10, 0, 0, 2],
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&msg, t(3)),
        Err(Errno::PermissionDenied)
    );
}

/// Whether `frame` carries ARP.
fn is_arp(frame: &[u8]) -> bool {
    frame.get(12..14) == Some(&[0x08, 0x06][..])
}

/// A broadcast ARP request from [`MAC_C`] at [`V4_B`] for `target`.
fn arp_request_for(target: Ipv4Addr) -> Vec<u8> {
    use tairix_net::arp::{ArpPacket, ARP_PACKET_LEN, OP_REQUEST};
    let mut frame = vec![0u8; 14 + ARP_PACKET_LEN];
    frame[..6].copy_from_slice(MacAddress::BROADCAST.as_octets());
    frame[6..12].copy_from_slice(MAC_C.as_octets());
    frame[12..14].copy_from_slice(&[0x08, 0x06]);
    ArpPacket {
        operation: OP_REQUEST,
        sender_hardware: MAC_C,
        sender_protocol: V4_B,
        target_hardware: MacAddress([0; 6]),
        target_protocol: target,
    }
    .write(&mut frame[14..])
    .expect("an ARP packet fits");
    frame
}

/// Stand in for a driver's interrupt: put `frame`, heard on `attachment`, on
/// `fs`'s receive ring.
fn receive(fs: &mut impl FrameService, attachment: u32, frame: &[u8]) {
    let mut rings =
        FrameRings::bind(fs.region(), GEOMETRY, BufferClass::NonSensitive).expect("bind");
    rings
        .rx_ring(0)
        .expect("rx0")
        .push(attachment, frame)
        .expect("received");
}

/// A member's link that went down and came back between two reports reaches
/// its bond as both, so the bond fails over and readmits it rather than
/// carrying on as though nothing had happened.
#[test]
fn a_member_link_that_bounced_between_reports_is_told_as_down_then_up() {
    let mut stack = two_member_bond();
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    let mut pump = |fs: &mut LocalFrameService<'_, LinkNet>, at| {
        stack
            .service_interface(name("eth0"), fs, t(at), ServiceHint::default())
            .expect("pump")
            .member_link
    };
    assert_eq!(pump(&mut fs, 3), None);
    fs.net_mut().attach(0, false, MAC_A);
    assert_eq!(pump(&mut fs, 4), Some(MemberLink::Bounced));
    assert_eq!(
        MemberLink::Bounced.states(),
        [LinkState::Down, LinkState::Up]
    );
}

/// Regression: a member whose link moved while it was enrolled was released
/// as joined on the new attachment while its stack still held the old one, so
/// it dropped every frame it heard and the device every frame it sent.
#[test]
fn a_member_released_after_its_link_moved_rejoins_where_it_is() {
    let mut stack = two_member_bond();
    let mut region = rings_region();
    let mut fs = local_service_link(LinkNet::new(), &mut region);
    fs.net_mut().attach(0, false, MAC_A);
    stack
        .service_interface(name("eth0"), &mut fs, t(3), ServiceHint::default())
        .expect("the member's report");
    stack
        .add_interface(name("eth2"), facts(MAC_C), 0, t(4))
        .expect("eth2");
    stack
        .apply_bond_config(
            &bond_cfg(
                &["eth1", "eth2"],
                NetBondMode::ActiveBackup,
                1,
                Some("eth1"),
            ),
            t(4),
        )
        .expect("eth0 released");
    stack
        .service_interface(name("eth0"), &mut fs, t(5), ServiceHint::default())
        .expect("pump");
    assert_eq!(
        stack
            .interface(name("eth0"))
            .expect("eth0")
            .stack()
            .attachment(),
        Some(ATTACHED + 1),
        "its stack belongs to the attachment its device is on"
    );
}

/// A member device that returns was gone in between: its bond fails over
/// from it, and takes it back only past its up-delay.
#[test]
fn a_returning_member_leaves_its_bond_before_it_comes_back() {
    let mut stack = two_member_bond();
    assert_eq!(stack.channel_for(name("bond0")), Some(name("eth0")));
    let change = stack
        .readopt_device(name("eth0"), facts(MAC_A), t(3))
        .expect("the member returns");
    assert!(change.path_changed);
    assert_eq!(stack.channel_for(name("bond0")), Some(name("eth1")));
}

#[test]
fn an_announcement_owed_at_a_failover_leaves_by_the_new_path() {
    // The bond announced itself as it came up, at 2 s, so a failover half a
    // second later owes its announcement until a retransmission interval has
    // passed.
    let mut stack = two_member_bond();
    let change =
        stack.set_member_link(name("eth0"), LinkState::Down, Duration64::from_millis(2500));
    assert!(change.path_changed);
    assert!(change.announcements.is_empty(), "owed, not sent");

    let mut failed_region = rings_region();
    let mut down = LinkNet::new();
    down.set_link(LinkState::Down);
    let mut failed = local_service_link(down, &mut failed_region);
    stack
        .service_interface(name("eth0"), &mut failed, t(4), ServiceHint::default())
        .expect("pump the member that failed");
    assert!(
        !failed.net().sent.iter().any(|frame| is_arp(frame)),
        "nothing of the bond's leaves by the member that failed"
    );

    let mut path_region = rings_region();
    let mut path = local_service_link(LinkNet::new(), &mut path_region);
    stack
        .service_interface(name("eth1"), &mut path, t(4), ServiceHint::default())
        .expect("pump the path");
    assert!(
        path.net().sent.iter().any(|frame| is_arp(frame)),
        "the owed announcement leaves by the path"
    );
}

#[test]
fn a_backup_member_hears_nothing_for_its_bond() {
    // A switch floods a broadcast to every port, so only the active member's
    // copy is the bond's: answering the backup's as well would teach the
    // switch the bond's address on the wrong port.
    let mut stack = two_member_bond();
    let mut backup_region = rings_region();
    let mut backup = local_service_link(LinkNet::new(), &mut backup_region);
    receive(&mut backup, ATTACHED, &arp_request_for(V4_A));
    let outcome = stack
        .service_interface(name("eth1"), &mut backup, t(3), ServiceHint::default())
        .expect("pump the backup");
    assert!(outcome.events.is_empty());
    assert!(
        !backup.net().sent.iter().any(|frame| is_arp(frame)),
        "the backup's copy is not answered"
    );

    let mut active_region = rings_region();
    let mut active = local_service_link(LinkNet::new(), &mut active_region);
    receive(&mut active, ATTACHED, &arp_request_for(V4_A));
    stack
        .service_interface(name("eth0"), &mut active, t(3), ServiceHint::default())
        .expect("pump the active member");
    assert!(
        active.net().sent.iter().any(|frame| is_arp(frame)),
        "the active member's copy is answered"
    );
}

#[test]
fn a_member_that_stopped_carrying_hands_its_frames_to_the_one_that_does() {
    let mut stack = two_member_bond();
    assert_eq!(stack.channel_for(name("eth0")), Some(name("eth0")));
    assert_eq!(
        stack.channel_for(name("eth1")),
        Some(name("eth0")),
        "a backup carries nothing"
    );
    stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    assert_eq!(stack.channel_for(name("eth0")), Some(name("eth1")));
    assert_eq!(stack.channel_for(name("eth1")), Some(name("eth1")));
    stack.set_member_link(name("eth1"), LinkState::Down, t(3));
    assert_eq!(stack.channel_for(name("eth0")), None, "nothing carries");
    assert_eq!(stack.channel_for(name("nope")), None);
    assert_eq!(managed_stack().channel_for(name("wan")), Some(name("wan")));
}

#[test]
fn a_connection_keeps_to_the_bond_member_its_flow_selects() {
    use tairix_net::addr::Ecn;
    use tairix_net::tcp::{SeqNumber, TcpFlags, TcpOptions, TcpSegmentMeta};
    let mut stack = two_member_bond_unaddressed();
    stack
        .apply_bond_config(
            &bond_cfg(&["eth0", "eth1"], NetBondMode::Balance, 1, None),
            t(0),
        )
        .expect("balance");
    stack
        .addr_add(name("bond0"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(0))
        .expect("bond address");
    stack.advance_bonds(t(2));
    let mut tag_of = |port: u16| {
        let meta = TcpSegmentMeta {
            source_port: port,
            destination_port: 80,
            seq: SeqNumber::new(1),
            ack: SeqNumber::new(0),
            flags: TcpFlags::SYN,
            window: 1024,
            urgent: 0,
            options: TcpOptions::default(),
        };
        let mut tx = FrameBatch::new();
        stack.send_tcp_on(
            name("bond0"),
            IpAddr::V4(V4_A),
            IpAddr::V4(V4_B),
            &meta,
            &[],
            None,
            Ecn::NotEct,
            t(3),
            &mut tx,
        )
    };
    let mut members = Vec::new();
    for port in 40_000..40_016 {
        let tag = tag_of(port).expect("sent");
        assert_eq!(tag_of(port), Ok(tag), "one flow keeps to one member");
        assert!(tag == name("eth0") || tag == name("eth1"));
        if !members.contains(&tag) {
            members.push(tag);
        }
    }
    assert_eq!(members.len(), 2, "flows spread across the members");
}

#[test]
fn an_engine_whose_link_is_down_still_runs_out_its_lease() {
    // No pump speaks for an interface whose link is down, so a lease would
    // never run out, and its lapsed deadline would wake the service forever.
    let mut stack = managed_stack();
    let dhcp = NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Dhcp,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: DiscoveryPosture::Browse,
    };
    stack.apply_interface_config(&dhcp, t(0)).expect("applied");
    let mut region = rings_region();
    let mut fs = local_service_generic(
        DhcpServerNet::naming(Ipv4Addr::new(192, 168, 66, 1)),
        &mut region,
    );
    for at in 0..3 {
        stack
            .service_interface(name("wan"), &mut fs, t(at), ServiceHint::default())
            .expect("pump");
    }
    assert!(stack
        .interface(name("wan"))
        .expect("wan")
        .stack()
        .has_ipv4_source());
    stack.on_link_change(name("wan"), LinkState::Down, t(5));
    let at = t(3600 + 60);
    let lapsed = |stack: &Netstack| {
        stack.next_deadline().is_some_and(|deadline| {
            deadline.saturating_total_nanos() <= at.saturating_total_nanos()
        })
    };
    assert!(lapsed(&stack), "the lease runs out while the link is down");
    let reported = stack.advance_unlinked(at);
    assert!(reported
        .iter()
        .any(|(iface, event)| *iface == name("wan") && matches!(event, StackEvent::DhcpLeaseLost)));
    assert!(
        !lapsed(&stack),
        "nothing lapsed is left to wake the service"
    );
    assert!(!stack
        .interface(name("wan"))
        .expect("wan")
        .stack()
        .has_ipv4_source());
}

#[test]
fn a_bond_fails_over_immediately_and_announces_the_new_path() {
    let mut stack = two_member_bond();
    // Kill the active member: the transmit path fails over at once.
    let change = stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth1")));
    assert_eq!(stack.channel_for(name("bond0")), Some(name("eth1")));
    // The transition is a path change, never a bring-up: the bond was
    // already carrying traffic when the member died.
    assert!(change.path_changed && !change.came_up && !change.went_down);
    // A gratuitous announcement (the bond's own address) goes out the new
    // member so peers relearn the path.
    assert!(
        change
            .announcements
            .iter()
            .any(|(member, frames)| *member == name("eth1") && !frames.is_empty()),
        "gratuitous announcement emitted on the new member"
    );
    // The failed member is no longer eligible.
    let health = stack.bond_member_health(name("bond0")).expect("bond");
    let eth0 = health.iter().find(|h| h.member == name("eth0")).unwrap();
    assert!(!eth0.link_up && !eth0.eligible);
}

#[test]
fn bond_members_are_listed_with_health_and_are_broker_gated() {
    let mut stack = two_member_bond();
    // The producer emits one record per member, tagged to the bond, with
    // eth0 (the primary) active and both members eligible after the delay.
    let records = stack.bond_member_records(0, 8);
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.bond == name("bond0")));
    let eth0 = records.iter().find(|r| r.member == name("eth0")).unwrap();
    assert!(eth0.active && eth0.link_up && eth0.eligible);
    let eth1 = records.iter().find(|r| r.member == name("eth1")).unwrap();
    assert!(!eth1.active && eth1.link_up && eth1.eligible);

    // Failover moves the active flag and drops the failed member's health.
    stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    let records = stack.bond_member_records(0, 8);
    assert!(
        records
            .iter()
            .find(|r| r.member == name("eth1"))
            .unwrap()
            .active
    );
    let eth0 = records.iter().find(|r| r.member == name("eth0")).unwrap();
    assert!(!eth0.active && !eth0.link_up && !eth0.eligible);

    // Paging: offset skips, limit truncates, past-end is empty.
    assert_eq!(stack.bond_member_records(1, 8).len(), 1);
    assert_eq!(stack.bond_member_records(0, 1).len(), 1);
    assert!(stack.bond_member_records(2, 8).is_empty());

    // The `BondMembers` dispatch is a broker read: SYSINFO_INTROSPECT
    // succeeds, an admin capability does not.
    let svc = socket_service();
    let sink = RecordingSink::new();
    let request = NetstackRequest::BondMembers {
        offset: 0,
        limit: 8,
    };
    let mut reply = [0u8; NETSTACK_MAX_REPLY];
    let len = serve(
        &mut stack,
        &svc,
        &broker(),
        &sink,
        &request.to_le_bytes(),
        &mut reply,
        t(3),
    )
    .expect("broker read");
    let (count, body) = decode_page_reply(
        &reply[..len],
        NetBondMemberRecord::WIRE_LEN,
        NETSTACK_LIST_LIMIT_MAX,
    )
    .expect("page");
    assert_eq!(count, 2);
    assert_eq!(
        NetBondMemberRecord::from_bytes(body).expect("record").bond,
        name("bond0")
    );
    assert_eq!(
        serve(
            &mut stack,
            &svc,
            &admin(),
            &sink,
            &request.to_le_bytes(),
            &mut reply,
            t(3),
        ),
        Err(Errno::PermissionDenied),
        "an admin capability does not open the bond-members listing"
    );
}

#[test]
fn a_bond_loses_its_link_when_the_last_member_dies() {
    let mut stack = two_member_bond();
    stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    let change = stack.set_member_link(name("eth1"), LinkState::Down, t(3));
    // No eligible member: the bond is down and transmit fails closed.
    assert_eq!(stack.bond_active_member(name("bond0")), None);
    assert_eq!(stack.channel_for(name("bond0")), None);
    let state = stack.state_records(0, 8);
    let bond = state.iter().find(|s| s.name == name("bond0")).unwrap();
    assert!(!bond.link_up);
    // Losing the last member is its own reportable transition. It can
    // announce nothing (no member to announce on), so the report is the
    // only way the service can audit it.
    assert!(change.went_down && !change.path_changed && !change.came_up);
    assert!(change.announcements.is_empty());
}

/// Regression: the service audited a bond transition only when it produced
/// gratuitous announcement frames, so a path change on a bond with nothing
/// announceable — no address yet, or an IPv6 address still in DAD — went
/// unrecorded. The transition is the fact; the frames are a consequence.
#[test]
fn a_bond_transition_is_reported_even_when_it_announces_nothing() {
    let mut stack = two_member_bond_unaddressed();

    // Bring-up: the bond acquires its first eligible member. It holds no
    // address, so there is nothing to announce — but the transition stands.
    let change = stack.advance_bonds(t(2));
    assert!(
        change.came_up && !change.path_changed && !change.went_down,
        "the first admission is a bring-up"
    );
    assert!(
        change.announcements.is_empty(),
        "an address-less bond announces nothing"
    );
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth0")));

    // Failover: the active member dies. Still nothing to announce, still a
    // reportable path change.
    let change = stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    assert!(change.path_changed && !change.came_up && !change.went_down);
    assert!(change.announcements.is_empty());
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth1")));
}

/// Regression: a bond's ordinary bring-up was reported as a path change, so
/// the audit trail — and the bond QEMU vertical's failover witness — could
/// not tell a bond acquiring its first member from a live member dying.
#[test]
fn composing_a_bond_reports_a_bring_up_not_a_failover() {
    let mut stack = two_member_bond_unaddressed();
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("bond0"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 2, 15],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(0),
        )
        .expect("bond address");

    // The monitor sweep that admits the members brings the bond up. It does
    // announce (the bond holds an address), which is exactly the case that
    // used to masquerade as a failover.
    let change = stack.advance_bonds(t(2));
    assert!(
        change.came_up && !change.path_changed,
        "bring-up is not a failover"
    );
    assert!(
        !change.announcements.is_empty(),
        "an addressed bond announces its presence on coming up"
    );

    // A second sweep with nothing to admit reports nothing at all.
    let change = stack.advance_bonds(t(3));
    assert!(!change.came_up && !change.path_changed && !change.went_down);
}

#[test]
fn failback_to_the_primary_is_deliberate_not_flapping() {
    let mut stack = two_member_bond();
    stack.set_member_link(name("eth0"), LinkState::Down, t(3));
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth1")));
    // The primary recovers but is not readmitted instantly (anti-flap);
    // eth1 keeps the path until the up-delay elapses.
    stack.set_member_link(name("eth0"), LinkState::Up, t(4));
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth1")));
    // After the up-delay the primary reclaims the transmit path.
    stack.advance_bonds(t(6));
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth0")));
}

#[test]
fn a_bond_reload_changes_primary_and_membership() {
    let mut stack = two_member_bond();
    // Reload with primary eth1: the active member moves.
    stack
        .apply_bond_config(
            &bond_cfg(
                &["eth0", "eth1"],
                NetBondMode::ActiveBackup,
                1,
                Some("eth1"),
            ),
            t(3),
        )
        .expect("reload primary");
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth1")));

    // Reload the membership: add eth2, drop eth1.
    stack
        .add_interface(name("eth2"), facts(MAC_C), 0, t(3))
        .expect("eth2");
    stack
        .apply_bond_config(
            &bond_cfg(
                &["eth0", "eth2"],
                NetBondMode::ActiveBackup,
                1,
                Some("eth0"),
            ),
            t(3),
        )
        .expect("reload membership");
    // eth1 is released back to a plain interface (it may be addressed).
    assert!(stack
        .addr_add(name("eth1"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(3))
        .is_ok());
    // eth0 (still admitted) carries the path; eth2 is admitted after delay.
    assert_eq!(stack.bond_active_member(name("bond0")), Some(name("eth0")));
    stack.advance_bonds(t(5));
    let health = stack.bond_member_health(name("bond0")).expect("bond");
    assert_eq!(health.len(), 2);
    assert!(health
        .iter()
        .any(|h| h.member == name("eth2") && h.eligible));
}

/// A bond's member holds no address, so a policy change must not raise a
/// family on it, and what it was itself configured to hold waits for its
/// release.
#[test]
fn a_member_stays_silent_until_released_to_what_it_is_configured_as() {
    let mut stack = plain_pair();
    stack
        .add_interface(name("eth2"), facts(MAC_C), 0, t(0))
        .expect("eth2");
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("eth1"),
                ..wan_config(STATIC_V4_A, NetIpv6Config::Disabled)
            },
            t(1),
        )
        .expect("applied");
    compose(&mut stack, &["eth0", "eth1"], t(2));
    stack.apply_settings(families(false, false), t(3));
    stack.apply_settings(families(true, true), t(4));
    let holds = |stack: &Netstack| {
        let engine = stack.interface(name("eth1")).expect("eth1").stack();
        (
            engine.iface().ipv4().is_some(),
            engine.iface().ipv6_addresses().next().is_some(),
        )
    };
    assert_eq!(holds(&stack), (false, false), "the bond owns the addresses");
    compose(&mut stack, &["eth0", "eth2"], t(5));
    assert_eq!(holds(&stack), (true, false), "as it was configured");
}

#[test]
fn a_bond_alias_cannot_shadow_a_non_bond_interface() {
    let mut stack = empty_stack();
    for (alias, mac) in [("bond0", MAC_A), ("eth1", MAC_B), ("eth2", MAC_C)] {
        stack
            .add_interface(name(alias), facts(mac), 0, t(0))
            .expect("iface");
    }
    // `bond0` already names a plain Ethernet interface.
    assert_eq!(
        stack.apply_bond_config(
            &bond_cfg(&["eth1", "eth2"], NetBondMode::ActiveBackup, 1, None),
            t(0),
        ),
        Err(Errno::AlreadyExists)
    );
}

// --- The device group filter (`plans/NETWORK.md` N14d) ------------------

/// A device that filters group destinations in hardware: it records the set
/// the stack programs and refuses one larger than its slot count, exactly as
/// a real MAC's filter table does.
struct FilteringNet {
    slots: u16,
    programmed: Rc<RefCell<Option<Vec<MacAddress>>>>,
}

impl Net for FilteringNet {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        let mut f = facts(MAC_B);
        f.multicast_filter = McastFilter::Slots(self.slots);
        Ok(f)
    }

    fn service(&mut self, _rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        Ok(ServiceReport::default())
    }

    fn set_multicast_groups(&mut self, groups: &[MacAddress]) -> Result<(), DriverError> {
        if groups.len() > usize::from(self.slots) {
            return Err(DriverError::LengthOutOfRange);
        }
        *self.programmed.borrow_mut() = Some(groups.to_vec());
        Ok(())
    }
}

#[test]
fn a_filtering_device_is_programmed_with_the_groups_the_stack_needs() {
    let programmed = Rc::new(RefCell::new(None));
    let mut stack = empty_stack();
    let mut facts_filtering = facts(MAC_B);
    facts_filtering.multicast_filter = McastFilter::Slots(15);
    stack
        .add_interface(name("wan"), facts_filtering, 0, t(0))
        .expect("interface");
    let mut region = rings_region();
    let mut fs = LocalFrameService::new(
        FilteringNet {
            slots: 15,
            programmed: Rc::clone(&programmed),
        },
        &mut region,
        GEOMETRY,
        BufferClass::NonSensitive,
    )
    .expect("frame service");

    let outcome = stack
        .service_interface(name("wan"), &mut fs, t(1), ServiceHint::default())
        .expect("pump");
    assert!(outcome.multicast_refused.is_none());
    let set = programmed
        .borrow()
        .clone()
        .expect("the filter was programmed");
    // All-nodes and the tentative link-local's solicited-node group, which
    // is what DAD listens on — a device left unprogrammed would report a
    // duplicate address as free.
    assert!(!set.is_empty());
    for mac in &set {
        assert!(mac.is_group(), "{mac:?} is a group address");
    }

    // A settled interface is not reprogrammed every pump: the revision has
    // not moved, so the device is left alone.
    *programmed.borrow_mut() = None;
    stack
        .service_interface(name("wan"), &mut fs, t(1), ServiceHint::default())
        .expect("pump");
    assert!(
        programmed.borrow().is_none(),
        "an unchanged membership costs no device programming"
    );
}

#[test]
fn an_unfiltered_device_is_never_programmed() {
    let programmed = Rc::new(RefCell::new(None));
    let mut stack = managed_stack();
    let mut region = rings_region();
    // The interface `managed_stack` bound reports `Unfiltered`, so the pump
    // must not spend an IPC per doorbell asking the driver to filter.
    let mut fs = LocalFrameService::new(
        FilteringNet {
            slots: 15,
            programmed: Rc::clone(&programmed),
        },
        &mut region,
        GEOMETRY,
        BufferClass::NonSensitive,
    )
    .expect("frame service");
    stack
        .service_interface(name("wan"), &mut fs, t(1), ServiceHint::default())
        .expect("pump");
    assert!(programmed.borrow().is_none());
}

#[test]
fn a_device_that_refuses_the_group_set_is_reported_not_hidden() {
    let programmed = Rc::new(RefCell::new(None));
    let mut stack = empty_stack();
    let mut facts_filtering = facts(MAC_B);
    // No slots at all: every set the stack needs overflows.
    facts_filtering.multicast_filter = McastFilter::Slots(0);
    stack
        .add_interface(name("wan"), facts_filtering, 0, t(0))
        .expect("interface");
    let mut region = rings_region();
    let mut fs = LocalFrameService::new(
        FilteringNet {
            slots: 0,
            programmed: Rc::clone(&programmed),
        },
        &mut region,
        GEOMETRY,
        BufferClass::NonSensitive,
    )
    .expect("frame service");
    let outcome = stack
        .service_interface(name("wan"), &mut fs, t(1), ServiceHint::default())
        .expect("pump");
    // Loud, not silent: the groups that did not fit are genuinely not
    // delivered, and nothing was programmed.
    assert!(outcome.multicast_refused.is_some());
    assert!(programmed.borrow().is_none());
    // Retried on the next pump rather than recorded as pushed, so a set that
    // shrinks back within the device's slots recovers on its own.
    let again = stack
        .service_interface(name("wan"), &mut fs, t(2), ServiceHint::default())
        .expect("pump");
    assert!(again.multicast_refused.is_some());
}

/// Open and connect streams of `owner`'s own until a further connection
/// would no longer be given a *full* window, so the next admission is sized
/// against a share with less than that left.
///
/// Deliberately never pumps: the peer only sends its SYN when the link runs,
/// and a handshake landing before the share tightens would be admitted at
/// the full window this exists to move past.
fn spend_share_to_a_partial_window(fx: &mut StreamFixture<'_>, owner: ProcId, share: u64) {
    let mut response = [0u8; 64];
    let mut spent = 0u16;
    while NetworkSettings::connection_buffer_bytes(share.saturating_sub(fx.svc.charged_to(owner)))
        .is_some_and(|window| window >= MAX_CONNECTION_BUFFER_BYTES)
    {
        let reply = fx
            .serve(
                SocketRequest::Socket {
                    family: NetAddrFamily::V4,
                    sock_type: SocketType::Stream,
                    deliver_port: DELIVER_PORT,
                },
                &mut response,
            )
            .expect("open");
        let id = decode_socket_reply(&response[..reply.len]).expect("socket id");
        // An explicit local port each: the fixture's entropy is a constant,
        // so every ephemeral draw would land on the same candidate.
        fx.serve(
            SocketRequest::Bind {
                socket: id,
                local: v4_addr(0, 0, 0, 0, 20000 + spent),
            },
            &mut response,
        )
        .expect("bind");
        fx.serve(
            SocketRequest::Connect {
                socket: id,
                peer: sockaddr_v4(V4_B, 9000 + spent),
                interface: None,
            },
            &mut response,
        )
        .expect("connect");
        spent += 1;
        assert!(spent < 64, "the share tightened before the loop bound");
    }
    assert!(spent > 0, "the share started with room for a full window");
}

#[test]
fn a_listener_and_its_children_are_priced_against_the_owners_share() {
    const PORT: u16 = 8099;
    let mut region = rings_region();
    let mut fx = StreamFixture::listening(&mut region, PORT);
    // Generous enough to afford a listener: its SYN-flood backlog is a fixed
    // defence and is charged, not scaled.
    fx.ns
        .apply_settings(settings_with_budget(16 * 2 * 1024 * 1024), t(1));
    let owner = fx.who.origin().proc_id();
    let share = fx.ns.settings().socket_bytes_per_principal();

    let mut response = [0u8; 64];
    let reply = fx
        .serve(
            SocketRequest::Socket {
                family: NetAddrFamily::V4,
                sock_type: SocketType::Stream,
                deliver_port: DELIVER_PORT,
            },
            &mut response,
        )
        .expect("open");
    let listener = decode_socket_reply(&response[..reply.len]).expect("socket id");
    let bare = fx.svc.charged_to(owner);
    fx.serve(
        SocketRequest::Bind {
            socket: listener,
            local: v4_addr(0, 0, 0, 0, PORT),
        },
        &mut response,
    )
    .expect("bind");
    fx.serve(SocketRequest::Listen { socket: listener }, &mut response)
        .expect("listen");
    let listening = fx.svc.charged_to(owner);
    assert!(
        listening > bare,
        "a listener's backlog and queue are charged up front"
    );
    assert!(listening <= share, "and fit the share");

    spend_share_to_a_partial_window(&mut fx, owner, share);

    // The peer connects over the real link; the completed handshake becomes a
    // child socket, charged its own window out of what the share has left.
    fx.pump();
    let reply = fx
        .serve(
            SocketRequest::Accept {
                socket: listener,
                deliver_port: 0x6000,
            },
            &mut response,
        )
        .expect("a connection was ready");
    let accepted = decode_accept_reply(&response[..reply.len]).expect("a connection");
    assert_eq!(
        accepted.peer,
        sockaddr_v4(V4_B, PEER_PORT),
        "the accept names the peer it came from"
    );
    assert_eq!(
        accepted.local,
        sockaddr_v4(V4_A, PORT),
        "and the local address it reached"
    );
    let child = accepted.socket;
    let window = fx
        .svc
        .send_window_of(child)
        .expect("the child is connected");
    assert!(
        (MIN_CONNECTION_BUFFER_BYTES..MAX_CONNECTION_BUFFER_BYTES).contains(&window),
        "the child's window came from the share as it now stands: {window}"
    );
    assert!(
        window < fx.svc.send_window_of(listener).unwrap_or(usize::MAX),
        "and not from the template the listener began with"
    );
    assert!(
        fx.svc.charged_to(owner) > listening,
        "the child is charged on top of its listener"
    );
    assert!(
        fx.svc.charged_to(owner) <= share,
        "and the share still holds"
    );
}

/// An accepted connection's events are posted with this service's identity
/// too, so it may only deliver to a port its acceptor drains; a refused
/// accept leaves the connection for one naming such a port.
#[test]
fn accept_refuses_a_delivery_port_the_caller_does_not_own() {
    const PORT: u16 = 8098;
    let mut region = rings_region();
    let mut fx = StreamFixture::listening(&mut region, PORT);
    let mut response = [0u8; 64];
    let reply = fx
        .serve(
            SocketRequest::Socket {
                family: NetAddrFamily::V4,
                sock_type: SocketType::Stream,
                deliver_port: DELIVER_PORT,
            },
            &mut response,
        )
        .expect("open");
    let listener = decode_socket_reply(&response[..reply.len]).expect("socket id");
    fx.serve(
        SocketRequest::Bind {
            socket: listener,
            local: v4_addr(0, 0, 0, 0, PORT),
        },
        &mut response,
    )
    .expect("bind");
    fx.serve(SocketRequest::Listen { socket: listener }, &mut response)
        .expect("listen");
    let accept = |deliver_port| SocketRequest::Accept {
        socket: listener,
        deliver_port,
    };
    assert_eq!(
        fx.serve(accept(FOREIGN_PORT), &mut response).err(),
        Some(Errno::PermissionDenied),
        "refused before anything is ready"
    );
    fx.pump();
    assert_eq!(
        fx.serve(accept(FOREIGN_PORT), &mut response).err(),
        Some(Errno::PermissionDenied),
        "and once a connection is"
    );
    let reply = fx
        .serve(accept(0x6000), &mut response)
        .expect("the refused connection is still pending");
    assert!(decode_accept_reply(&response[..reply.len]).is_ok());
}

#[test]
fn a_share_that_cannot_afford_a_listener_refuses_to_listen() {
    // The SYN-flood backlog is a fixed defence: a share too small to hold it
    // means a stack that can connect but not serve, said plainly rather than
    // by handing back a listener with no brake.
    let mut svc = socket_service();
    let mut stack = routed_stack();
    stack.apply_settings(settings_with_budget(budget_for_idle_sockets(8)), t(1));
    let who = net_caller(1);
    let st = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: st,
            local: v4_addr(0, 0, 0, 0, 8098),
        },
    )
    .expect("bind");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Listen { socket: st }
        ),
        Err(Errno::LimitExceeded)
    );
}

// --- Z4: the pinned egress, the mDNS reservation, memberships, reclaim ---

/// A `CAP_NET` principal running as `uid`, as instance `proc_byte`.
fn net_caller_as(uid: u32, proc_byte: u8) -> Caller {
    let mut summary = CapabilitySummary::EMPTY;
    summary.insert(CapabilityId::NET);
    Caller::new(
        Origin::new(
            TrustDomain::User,
            uid,
            101,
            u64::from(proc_byte),
            ProcId::from_raw([proc_byte; 16]),
            summary,
            tairix_abi::ORIGIN_CONSOLE_NONE,
        ),
        served(),
    )
}

fn mdns_group_v4() -> SocketAddr {
    v4_addr(224, 0, 0, 251, 5353)
}

fn datagram_bound(svc: &mut SocketService, stack: &mut Netstack, who: &Caller, port: u16) -> u32 {
    let id = open_socket(svc, stack, who, SocketType::Datagram).expect("open");
    serve_req(
        svc,
        stack,
        who,
        &SocketRequest::Bind {
            socket: id,
            local: v4_addr(0, 0, 0, 0, port),
        },
    )
    .expect("bind");
    id
}

#[test]
fn the_multicast_dns_port_and_groups_are_reserved_to_the_discovery_service() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller_as(1000, 1);
    let id = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open");
    let bind = |socket| SocketRequest::Bind {
        socket,
        local: v4_addr(0, 0, 0, 0, 5353),
    };
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &bind(id)),
        Err(Errno::PermissionDenied)
    );
    let query = |socket, dest| SocketRequest::Send {
        socket,
        dest: Some(dest),
        interface: None,
        payload: b"q",
    };
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &query(id, mdns_group_v4())),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Connect {
                socket: id,
                peer: mdns_group_v4(),
                interface: None,
            }
        ),
        Err(Errno::PermissionDenied)
    );
    // One peer's port names a host, not the segment.
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &query(id, v4_addr(10, 0, 2, 2, 5353))
        ),
        Ok(())
    );
    // The port space is shared, so a stream cannot squat it either.
    let stream = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open");
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &bind(stream)),
        Err(Errno::PermissionDenied)
    );

    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    let id = open_socket(&mut svc, &mut stack, &discovery, SocketType::Datagram).expect("open");
    assert_eq!(
        serve_req(&mut svc, &mut stack, &discovery, &bind(id)),
        Ok(())
    );
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &discovery,
            &SocketRequest::Send {
                socket: id,
                dest: Some(mdns_group_v4()),
                interface: Some(name("wan")),
                payload: b"q",
            }
        ),
        Ok(())
    );
}

/// `wan`'s configuration as [`routed_stack`] holds it, at `posture`.
fn wan_at(posture: DiscoveryPosture) -> NetInterfaceConfigMsg {
    NetInterfaceConfigMsg {
        alias: name("wan"),
        match_mac: Some(MAC_A_OCTETS),
        match_node: None,
        ipv4: NetIpv4Config::Static {
            addr: V4_A.octets(),
            prefix: 24,
            gateway: None,
        },
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: posture,
    }
}

#[test]
fn a_discovery_datagram_goes_out_only_by_an_interface_discovery_is_on_for() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    let id = datagram_bound(&mut svc, &mut stack, &discovery, 5353);
    let query = |interface| SocketRequest::Send {
        socket: id,
        dest: Some(mdns_group_v4()),
        interface,
        payload: b"q",
    };
    let sent = |svc: &mut SocketService, stack: &mut Netstack, interface| {
        serve_req(svc, stack, &discovery, &query(interface))
    };
    assert_eq!(
        sent(&mut svc, &mut stack, None),
        Err(Errno::PermissionDenied),
        "a link not named"
    );
    assert_eq!(
        sent(&mut svc, &mut stack, Some(name("lan"))),
        Err(Errno::PermissionDenied),
        "a link not held"
    );
    assert_eq!(sent(&mut svc, &mut stack, Some(name("wan"))), Ok(()));
    stack
        .apply_interface_config(&wan_at(DiscoveryPosture::Off), t(3))
        .expect("applied");
    assert_eq!(
        sent(&mut svc, &mut stack, Some(name("wan"))),
        Err(Errno::PermissionDenied),
        "discovery off there"
    );
    stack
        .apply_interface_config(&wan_at(DiscoveryPosture::Publish), t(4))
        .expect("applied");
    assert_eq!(sent(&mut svc, &mut stack, Some(name("wan"))), Ok(()));
}

#[test]
fn the_discovery_groups_ride_no_interface_whose_posture_is_off() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    let id = datagram_bound(&mut svc, &mut stack, &discovery, 5353);
    let join = |group: SocketAddr| SocketRequest::JoinMulticast { socket: id, group };
    let mdns = v4_addr(224, 0, 0, 251, 0);
    let wsd = v4_addr(239, 255, 255, 250, 0);
    let other = v4_addr(239, 1, 2, 3, 0);
    let rides = |stack: &Netstack, group: SocketAddr| {
        let mut macs = Vec::new();
        stack
            .interface(name("wan"))
            .expect("wan")
            .stack()
            .multicast_macs(&mut macs);
        let octets = &group.addr;
        macs.contains(&MacAddress([
            0x01,
            0x00,
            0x5e,
            octets[1] & 0x7f,
            octets[2],
            octets[3],
        ]))
    };
    serve_req(&mut svc, &mut stack, &discovery, &join(mdns)).expect("join");
    assert!(rides(&stack, mdns));
    stack
        .apply_interface_config(&wan_at(DiscoveryPosture::Off), t(3))
        .expect("applied");
    assert!(!rides(&stack, mdns), "left as discovery went off");
    serve_req(&mut svc, &mut stack, &discovery, &join(wsd)).expect("join");
    serve_req(&mut svc, &mut stack, &discovery, &join(other)).expect("join");
    assert!(!rides(&stack, wsd), "joined while off, it rides nothing");
    assert!(
        rides(&stack, other),
        "a group discovery does not own is unaffected"
    );
    assert_eq!(
        stack.state_records(0, 1)[0].discovery,
        DiscoveryPosture::Off,
        "the posture is the interface's state"
    );
    stack
        .apply_interface_config(&wan_at(DiscoveryPosture::Browse), t(4))
        .expect("applied");
    assert!(
        rides(&stack, mdns) && rides(&stack, wsd),
        "both ride it again"
    );
}

#[test]
fn a_posture_change_moves_the_interface_state_count() {
    let mut stack = routed_stack();
    assert!(stack.publish_state());
    let before = stack.state_changes();
    stack
        .apply_interface_config(&wan_at(DiscoveryPosture::Publish), t(3))
        .expect("applied");
    assert!(stack.publish_state(), "the posture moved");
    assert_eq!(stack.state_changes(), before + 1);
    assert_eq!(
        stack.state_records(0, 1)[0].discovery,
        DiscoveryPosture::Publish
    );
}

/// The watch request for `owner`'s socket on `port` of IPv4.
fn watch_request(owner: u8, port: u16, sock_type: SocketType) -> Vec<u8> {
    encode_request(&SocketRequest::Watch {
        owner: ProcId::from_raw([owner; 16]),
        endpoint: v4_addr(0, 0, 0, 0, port),
        sock_type,
        deliver_port: 0x7000,
    })
}

/// Serve a watch for `who`, returning what it answered.
fn watch_as(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    request: &[u8],
) -> Result<WatchedEndpoint, Errno> {
    let sink = RecordingSink::new();
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let out = svc.serve(stack, who, &sink, &mut ent, request, &mut reply, t(2))?;
    decode_watch_reply(&reply[..out.len])
}

/// A listener of `who`'s on IPv4 `port`.
fn listening(svc: &mut SocketService, stack: &mut Netstack, who: &Caller, port: u16) -> u32 {
    let id = open_socket(svc, stack, who, SocketType::Stream).expect("open");
    serve_req(
        svc,
        stack,
        who,
        &SocketRequest::Bind {
            socket: id,
            local: v4_addr(0, 0, 0, 0, port),
        },
    )
    .expect("bind");
    serve_req(svc, stack, who, &SocketRequest::Listen { socket: id }).expect("listen");
    id
}

/// Every release delivered for `watch` by one delivery pass.
fn releases(svc: &mut SocketService, stack: &mut Netstack, watch: u32) -> usize {
    let mut told = 0usize;
    svc.deliver_owed(stack, t(5), &mut |port, frame| {
        if port == 0x7000
            && SocketStreamEvent::parse(frame) == Ok(SocketStreamEvent::Released { socket: watch })
        {
            told += 1;
        }
        Ok(())
    });
    told
}

#[test]
fn a_watch_is_told_once_when_the_listener_it_watches_closes() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let server = net_caller_as(1000, 1);
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    let listener = listening(&mut svc, &mut stack, &server, 8445);
    let request = watch_request(1, 8445, SocketType::Stream);
    assert_eq!(
        watch_as(&mut svc, &mut stack, &server, &request),
        Err(Errno::PermissionDenied),
        "the discovery service's alone"
    );
    let watched = watch_as(&mut svc, &mut stack, &discovery, &request).expect("watched");
    assert_eq!(watched.local, v4_addr(0, 0, 0, 0, 8445));
    assert_eq!(
        watch_as(&mut svc, &mut stack, &discovery, &request),
        Err(Errno::AlreadyExists)
    );
    assert_eq!(releases(&mut svc, &mut stack, watched.watch), 0);
    serve_req(
        &mut svc,
        &mut stack,
        &server,
        &SocketRequest::Close { socket: listener },
    )
    .expect("close");
    assert_eq!(releases(&mut svc, &mut stack, watched.watch), 1);
    assert_eq!(
        releases(&mut svc, &mut stack, watched.watch),
        0,
        "told once"
    );
    serve_req(
        &mut svc,
        &mut stack,
        &discovery,
        &SocketRequest::Close {
            socket: watched.watch,
        },
    )
    .expect("the watch closes");
}

#[test]
fn a_watch_names_only_what_the_port_reaches_and_whose_it_is() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let server = net_caller_as(1000, 1);
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    listening(&mut svc, &mut stack, &server, 8445);
    datagram_bound(&mut svc, &mut stack, &server, 8446);
    for (owner, port, sock_type) in [
        (3, 8445, SocketType::Stream),
        (1, 8445, SocketType::Datagram),
        (1, 8446, SocketType::Stream),
        (1, 8447, SocketType::Stream),
    ] {
        assert_eq!(
            watch_as(
                &mut svc,
                &mut stack,
                &discovery,
                &watch_request(owner, port, sock_type)
            ),
            Err(Errno::NotFound),
            "owner {owner} port {port} {sock_type:?}"
        );
    }
    assert!(watch_as(
        &mut svc,
        &mut stack,
        &discovery,
        &watch_request(1, 8446, SocketType::Datagram)
    )
    .is_ok());
}

#[test]
fn a_watch_outlives_neither_end() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let server = net_caller_as(1000, 1);
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    listening(&mut svc, &mut stack, &server, 8445);
    let watched = watch_as(
        &mut svc,
        &mut stack,
        &discovery,
        &watch_request(1, 8445, SocketType::Stream),
    )
    .expect("watched");
    svc.reclaim_owner(&mut stack, ProcId::from_raw([1; 16]), t(4));
    assert_eq!(
        releases(&mut svc, &mut stack, watched.watch),
        1,
        "its owner's exit ends the listener"
    );
    listening(&mut svc, &mut stack, &server, 8445);
    watch_as(
        &mut svc,
        &mut stack,
        &discovery,
        &watch_request(1, 8445, SocketType::Stream),
    )
    .expect("watched again");
    svc.reclaim_owner(&mut stack, ProcId::from_raw([2; 16]), t(5));
    assert_eq!(svc.len(), 1, "the watcher's exit takes its watches");
}

/// WS-Discovery's port and groups are the discovery service's, as multicast
/// DNS's are, while the same groups on another port are not.
#[test]
fn the_ws_discovery_port_and_groups_are_reserved_to_the_discovery_service() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller_as(1000, 1);
    let id = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Bind {
                socket: id,
                local: v4_addr(0, 0, 0, 0, 3702),
            }
        ),
        Err(Errno::PermissionDenied)
    );
    let send = |socket, dest| SocketRequest::Send {
        socket,
        dest: Some(dest),
        interface: None,
        payload: b"<probe/>",
    };
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &send(id, v4_addr(239, 255, 255, 250, 3702))
        ),
        Err(Errno::PermissionDenied)
    );
    let v6 = open_socket_v6(&mut svc, &mut stack, &who);
    let group_v6 = SocketAddr {
        family: NetAddrFamily::V6,
        addr: tairix_net::wsd::GROUP_V6.octets(),
        port: 3702,
    };
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &send(v6, group_v6)),
        Err(Errno::PermissionDenied)
    );
    assert_ne!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &send(id, v4_addr(239, 255, 255, 250, 1900))
        ),
        Err(Errno::PermissionDenied),
        "the group on another protocol's port is not reserved"
    );
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 2);
    let id = open_socket(&mut svc, &mut stack, &discovery, SocketType::Datagram).expect("open");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &discovery,
            &SocketRequest::Bind {
                socket: id,
                local: v4_addr(0, 0, 0, 0, 3702),
            }
        ),
        Ok(())
    );
}

/// A datagram socket of the IPv6 family.
fn open_socket_v6(svc: &mut SocketService, stack: &mut Netstack, who: &Caller) -> u32 {
    let mut ent = seeded_entropy();
    let sink = RecordingSink::new();
    let mut reply = [0u8; 64];
    let request = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V6,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let out = svc
        .serve(stack, who, &sink, &mut ent, &request, &mut reply, t(2))
        .expect("open");
    decode_socket_reply(&reply[..out.len]).expect("socket id")
}

/// `routed_stack` plus a second interface, `lan`, on another subnet.
fn two_link_stack() -> Netstack {
    let mut stack = routed_stack();
    stack
        .add_interface(name("lan"), facts(MAC_B), 0, t(0))
        .expect("add interface");
    stack
        .addr_add(
            name("lan"),
            NetAddrFamily::V4,
            24,
            v4_bytes(Ipv4Addr::new(192, 168, 7, 1)),
            t(1),
        )
        .expect("addr add");
    stack
}

fn egress_of(tx: &[([u8; IF_NAME_LEN], Vec<TxFrame>)]) -> Vec<[u8; IF_NAME_LEN]> {
    tx.iter().map(|(tag, _)| *tag).collect()
}

#[test]
fn a_send_pinned_to_an_interface_leaves_by_that_one_alone() {
    let mut svc = socket_service();
    let mut stack = two_link_stack();
    let sink = RecordingSink::new();
    let who = net_caller_as(1000, 3);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7100);
    let send = |interface| {
        encode_request(&SocketRequest::Send {
            socket: id,
            dest: Some(v4_addr(239, 1, 2, 3, 7100)),
            interface,
            payload: b"m",
        })
    };
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let everywhere = svc
        .serve(
            &mut stack,
            &who,
            &sink,
            &mut ent,
            &send(None),
            &mut reply,
            t(2),
        )
        .expect("send");
    assert_eq!(egress_of(&everywhere.tx), [name("wan"), name("lan")]);
    let pinned = svc
        .serve(
            &mut stack,
            &who,
            &sink,
            &mut ent,
            &send(Some(name("lan"))),
            &mut reply,
            t(2),
        )
        .expect("send");
    assert_eq!(egress_of(&pinned.tx), [name("lan")]);
    assert_eq!(
        svc.serve(
            &mut stack,
            &who,
            &sink,
            &mut ent,
            &send(Some(name("nope"))),
            &mut reply,
            t(2)
        ),
        Err(Errno::NotFound)
    );
    // A stream is bound to its link for life.
    let stream = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &who,
            &SocketRequest::Send {
                socket: stream,
                dest: None,
                interface: Some(name("wan")),
                payload: b"x",
            }
        ),
        Err(Errno::OutOfRange)
    );
}

fn holds_group_mac(stack: &Netstack, interface: &str, group: Ipv4Addr) -> bool {
    let octets = group.octets();
    let mac = MacAddress([0x01, 0x00, 0x5E, octets[1] & 0x7F, octets[2], octets[3]]);
    let mut macs = Vec::new();
    stack
        .interface(name(interface))
        .expect("the interface")
        .stack()
        .multicast_macs(&mut macs);
    macs.contains(&mac)
}

/// Each link event that landed: the socket, the interface, and whether up.
type Landed = Vec<(u32, [u8; IF_NAME_LEN], bool)>;

/// Publish the links and tell every member socket through a port that
/// takes `room` events, returning what landed, in order, and the ports left
/// owing.
fn tell(stack: &mut Netstack, svc: &mut SocketService, room: usize) -> (Landed, Vec<u64>) {
    stack.publish_links();
    let mut landed = Vec::new();
    let blocked = svc.tell_links(stack.links(), stack.link_epoch(), &mut |_, frame| {
        if landed.len() == room {
            return Err(Errno::WouldBlock);
        }
        let event = tairix_abi::net::SocketLinkEvent::parse(frame).expect("a link event");
        landed.push((event.socket, event.interface, event.up));
        Ok(())
    });
    (landed, blocked)
}

#[test]
fn a_membership_taken_before_an_interface_existed_reaches_it_and_its_socket_is_told() {
    const GROUP: Ipv4Addr = Ipv4Addr::new(239, 4, 5, 6);
    let mut svc = socket_service();
    let mut stack = empty_stack();
    let who = net_caller_as(1000, 4);
    let member = datagram_bound(&mut svc, &mut stack, &who, 7200);
    let _bystander = datagram_bound(&mut svc, &mut stack, &who, 7201);
    join_group(&mut svc, &mut stack, &who, member, GROUP);
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX), (vec![], vec![]));

    stack
        .add_interface(name("wan"), facts(MAC_A), 0, t(3))
        .expect("add interface");
    assert!(
        holds_group_mac(&stack, "wan", GROUP),
        "the new interface carries it"
    );
    stack
        .addr_add(name("wan"), NetAddrFamily::V4, 24, v4_bytes(V4_A), t(3))
        .expect("addr add");
    let (landed, blocked) = tell(&mut stack, &mut svc, usize::MAX);
    assert_eq!(
        landed,
        [(member, name("wan"), true)],
        "the bystander holds no group"
    );
    assert!(blocked.is_empty());
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX).0, [], "told once");

    stack.on_link_change(name("wan"), LinkState::Down, t(4));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(member, name("wan"), false)]
    );
}

#[test]
fn a_first_join_is_told_every_link_its_membership_already_rides() {
    let mut svc = socket_service();
    let mut stack = two_link_stack();
    let who = net_caller_as(1000, 5);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7300);
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX).0, []);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 1));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("wan"), true), (id, name("lan"), true)]
    );
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 2));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [],
        "told its links once"
    );
}

#[test]
fn a_port_with_no_room_is_owed_the_rest_and_told_it_in_order() {
    let mut svc = socket_service();
    let mut stack = two_link_stack();
    let who = net_caller_as(1000, 13);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7310);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 3));
    let (landed, blocked) = tell(&mut stack, &mut svc, 1);
    assert_eq!(landed, [(id, name("wan"), true)]);
    assert_eq!(blocked, [0x5000], "the port is owed");
    let (landed, blocked) = tell(&mut stack, &mut svc, usize::MAX);
    assert_eq!(
        landed,
        [(id, name("lan"), true)],
        "resumed where it stopped"
    );
    assert!(blocked.is_empty());
}

/// A link event refused for the stack's own budget waits on the port's room
/// as a full port's does, and one refused for kernel memory on the retry, no
/// room wake reporting that; neither is taken as told, which left the
/// socket's view of the link wrong for good.
#[test]
fn a_link_event_refused_for_budget_or_memory_is_owed_not_told() {
    let mut svc = socket_service();
    let mut stack = two_link_stack();
    let who = net_caller_as(1000, 17);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7330);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 5));
    stack.publish_links();
    let budget = svc.tell_links(stack.links(), stack.link_epoch(), &mut |_, _| {
        Err(Errno::LimitExceeded)
    });
    assert_eq!(budget, [0x5000], "the port is watched for room");
    assert!(!svc.take_starved());
    let memory = svc.tell_links(stack.links(), stack.link_epoch(), &mut |_, _| {
        Err(Errno::OutOfMemory)
    });
    assert!(memory.is_empty(), "no room wake reports kernel memory");
    assert!(svc.take_starved(), "a retry is owed");
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("wan"), true), (id, name("lan"), true)],
        "each link told once the posts go through"
    );
}

/// A port gone with its client takes nothing more, and nothing is lost: an
/// event to it is given up uncounted, as a datagram to it is.
#[test]
fn an_event_for_a_port_that_is_gone_is_given_up_uncounted() {
    let mut region = rings_region();
    let mut fx = StreamFixture::new(&mut region);
    let sid = fx.established_stream();
    assert_eq!(fx.offer(sid, b"echo me"), 7);
    fx.pump_refused(Errno::NotFound);
    assert!(fx.svc.owed_ports().is_empty());
    assert_eq!(fx.svc.lost_to_report(), None, "nobody was there to lose it");
    fx.svc.datagram_posted(Ok(()));
    fx.svc.datagram_posted(Err(Errno::NotFound));
    assert_eq!(fx.svc.lost_to_report(), None);
    fx.svc.datagram_posted(Err(Errno::WouldBlock));
    assert_eq!(
        fx.svc.lost_to_report(),
        Some(1),
        "a refusal by a port still there"
    );
}

/// Deliveries given up on are reported by their running total each time it
/// doubles, so a flood of losses costs a record per doubling.
#[test]
fn deliveries_given_up_on_are_reported_each_time_their_count_doubles() {
    let mut svc = socket_service();
    assert_eq!(svc.lost_to_report(), None, "nothing lost, nothing said");
    let mut reported = Vec::new();
    for _ in 0..9 {
        svc.datagram_posted(Err(Errno::WouldBlock));
        reported.extend(svc.lost_to_report());
    }
    assert_eq!(reported, [1, 2, 4, 8]);
}

#[test]
fn a_flap_while_the_port_was_full_is_told_as_down_then_up() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller_as(1000, 14);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7320);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 4));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("wan"), true)]
    );
    stack.on_link_change(name("wan"), LinkState::Down, t(3));
    assert_eq!(tell(&mut stack, &mut svc, 0).0, []);
    stack.on_link_change(name("wan"), LinkState::Up, t(4));
    assert_eq!(tell(&mut stack, &mut svc, 0).0, []);
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("wan"), false), (id, name("wan"), true)],
        "what it learned before the flap is void"
    );
    // Down, up, and down again while full reads as the one change it is.
    for (link, at) in [
        (LinkState::Down, 5),
        (LinkState::Up, 6),
        (LinkState::Down, 7),
    ] {
        stack.on_link_change(name("wan"), link, t(at));
        assert_eq!(tell(&mut stack, &mut svc, 0).0, []);
    }
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("wan"), false)]
    );
}

#[test]
fn a_principals_first_socket_asks_to_be_watched_and_its_later_ones_do_not() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let sink = RecordingSink::new();
    let who = net_caller_as(1000, 6);
    let open = encode_request(&SocketRequest::Socket {
        family: NetAddrFamily::V4,
        sock_type: SocketType::Datagram,
        deliver_port: 0x5000,
    });
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let first = svc
        .serve(&mut stack, &who, &sink, &mut ent, &open, &mut reply, t(2))
        .expect("open");
    assert_eq!(first.watch, Some(ProcId::from_raw([6; 16])));
    let id = decode_socket_reply(&reply[..first.len]).expect("id");
    let second = svc
        .serve(&mut stack, &who, &sink, &mut ent, &open, &mut reply, t(2))
        .expect("open");
    assert_eq!(second.watch, None);
    let other = decode_socket_reply(&reply[..second.len]).expect("id");
    for socket in [id, other] {
        serve_req(&mut svc, &mut stack, &who, &SocketRequest::Close { socket }).expect("close");
    }
    let again = svc
        .serve(&mut stack, &who, &sink, &mut ent, &open, &mut reply, t(2))
        .expect("open");
    assert_eq!(
        again.watch,
        Some(ProcId::from_raw([6; 16])),
        "watched afresh"
    );
}

#[test]
fn an_exited_principals_sockets_are_reclaimed_and_its_port_is_free_again() {
    const GROUP: Ipv4Addr = Ipv4Addr::new(239, 7, 7, 7);
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let gone = net_caller_as(1000, 7);
    let id = datagram_bound(&mut svc, &mut stack, &gone, 7400);
    serve_req(
        &mut svc,
        &mut stack,
        &gone,
        &SocketRequest::JoinMulticast {
            socket: id,
            group: local_group(GROUP),
        },
    )
    .expect("join");
    let listener = open_socket(&mut svc, &mut stack, &gone, SocketType::Stream).expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &gone,
        &SocketRequest::Bind {
            socket: listener,
            local: v4_addr(0, 0, 0, 0, 7401),
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &gone,
        &SocketRequest::Listen { socket: listener },
    )
    .expect("listen");
    let survivor = net_caller_as(1000, 8);
    let kept = datagram_bound(&mut svc, &mut stack, &survivor, 7402);

    let tx = svc.reclaim_owner(&mut stack, ProcId::from_raw([7; 16]), t(3));
    assert!(!tx.is_empty(), "leaving the group is said on the wire");
    assert!(!holds_group_mac(&stack, "wan", GROUP));
    assert_eq!(svc.len(), 1, "only the other principal's socket stands");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &survivor,
            &SocketRequest::Close { socket: kept }
        ),
        Ok(())
    );
    // Its ports are free for whoever comes next.
    let next = net_caller_as(1000, 9);
    datagram_bound(&mut svc, &mut stack, &next, 7400);
    // A principal holding nothing costs nothing and changes nothing.
    assert!(svc
        .reclaim_owner(&mut stack, ProcId::from_raw([7; 16]), t(4))
        .is_empty());
}

fn plain_pair() -> Netstack {
    let mut stack = empty_stack();
    for (alias, mac) in [("eth0", MAC_A), ("eth1", MAC_B)] {
        stack
            .add_interface(name(alias), facts(mac), 0, t(0))
            .expect("add interface");
    }
    stack
}

fn compose(stack: &mut Netstack, members: &[&str], now: Duration64) {
    stack
        .apply_bond_config(
            &bond_cfg(members, NetBondMode::ActiveBackup, 1, Some(members[0])),
            now,
        )
        .expect("compose bond");
}

fn join_group(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    socket: u32,
    group: Ipv4Addr,
) {
    serve_req(
        svc,
        stack,
        who,
        &SocketRequest::JoinMulticast {
            socket,
            group: local_group(group),
        },
    )
    .expect("join");
}

#[test]
fn a_bond_composed_after_a_socket_joined_carries_its_group_and_its_bound_port() {
    const GROUP: Ipv4Addr = Ipv4Addr::new(239, 8, 8, 8);
    let mut stack = plain_pair();
    let mut svc = socket_service();
    let who = net_caller_as(1000, 10);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7500);
    join_group(&mut svc, &mut stack, &who, id, GROUP);
    compose(&mut stack, &["eth0", "eth1"], t(2));
    assert!(holds_group_mac(&stack, "bond0", GROUP));
    let policy = stack
        .interface(name("bond0"))
        .expect("the bond")
        .stack()
        .rx_filter_policy();
    assert!(policy.admits_broadcast_port(7500));
}

#[test]
fn a_released_member_holds_exactly_the_groups_sockets_hold_when_it_leaves() {
    const LEFT: Ipv4Addr = Ipv4Addr::new(239, 8, 1, 1);
    const LATE: Ipv4Addr = Ipv4Addr::new(239, 8, 2, 2);
    let mut stack = plain_pair();
    stack
        .add_interface(name("eth2"), facts(MAC_C), 0, t(0))
        .expect("add interface");
    let mut svc = socket_service();
    let who = net_caller_as(1000, 11);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7501);
    join_group(&mut svc, &mut stack, &who, id, LEFT);
    compose(&mut stack, &["eth0", "eth1", "eth2"], t(1));
    join_group(&mut svc, &mut stack, &who, id, LATE);
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::LeaveMulticast {
            socket: id,
            group: local_group(LEFT),
        },
    )
    .expect("leave");
    compose(&mut stack, &["eth0", "eth2"], t(2));
    assert!(
        holds_group_mac(&stack, "eth1", LATE),
        "joined while it was enrolled"
    );
    assert!(
        !holds_group_mac(&stack, "eth1", LEFT),
        "left while it was enrolled"
    );
}

#[test]
fn an_enrolled_members_own_engine_never_holds_the_park_deadline() {
    // Joined while plain, so each member's engine owes a repeat report when
    // it is enrolled and then never driven again.
    let mut stack = plain_pair();
    let mut svc = socket_service();
    let who = net_caller_as(1000, 12);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7502);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 8, 3, 3));
    compose(&mut stack, &["eth0", "eth1"], t(2));
    let (mut r0, mut r1) = (rings_region(), rings_region());
    let mut fs0 = HarvestedService::new(QuietNet, region_of(&mut r0));
    let mut fs1 = HarvestedService::new(QuietNet, region_of(&mut r1));
    for _ in 0..16 {
        let Some(due) = stack.next_deadline() else {
            break;
        };
        // Everything the reactor does on a lapsed deadline, in its order.
        stack.advance_bonds(due);
        for (member, fs) in [("eth0", &mut fs0), ("eth1", &mut fs1)] {
            stack
                .service_interface(name(member), fs, due, ServiceHint::default())
                .expect("pump");
        }
        let next = stack.next_deadline();
        assert!(
            next.is_none_or(|next| next > due),
            "{next:?} is still due after the table was serviced at {due:?}"
        );
    }
}

#[test]
fn every_member_of_a_bond_has_its_own_device_filter_programmed() {
    let mut stack = empty_stack();
    for (alias, mac) in [("eth0", MAC_A), ("eth1", MAC_B)] {
        let mut filtering = facts(mac);
        filtering.multicast_filter = McastFilter::Slots(15);
        stack
            .add_interface(name(alias), filtering, 0, t(0))
            .expect("add interface");
    }
    compose(&mut stack, &["eth0", "eth1"], t(0));
    let programmed = [Rc::new(RefCell::new(None)), Rc::new(RefCell::new(None))];
    let (mut r0, mut r1) = (rings_region(), rings_region());
    for ((member, region), record) in [("eth0", &mut r0), ("eth1", &mut r1)]
        .into_iter()
        .zip(&programmed)
    {
        let mut fs = LocalFrameService::new(
            FilteringNet {
                slots: 15,
                programmed: Rc::clone(record),
            },
            region,
            GEOMETRY,
            BufferClass::NonSensitive,
        )
        .expect("frame service");
        stack
            .service_interface(name(member), &mut fs, t(1), ServiceHint::default())
            .expect("pump");
    }
    let first = programmed[0].borrow().clone().expect("eth0 programmed");
    let second = programmed[1].borrow().clone().expect("eth1 programmed");
    assert!(!first.is_empty());
    assert_eq!(first, second, "both members admit the bond's groups");
}

#[test]
fn a_link_that_stops_being_logical_is_told_as_down() {
    let mut stack = plain_pair();
    stack
        .add_interface(name("eth2"), facts(MAC_C), 0, t(0))
        .expect("add interface");
    // An IPv4 socket is told only where IPv4 has a source to speak from.
    for (alias, subnet) in [("eth0", 1), ("eth1", 2), ("eth2", 3)] {
        stack
            .addr_add(
                name(alias),
                NetAddrFamily::V4,
                24,
                v4_bytes(Ipv4Addr::new(10, subnet, 0, 1)),
                t(0),
            )
            .expect("addr add");
    }
    let mut svc = socket_service();
    let who = net_caller_as(1000, 15);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7330);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 5));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [
            (id, name("eth0"), true),
            (id, name("eth1"), true),
            (id, name("eth2"), true)
        ]
    );
    compose(&mut stack, &["eth0", "eth1"], t(0));
    stack
        .addr_add(
            name("bond0"),
            NetAddrFamily::V4,
            24,
            v4_bytes(Ipv4Addr::new(10, 9, 0, 1)),
            t(0),
        )
        .expect("addr add");
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("eth0"), false), (id, name("eth1"), false)],
        "enrolled, and the bond itself is down until a member is admitted"
    );
    stack.advance_bonds(t(2));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("bond0"), true)]
    );
    stack
        .apply_interface_config(
            &NetInterfaceConfigMsg {
                alias: name("lan"),
                match_mac: Some(*MAC_C.as_octets()),
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 3, 0, 1],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            t(3),
        )
        .expect("rename");
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("eth2"), false), (id, name("lan"), true)]
    );
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX).0, []);
}

#[test]
fn each_family_has_its_own_port_space() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let discovery = net_caller_as(tairix_abi::system_account::DISCOVERYD_UID, 3);
    let bind = |socket, family| SocketRequest::Bind {
        socket,
        local: SocketAddr {
            family,
            addr: [0; 16],
            port: 5353,
        },
    };
    let mut open = |family| {
        open_in(
            &mut svc,
            &mut stack,
            &discovery,
            family,
            SocketType::Datagram,
        )
        .expect("open")
    };
    let (v4, v6, again) = (
        open(NetAddrFamily::V4),
        open(NetAddrFamily::V6),
        open(NetAddrFamily::V6),
    );
    serve_req(
        &mut svc,
        &mut stack,
        &discovery,
        &bind(v4, NetAddrFamily::V4),
    )
    .expect("v4");
    serve_req(
        &mut svc,
        &mut stack,
        &discovery,
        &bind(v6, NetAddrFamily::V6),
    )
    .expect("the same port in the other family");
    assert_eq!(
        serve_req(
            &mut svc,
            &mut stack,
            &discovery,
            &bind(again, NetAddrFamily::V6)
        ),
        Err(Errno::AddressInUse),
        "within a family a port is held once"
    );
}

#[test]
fn a_member_is_listed_behind_once_however_many_edges_it_misses() {
    let mut svc = socket_service();
    let mut stack = routed_stack();
    let who = net_caller_as(1000, 15);
    for port in [7330, 7331] {
        let id = datagram_bound(&mut svc, &mut stack, &who, port);
        join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 5));
    }
    // Told the link is up, every later edge is owed to both.
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX).0.len(), 2);
    assert_eq!(svc.behind_len(), 0);
    for (link, at) in [
        (LinkState::Down, 3),
        (LinkState::Up, 4),
        (LinkState::Down, 5),
    ] {
        stack.on_link_change(name("wan"), link, t(at));
        assert_eq!(tell(&mut stack, &mut svc, 0).0, []);
        assert_eq!(svc.behind_len(), 2);
    }
    let _ = tell(&mut stack, &mut svc, usize::MAX);
    assert_eq!(svc.behind_len(), 0);
}

#[test]
fn a_family_is_told_up_only_where_it_has_a_source_to_speak_from() {
    let mut stack = plain_pair();
    let mut svc = socket_service();
    let who = net_caller_as(1000, 16);
    let id = datagram_bound(&mut svc, &mut stack, &who, 7340);
    join_group(&mut svc, &mut stack, &who, id, Ipv4Addr::new(239, 0, 0, 6));
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [],
        "links up, but no IPv4 address to send from"
    );
    stack
        .addr_add(
            name("eth1"),
            NetAddrFamily::V4,
            24,
            v4_bytes(Ipv4Addr::new(10, 4, 0, 1)),
            t(1),
        )
        .expect("addr add");
    assert_eq!(
        tell(&mut stack, &mut svc, usize::MAX).0,
        [(id, name("eth1"), true)]
    );
    // IPv6 coming up on the same link, once its link-local survives duplicate
    // address detection, is no edge for an IPv4 socket.
    let v6_up = |stack: &Netstack| {
        stack
            .links()
            .iter()
            .any(|link| link.family == NetAddrFamily::V6 && link.name == name("eth1") && link.up)
    };
    assert!(!v6_up(&stack));
    for at in [2, 4] {
        let mut out = StackOutput::default();
        stack
            .interface_mut(name("eth1"))
            .expect("iface")
            .stack_mut()
            .advance(t(at), &mut out);
    }
    assert_eq!(tell(&mut stack, &mut svc, usize::MAX).0, []);
    assert!(v6_up(&stack), "the link-local is past DAD");
}

/// A stream connects over the link its client names, so a peer learned on one
/// link is never reached across another.
#[test]
fn a_stream_connects_over_the_link_it_names() {
    let mut region = vec![0u8; 1 << 16];
    let mut fixture = StreamFixture::new(&mut region);
    let socket = fixture.open(SocketType::Stream);
    let reply = fixture
        .connect_over(socket, Some(name("wan")))
        .expect("the named link reaches the peer");
    assert!(!reply.tx.is_empty(), "the connection starts at once");
    assert!(
        reply.tx.iter().all(|(link, _)| *link == name("wan")),
        "the SYN leaves by the named link"
    );
}

/// A link that cannot reach the peer, or that does not exist, refuses the
/// connection rather than choosing another, and leaves the socket to connect
/// again.
#[test]
fn a_named_link_that_cannot_reach_the_peer_refuses_the_connection() {
    let mut region = vec![0u8; 1 << 16];
    let mut fixture = StreamFixture::new(&mut region);
    fixture
        .ns
        .add_interface(name("lan0"), facts(MAC_B), 0, t(0))
        .expect("an unaddressed second interface");
    let socket = fixture.open(SocketType::Stream);
    for link in [name("lan0"), name("wlan9")] {
        assert_eq!(
            fixture.connect_over(socket, Some(link)).err(),
            Some(Errno::NetworkUnreachable)
        );
    }
    assert!(fixture.connect_over(socket, None).is_ok());
}

/// A datagram names its link per send, so naming one for its peer is refused.
#[test]
fn a_datagram_socket_names_no_link_when_it_connects() {
    let mut region = vec![0u8; 1 << 16];
    let mut fixture = StreamFixture::new(&mut region);
    let socket = fixture.open(SocketType::Datagram);
    assert_eq!(
        fixture.connect_over(socket, Some(name("wan"))).err(),
        Some(Errno::OutOfRange)
    );
    assert!(fixture.connect_over(socket, None).is_ok());
}

/// `stack` with each of `links`' IPv6 link-locals past duplicate address
/// detection, so any of them may send from one.
fn past_dad(mut stack: Netstack, links: &[&str]) -> Netstack {
    for link in links {
        for at in [2, 4] {
            let mut out = StackOutput::default();
            stack
                .interface_mut(name(link))
                .expect("iface")
                .stack_mut()
                .advance(t(at), &mut out);
        }
    }
    stack
}

fn two_link_local_stack() -> Netstack {
    past_dad(two_link_stack(), &["wan", "lan"])
}

/// A neighbour's link-local address, the same on both links.
const NEIGHBOUR_IID: [u8; 8] = [0x02, 0, 0, 0xff, 0xfe, 0, 0, 0x99];

/// A bare SYN from the neighbour's link-local address to `local`, port
/// `to`, as it arrives on `arrival`.
fn link_local_syn(
    svc: &mut SocketService,
    stack: &mut Netstack,
    arrival: &str,
    local: tairix_net::addr::Ipv6Addr,
    to: u16,
) -> crate::StreamIo {
    let neighbour = link_local(NEIGHBOUR_IID);
    let meta = tairix_net::tcp::TcpSegmentMeta {
        source_port: 41_000,
        destination_port: to,
        seq: tairix_net::tcp::SeqNumber::new(0x7000),
        ack: tairix_net::tcp::SeqNumber::new(0),
        flags: tairix_net::tcp::TcpFlags::SYN,
        window: 1024,
        urgent: 0,
        options: tairix_net::tcp::TcpOptions::default(),
    };
    let pseudo = Pseudo::V6 {
        source: neighbour,
        destination: local,
    };
    let mut buf = vec![0u8; 128];
    let n = tairix_net::tcp::write(pseudo, &meta, &[], &mut buf).expect("serialise SYN");
    buf.truncate(n);
    svc.on_tcp_segment(
        stack,
        name(arrival),
        IpAddr::V6(neighbour),
        IpAddr::V6(local),
        tairix_net::addr::Ecn::NotEct,
        &buf,
        t(5),
        &test_cookie_secret(),
    )
}

/// A link-local address names a host only on its link, so a listener answers
/// a SYN from one on the link it came in on — never the first that could
/// reach the address — and the same address on two links is two peers.
#[test]
fn a_link_local_syn_is_answered_on_its_own_link_and_counted_apart_from_anothers() {
    let mut svc = socket_service();
    let mut stack = two_link_local_stack();
    let who = net_caller(1);
    let listener = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::Stream,
    )
    .expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: listener,
            local: SocketAddr {
                family: NetAddrFamily::V6,
                addr: [0u8; 16],
                port: 8300,
            },
        },
    )
    .expect("bind");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Listen { socket: listener },
    )
    .expect("listen");
    for (link, local) in [("lan", IID_B), ("wan", IID_A)] {
        let answered = link_local_syn(&mut svc, &mut stack, link, link_local(local), 8300);
        assert_eq!(
            egress_of(&answered.tx),
            [name(link)],
            "answered where it was asked"
        );
    }
    assert_eq!(
        svc.defence_counters().half_open_started,
        2,
        "one neighbour address on two links is two handshakes"
    );
}

/// With one link a link-local address can be on, that link is its default
/// zone: a stream, a datagram and an echo to it need name none.
#[test]
fn a_link_local_peer_on_the_only_link_is_reached_without_naming_it() {
    let mut svc = socket_service();
    let mut stack = past_dad(routed_stack(), &["wan"]);
    let who = net_caller(1);
    let peer = SocketAddr {
        family: NetAddrFamily::V6,
        addr: link_local(NEIGHBOUR_IID).octets(),
        port: 80,
    };
    let stream = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::Stream,
    )
    .expect("open");
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let connect = SocketRequest::Connect {
        socket: stream,
        peer,
        interface: None,
    };
    let out = svc
        .serve(
            &mut stack,
            &who,
            &RecordingSink::new(),
            &mut ent,
            &encode_request(&connect),
            &mut reply,
            t(5),
        )
        .expect("the default zone");
    assert_eq!(egress_of(&out.tx), [name("wan")]);
    let mut stack = two_link_local_stack();
    let datagram = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::Datagram,
    )
    .expect("open");
    let send = SocketRequest::Send {
        socket: datagram,
        dest: Some(peer),
        interface: None,
        payload: b"x",
    };
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &send),
        Err(Errno::OutOfRange),
        "two links could carry it"
    );
    let pinned = SocketRequest::Send {
        socket: datagram,
        dest: Some(peer),
        interface: Some(name("lan")),
        payload: b"x",
    };
    assert_eq!(serve_req(&mut svc, &mut stack, &who, &pinned), Ok(()));
}

/// A stream to a link-local address must name the link it is on where more
/// than one could carry it: the connection is refused rather than sent out
/// whichever link is first.
#[test]
fn a_stream_to_a_link_local_peer_names_its_link() {
    let mut svc = socket_service();
    let mut stack = two_link_local_stack();
    let who = net_caller(1);
    let peer = SocketAddr {
        family: NetAddrFamily::V6,
        addr: link_local(NEIGHBOUR_IID).octets(),
        port: 80,
    };
    let connect = |socket, interface| SocketRequest::Connect {
        socket,
        peer,
        interface,
    };
    let unnamed = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::Stream,
    )
    .expect("open");
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &connect(unnamed, None)),
        Err(Errno::OutOfRange)
    );
    let named = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::Stream,
    )
    .expect("open");
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let out = svc
        .serve(
            &mut stack,
            &who,
            &RecordingSink::new(),
            &mut ent,
            &encode_request(&connect(named, Some(name("lan")))),
            &mut reply,
            t(5),
        )
        .expect("connect over lan");
    assert_eq!(
        egress_of(&out.tx),
        [name("lan")],
        "the SYN leaves by the named link"
    );
}

/// An echo request to a link-local address goes out the link it names, and is
/// refused rather than sent out whichever comes first when it names none.
#[test]
fn an_echo_to_a_link_local_host_leaves_by_the_link_it_names() {
    let mut svc = socket_service();
    let mut stack = two_link_local_stack();
    let who = raw_caller(1);
    let socket = open_in(
        &mut svc,
        &mut stack,
        &who,
        NetAddrFamily::V6,
        SocketType::IcmpEcho,
    )
    .expect("open");
    let echo = |interface| SocketRequest::SendEcho {
        socket,
        dest: Some(SocketAddr {
            family: NetAddrFamily::V6,
            addr: link_local(NEIGHBOUR_IID).octets(),
            port: 0,
        }),
        interface,
        sequence: 1,
        hop_limit: None,
        payload: &[],
    };
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &echo(None)),
        Err(Errno::OutOfRange),
        "two links could carry it"
    );
    assert_eq!(
        serve_req(&mut svc, &mut stack, &who, &echo(Some(name("gone")))),
        Err(Errno::NotFound)
    );
    let mut ent = seeded_entropy();
    let mut reply = [0u8; 64];
    let out = svc
        .serve(
            &mut stack,
            &who,
            &RecordingSink::new(),
            &mut ent,
            &encode_request(&echo(Some(name("lan")))),
            &mut reply,
            t(5),
        )
        .expect("the named link carries it");
    assert_eq!(egress_of(&out.tx), [name("lan")]);
}

/// A machine with more memory holds more neighbours on every interface: a
/// sweep that fills the smallest machine's cache displaces nothing on it.
#[test]
fn the_neighbour_cache_follows_the_machines_memory() {
    let hosts = u16::try_from(tairix_net::neigh::MIN_CAPACITY).expect("fits") + 8;
    let abandoned_by = |memory_bytes| {
        let mut stack = empty_stack().sized_for(memory_bytes);
        stack
            .add_interface(name("eth0"), facts(MAC_A), 0, t(0))
            .expect("add interface");
        stack
            .addr_add(name("eth0"), NetAddrFamily::V4, 16, v4_bytes(V4_A), t(1))
            .expect("addr add");
        for host in 0..hosts {
            let [high, low] = host.to_be_bytes();
            let probe = tairix_net::stack::EchoProbe {
                dest: IpAddr::V4(Ipv4Addr::new(10, 0, 100 + high, low)),
                identifier: 1,
                sequence: host,
                hop_limit: None,
                payload: &[],
            };
            stack
                .originate_echo(&probe, None, t(2))
                .expect("routed on-link");
        }
        stack
            .interface(name("eth0"))
            .expect("managed")
            .stack()
            .counters()
            .pending_dropped
    };
    assert_eq!(abandoned_by(0), 8);
    assert_eq!(abandoned_by(4 << 30), 0);
}

#[path = "loopback_tests.rs"]
mod loopback;
