//! The loopback interface's engine: its addresses from the start, no
//! neighbour resolution, every local address answered for, and an ordinary
//! interface refusing loopback addresses off the wire.

use super::*;
use crate::iface::AddrError;
use crate::tcp::{SeqNumber, TcpFlags, TcpOptions};
use crate::test_support::random_source;
use alloc::collections::VecDeque;
use tairix_abi::driver::net::{
    Attachment, LinkMedium, McastFilter, ETHERNET_HEADER_LEN as LINK_HEADER,
};

const KEY: HashSeed = HashSeed::from_words(0x4c4f_4f50_0000_0001, 0x4c4f_4f50_0000_0002);
const NIC_MAC: MacAddress = MacAddress([0x02, 0xAA, 0, 0, 0, 0x01]);
const PEER_MAC: MacAddress = MacAddress([0x02, 0xBB, 0, 0, 0, 0x02]);
const NIC_IID: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 0xA1];
/// An address another interface of this host holds.
const OWN_V4: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const OWN_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x15);
const PEER_V4: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 99);
const PEER_V6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x99);

fn t(secs: i64) -> Duration64 {
    Duration64::from_secs(secs)
}

fn loopback() -> Stack {
    let facts = DeviceFacts {
        mac: MacAddress([0; 6]),
        medium: LinkMedium::Ethernet,
        permanent: MacAddress([0; 6]),
        attachment: Attachment::default(),
        mtu: DeviceFacts::MAX_MTU,
        link: LinkState::Up,
        offloads: NetOffloads::empty(),
        rx_queues: 1,
        max_tx_frame: DeviceFacts::MAX_MTU + LINK_HEADER,
        multicast_filter: McastFilter::Unfiltered,
    };
    let mut config = StackConfig::new(facts, [0; 8], KEY);
    config.iface = IfaceConfig::loopback();
    Stack::new(&config, random_source(), t(0)).expect("valid facts")
}

/// An ordinary interface holding `OWN_V4`, its link-local preferred.
fn nic() -> Stack {
    let facts = DeviceFacts {
        mac: NIC_MAC,
        medium: LinkMedium::Ethernet,
        permanent: NIC_MAC,
        attachment: Attachment::default(),
        mtu: 1500,
        link: LinkState::Up,
        offloads: NetOffloads::empty(),
        rx_queues: 1,
        max_tx_frame: 1500 + LINK_HEADER,
        multicast_filter: McastFilter::Unfiltered,
    };
    let mut stack = Stack::new(
        &StackConfig::new(facts, NIC_IID, KEY),
        random_source(),
        t(0),
    )
    .expect("valid facts");
    stack.set_ipv4_config(OWN_V4, 24, None).expect("address");
    stack.advance_collect(t(0));
    stack.advance_collect(t(1));
    assert!(stack.iface().link_local().is_some(), "DAD settled");
    stack
}

fn syn() -> TcpSegmentMeta {
    TcpSegmentMeta {
        source_port: 40_000,
        destination_port: 445,
        seq: SeqNumber::new(1),
        ack: SeqNumber::new(0),
        flags: TcpFlags::SYN,
        window: 1000,
        urgent: 0,
        options: TcpOptions::new(),
    }
}

/// Feed every frame back in, as the loopback device does.
fn loop_back(stack: &mut Stack, frames: Vec<TxFrame>) -> Vec<StackEvent> {
    let mut events = Vec::new();
    let mut queue: VecDeque<TxFrame> = frames.into();
    for _ in 0..16 {
        let Some(frame) = queue.pop_front() else {
            break;
        };
        let out = stack.on_frame_collect(&frame.bytes, t(2));
        events.extend(out.events);
        queue.extend(out.frames);
    }
    assert!(queue.is_empty(), "the loop settles");
    events
}

fn segment_addresses(events: &[StackEvent]) -> Vec<(IpAddr, IpAddr)> {
    events
        .iter()
        .filter_map(|event| match event {
            StackEvent::TcpSegment {
                source,
                destination,
                ..
            } => Some((*source, *destination)),
            _ => None,
        })
        .collect()
}

/// A UDP datagram from the peer, addressed by `source` to `destination`.
fn datagram_frame(source: IpAddr, destination: IpAddr) -> Vec<u8> {
    let payload = b"probe";
    let mut message = vec![0u8; udp::UDP_HEADER_LEN + payload.len()];
    let (packet, ethertype) = match (source, destination) {
        (IpAddr::V4(source), IpAddr::V4(destination)) => {
            udp::write(
                udp::Pseudo::V4 {
                    source,
                    destination,
                },
                5000,
                6000,
                payload,
                &mut message,
            )
            .expect("udp");
            let mut packet = vec![0u8; IPV4_HEADER_LEN + message.len()];
            Ipv4Header::new(source, destination, PROTOCOL_UDP)
                .write(&mut packet, message.len())
                .expect("ipv4");
            packet[IPV4_HEADER_LEN..].copy_from_slice(&message);
            (packet, ETHERTYPE_IPV4)
        }
        (IpAddr::V6(source), IpAddr::V6(destination)) => {
            udp::write(
                udp::Pseudo::V6 {
                    source,
                    destination,
                },
                5000,
                6000,
                payload,
                &mut message,
            )
            .expect("udp");
            let mut packet = vec![0u8; IPV6_HEADER_LEN + message.len()];
            write_ipv6_into(
                &mut packet,
                &Ipv6Header::new(source, destination, PROTOCOL_UDP),
                &message,
            )
            .expect("ipv6");
            (packet, ETHERTYPE_IPV6)
        }
        _ => unreachable!("one family"),
    };
    let mut frame = vec![0u8; ETHERNET_HEADER_LEN + packet.len()];
    write_header(&mut frame, NIC_MAC, PEER_MAC, ethertype).expect("ethernet");
    frame[ETHERNET_HEADER_LEN..].copy_from_slice(&packet);
    frame
}

