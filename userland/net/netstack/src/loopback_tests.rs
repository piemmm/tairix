//! The loopback interface through the socket layer: connections and
//! datagrams to this host stay on it, forgeries of its addresses are refused
//! off the wire, and it cannot be configured.

use super::*;
use crate::iface::LOOPBACK_QUEUE_BYTES;
use crate::LOOPBACK_NAME;
use tairix_abi::net::{decode_accept_reply, SocketDatagram};

const LISTEN_PORT: u16 = 8080;

fn stack_with_loopback() -> Netstack {
    let mut stack = routed_stack();
    stack.add_loopback(t(1)).expect("loopback");
    stack
}

/// Serve `request`, returning its reply bytes and the frames it produced.
fn serve_tx(
    svc: &mut SocketService,
    stack: &mut Netstack,
    who: &Caller,
    request: SocketRequest<'_>,
) -> (Vec<u8>, FrameBatch) {
    let mut response = [0u8; 128];
    let mut entropy = seeded_entropy();
    let reply =
        svc_serve(svc, stack, who, &mut entropy, request, &mut response, t(2)).expect("served");
    (response[..reply.len].to_vec(), reply.tx)
}

/// Queue a batch as the service's transmit path does, asserting none of it
/// would leave the host.
fn transmit(stack: &mut Netstack, batch: FrameBatch) {
    for (name, mut frames) in batch {
        assert_eq!(name, LOOPBACK_NAME, "nothing leaves the host");
        stack.queue_loopback(&mut frames);
    }
}

/// Run the loopback interface until nothing waits, routing its events
/// through the socket layer, returning every delivery posted.
fn settle(stack: &mut Netstack, svc: &mut SocketService) -> Vec<Delivery> {
    let secret = test_cookie_secret();
    let mut posted = Vec::new();
    for _ in 0..64 {
        let outcome = stack.service_loopback(t(2)).expect("loopback present");
        for event in &outcome.events {
            assert!(!stack.forged(outcome.interface, event));
            match event {
                StackEvent::TcpSegment {
                    source,
                    destination,
                    ecn,
                    segment,
                } => {
                    let io = svc.on_tcp_segment(
                        stack,
                        outcome.interface,
                        *source,
                        *destination,
                        *ecn,
                        segment,
                        t(2),
                        &secret,
                    );
                    transmit(stack, io.tx);
                }
                StackEvent::UdpDatagram { .. } => {
                    posted.extend(svc.deliver(event, outcome.interface, t(2)));
                }
                _ => {}
            }
        }
        let tx = svc.deliver_owed(stack, t(2), &mut |port, frame| {
            posted.push(Delivery {
                deliver_port: port,
                datagram: frame.to_vec(),
            });
            Ok(())
        });
        transmit(stack, tx);
        if !stack.loopback_pending() {
            return posted;
        }
    }
    panic!("the loopback interface never went quiet");
}

fn listener(svc: &mut SocketService, stack: &mut Netstack, who: &Caller) -> u32 {
    let socket = open_socket(svc, stack, who, SocketType::Stream).expect("open");
    serve_req(
        svc,
        stack,
        who,
        &SocketRequest::Bind {
            socket,
            local: v4_addr(0, 0, 0, 0, LISTEN_PORT),
        },
    )
    .expect("bind");
    serve_req(svc, stack, who, &SocketRequest::Listen { socket }).expect("listen");
    socket
}

/// Connect a new stream to `peer`, accept it, and send `payload` across,
/// returning what the accepted side received and the address pair it saw.
fn round_trip(peer: Ipv4Addr, payload: &[u8]) -> (Vec<u8>, SocketAddr, SocketAddr) {
    let mut stack = stack_with_loopback();
    let mut svc = socket_service();
    let who = net_caller(1);
    let listening = listener(&mut svc, &mut stack, &who);
    let client = open_socket(&mut svc, &mut stack, &who, SocketType::Stream).expect("open");
    let (_, tx) = serve_tx(
        &mut svc,
        &mut stack,
        &who,
        SocketRequest::Connect {
            socket: client,
            peer: sockaddr_v4(peer, LISTEN_PORT),
            interface: None,
        },
    );
    transmit(&mut stack, tx);
    let posted = settle(&mut stack, &mut svc);
    let event = |wanted: SocketStreamEvent<'_>| {
        posted
            .iter()
            .any(|d| SocketStreamEvent::parse(&d.datagram) == Ok(wanted))
    };
    assert!(event(SocketStreamEvent::Connected { socket: client }));
    assert!(event(SocketStreamEvent::Accepted { socket: listening }));
    let (reply, tx) = serve_tx(
        &mut svc,
        &mut stack,
        &who,
        SocketRequest::Accept {
            socket: listening,
            deliver_port: 0x6000,
        },
    );
    transmit(&mut stack, tx);
    let accepted = decode_accept_reply(&reply).expect("accepted");
    let (_, tx) = serve_tx(
        &mut svc,
        &mut stack,
        &who,
        SocketRequest::Send {
            socket: client,
            dest: None,
            interface: None,
            payload,
        },
    );
    transmit(&mut stack, tx);
    let posted = settle(&mut stack, &mut svc);
    (
        stream_data(&posted, accepted.socket),
        accepted.peer,
        accepted.local,
    )
}

#[test]
fn a_stream_to_localhost_connects_and_carries_data() {
    let (received, peer, local) = round_trip(Ipv4Addr::LOCALHOST, b"hello over loopback");
    assert_eq!(received, b"hello over loopback");
    assert_eq!(peer.addr, sockaddr_v4(Ipv4Addr::LOCALHOST, 0).addr);
    assert_eq!(local, sockaddr_v4(Ipv4Addr::LOCALHOST, LISTEN_PORT));
}