fn delivers(stack: &mut Stack, source: IpAddr, destination: IpAddr) -> bool {
    stack
        .on_frame_collect(&datagram_frame(source, destination), t(2))
        .events
        .iter()
        .any(|event| matches!(event, StackEvent::UdpDatagram { .. }))
}

#[test]
fn the_loopback_interface_holds_its_addresses_from_the_start_and_announces_nothing() {
    let mut lo = loopback();
    assert_eq!(lo.iface().ipv4(), Some(LOOPBACK_V4));
    let v6: Vec<_> = lo.iface().ipv6_addresses().collect();
    assert_eq!(v6.len(), 1);
    assert_eq!((v6[0].addr, v6[0].prefix_len), LOOPBACK_V6);
    assert!(!v6[0].tentative);
    assert_eq!(lo.iface().link_local(), None);
    for secs in 0..10 {
        let out = lo.advance_collect(t(secs));
        assert!(out.frames.is_empty() && out.events.is_empty());
    }
    lo.join_multicast(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), t(10))
        .expect("join");
    lo.join_multicast(
        IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb)),
        t(10),
    )
    .expect("join");
    let out = lo.advance_collect(t(11));
    assert!(out.frames.is_empty(), "no router listens on loopback");
}

#[test]
fn a_segment_to_localhost_goes_at_once_and_arrives_from_localhost() {
    let mut lo = loopback();
    for dest in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2)] {
        let out = lo
            .send_tcp_collect(IpAddr::V4(dest), &syn(), b"", None, t(2))
            .expect("send");
        assert_eq!(out.frames.len(), 1, "no neighbour to resolve");
        let events = loop_back(&mut lo, out.frames);
        assert_eq!(
            segment_addresses(&events),
            [(IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V4(dest))]
        );
    }
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let out = lo
        .send_tcp_collect(v6, &syn(), b"", None, t(2))
        .expect("send");
    assert_eq!(
        segment_addresses(&loop_back(&mut lo, out.frames)),
        [(v6, v6)]
    );
}

#[test]
fn a_segment_to_another_local_address_leaves_from_that_address() {
    let mut lo = loopback();
    for dest in [IpAddr::V4(OWN_V4), IpAddr::V6(OWN_V6)] {
        assert!(lo.tcp_local_mss(dest, t(2)).is_some());
        let out = lo
            .send_tcp_collect(dest, &syn(), b"data", None, t(2))
            .expect("send");
        assert_eq!(
            segment_addresses(&loop_back(&mut lo, out.frames)),
            [(dest, dest)]
        );
    }
}

#[test]
fn a_datagram_and_an_echo_to_localhost_come_back() {
    let mut lo = loopback();
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let out = lo
        .send_datagram_collect(v6, 5000, 6000, b"hello", t(2))
        .expect("send");
    let events = loop_back(&mut lo, out.frames);
    assert!(events.contains(&StackEvent::UdpDatagram {
        source: v6,
        destination: v6,
        source_port: 5000,
        destination_port: 6000,
        source_on_link: true,
        payload: b"hello".to_vec(),
    }));
    let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let out = lo
        .send_echo_request_collect(v4, 7, 1, b"ping", t(2))
        .expect("send");
    let events = loop_back(&mut lo, out.frames);
    assert!(events.iter().any(
        |event| matches!(event, StackEvent::EchoRequestServed { source, .. } if *source == v4)
    ));
    assert!(events
        .iter()
        .any(|event| matches!(event, StackEvent::EchoReply { source, .. } if *source == v4)));
}

#[test]
fn an_ordinary_interface_drops_loopback_addresses_off_the_wire() {
    let mut nic = nic();
    let link_local = IpAddr::V6(nic.iface().link_local().expect("link-local"));
    assert!(delivers(&mut nic, IpAddr::V4(PEER_V4), IpAddr::V4(OWN_V4)));
    assert!(!delivers(
        &mut nic,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(OWN_V4)
    ));
    assert!(delivers(&mut nic, IpAddr::V6(PEER_V6), link_local));
    assert!(!delivers(
        &mut nic,
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        link_local
    ));
}

#[test]
fn the_loopback_interface_takes_its_addresses_back_when_a_family_returns() {
    let mut lo = loopback();
    lo.set_ipv4_enabled(false);
    assert_eq!(lo.iface().ipv4(), None);
    lo.set_ipv4_enabled(true);
    assert_eq!(lo.iface().ipv4(), Some(LOOPBACK_V4));
    lo.set_ipv6_enabled(false, t(1));
    assert_eq!(lo.iface().ipv6_addresses().len(), 0);
    lo.set_ipv6_enabled(true, t(2));
    assert!(lo.iface().is_assigned(LOOPBACK_V6.0), "usable at once");
}

#[test]
fn only_the_loopback_interface_holds_loopback_addresses() {
    let mut ordinary = Iface::new(&IfaceConfig::new(NIC_IID), random_source(), t(0));
    assert_eq!(
        ordinary.set_ipv4(Ipv4Addr::LOCALHOST, 8),
        Err(AddrError::NotUnicast)
    );
    assert_eq!(
        ordinary.add_ipv6_static(Ipv6Addr::LOCALHOST, 128, t(0)),
        Err(AddrError::NotUnicast)
    );
    let mut lo = Iface::new(&IfaceConfig::loopback(), random_source(), t(0));
    assert!(!lo.remove_ipv6(LOOPBACK_V6.0), "the loopback address stays");
    assert!(lo.is_loopback() && !ordinary.is_loopback());
}