#[test]
fn a_stream_to_the_hosts_own_address_never_leaves_the_host() {
    let (received, peer, local) = round_trip(V4_A, b"to myself");
    assert_eq!(received, b"to myself");
    assert_eq!(
        peer.addr,
        sockaddr_v4(V4_A, 0).addr,
        "it comes from the address it went to"
    );
    assert_eq!(local, sockaddr_v4(V4_A, LISTEN_PORT));
}

#[test]
fn a_datagram_to_localhost_reaches_its_socket() {
    let mut stack = stack_with_loopback();
    let mut svc = socket_service();
    let who = net_caller(1);
    let receiver = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open");
    serve_req(
        &mut svc,
        &mut stack,
        &who,
        &SocketRequest::Bind {
            socket: receiver,
            local: v4_addr(127, 0, 0, 1, 7000),
        },
    )
    .expect("bind to localhost");
    let sender = open_socket(&mut svc, &mut stack, &who, SocketType::Datagram).expect("open");
    let (_, tx) = serve_tx(
        &mut svc,
        &mut stack,
        &who,
        SocketRequest::Send {
            socket: sender,
            dest: Some(v4_addr(127, 0, 0, 1, 7000)),
            interface: None,
            payload: b"query",
        },
    );
    transmit(&mut stack, tx);
    let posted = settle(&mut stack, &mut svc);
    let datagram = posted
        .iter()
        .find_map(|d| SocketDatagram::parse(&d.datagram).ok())
        .expect("delivered");
    assert_eq!(datagram.socket, receiver);
    assert_eq!(datagram.interface, LOOPBACK_NAME);
    assert_eq!(datagram.payload, b"query");
}

#[test]
fn traffic_claiming_this_hosts_addresses_is_refused_off_the_wire() {
    let mut stack = stack_with_loopback();
    let segment = |source| StackEvent::TcpSegment {
        source: IpAddr::V4(source),
        destination: IpAddr::V4(V4_A),
        ecn: tairix_net::addr::Ecn::NotEct,
        segment: Vec::new(),
    };
    assert!(!stack.forged(name("wan"), &segment(V4_B)));
    assert!(!stack.forged(LOOPBACK_NAME, &segment(V4_A)));
    assert!(stack.forged(name("wan"), &segment(V4_A)));
    assert!(stack.forged(name("wan"), &segment(Ipv4Addr::new(127, 0, 0, 5))));
    let wan = stack
        .counters_records(0, 8)
        .into_iter()
        .find(|record| record.name == name("wan"))
        .expect("wan listed");
    assert_eq!(wan.counters.rx_dropped, 2);
}

#[test]
fn the_loopback_interface_is_listed_and_cannot_be_configured() {
    let mut stack = stack_with_loopback();
    let facts = stack
        .facts_records(0, 8)
        .into_iter()
        .find(|record| record.name == LOOPBACK_NAME)
        .expect("listed");
    assert_eq!(facts.kind, NetIfKind::Loopback);
    let state = stack
        .state_records(0, 8)
        .into_iter()
        .find(|record| record.name == LOOPBACK_NAME)
        .expect("listed");
    assert!(state.link_up);
    let held: Vec<_> = state.addrs[..usize::from(state.addr_count)]
        .iter()
        .map(|addr| (addr.addr, addr.prefix))
        .collect();
    assert!(held.contains(&(v4_bytes(Ipv4Addr::LOCALHOST), 8)));
    assert!(held.contains(&(Ipv6Addr::LOCALHOST.octets(), 128)));
    assert_eq!(stack.add_loopback(t(2)), Err(Errno::AlreadyExists));
    assert_eq!(
        stack.addr_add(LOOPBACK_NAME, NetAddrFamily::V4, 32, v4_bytes(V4_B), t(2)),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        stack.route_add(LOOPBACK_NAME, NetAddrFamily::V4, 8, v4_bytes(V4_B), None),
        Err(Errno::PermissionDenied)
    );
    let msg = NetInterfaceConfigMsg {
        alias: LOOPBACK_NAME,
        match_mac: None,
        match_node: None,
        ipv4: NetIpv4Config::Disabled,
        ipv6: NetIpv6Config::Disabled,
        mtu: 0,
        dns: NetDnsServers::EMPTY,
        discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
    };
    assert_eq!(
        stack.apply_interface_config(&msg, t(2)),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn all_of_127_8_is_local_only_while_the_loopback_interface_is_present() {
    let mut stack = routed_stack();
    let other = v4_bytes(Ipv4Addr::new(127, 0, 0, 2));
    assert!(!stack.has_local_address(NetAddrFamily::V4, other));
    stack.add_loopback(t(1)).expect("loopback");
    assert!(stack.has_local_address(NetAddrFamily::V4, other));
}

#[test]
fn the_loopback_queue_drops_and_counts_what_it_cannot_hold() {
    let mut stack = stack_with_loopback();
    let frame = || TxFrame {
        bytes: vec![0u8; 64 << 10],
        ..TxFrame::default()
    };
    let held = LOOPBACK_QUEUE_BYTES / (64 << 10);
    stack.queue_loopback(&mut (0..=held).map(|_| frame()).collect());
    let lo = stack
        .counters_records(0, 8)
        .into_iter()
        .find(|record| record.name == LOOPBACK_NAME)
        .expect("listed");
    assert_eq!(lo.counters.rx_dropped, 1);
}
