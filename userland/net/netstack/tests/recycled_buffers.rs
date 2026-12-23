//! What a send is built in comes back for the next one.
//!
//! Every frame leaves its engine in a buffer the engine took from its own
//! pool; queued, it is copied into the shared ring and its buffer is handed
//! back. The batch that carried it, and the vector its frames sat in, go back
//! to the stack's own spares. So a steady stream of segments is built in
//! storage already held, rather than in storage allocated per segment.

use core::net::{IpAddr, Ipv4Addr};

use tairix_abi::driver::net::{
    Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, Net, NetOffloads,
    ETHERNET_FRAME_LEN, ETHERNET_HEADER_LEN,
};
use tairix_abi::driver::net_ring::{FrameRings, RingGeometry, ServiceReport, REGION_ALIGN_PADDING};
use tairix_abi::driver::BufferClass;
use tairix_abi::net_ipc::{NetAddrFamily, IF_NAME_LEN};
use tairix_abi::{DriverError, Duration64};
use tairix_fuzzseed::meter::{metered, Metered};
use tairix_net::addr::Ecn;
use tairix_net::arp::{ArpPacket, ARP_PACKET_LEN, OP_REQUEST};
use tairix_net::iface::RandomSource;
use tairix_net::tcp::{SeqNumber, TcpFlags, TcpOptions, TcpSegmentMeta};
use tairix_netstack::{FrameService, LocalFrameService, Netstack, ServiceHint};

#[global_allocator]
static ALLOC: Metered = Metered;

/// Ring geometry: sixteen slots each way, one receive queue.
const GEOMETRY: RingGeometry =
    match RingGeometry::new(16, 16, ETHERNET_FRAME_LEN, ETHERNET_FRAME_LEN, 1) {
        Ok(geometry) => geometry,
        Err(_) => panic!("valid geometry"),
    };

const OWN: MacAddress = MacAddress([0x02, 0xAA, 0, 0, 0, 1]);
const PEER: MacAddress = MacAddress([0x02, 0xBB, 0, 0, 0, 2]);
const OWN_V4: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const PEER_V4: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

#[derive(Debug)]
struct FixedRandom;

impl RandomSource for FixedRandom {
    fn fill_random(&mut self, out: &mut [u8]) {
        out.fill(0xA5);
    }
}

/// A device that takes what it is given and delivers nothing of its own.
struct Sink;

impl Net for Sink {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(DeviceFacts {
            mac: OWN,
            medium: LinkMedium::Ethernet,
            permanent: OWN,
            attachment: Attachment::default(),
            mtu: 1500,
            link: LinkState::Up,
            offloads: NetOffloads::empty(),
            rx_queues: 1,
            max_tx_frame: ETHERNET_FRAME_LEN,
            multicast_filter: McastFilter::Unfiltered,
        })
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        while rings.tx.skip().map_err(DriverError::from_errno)?.is_some() {}
        Ok(ServiceReport {
            link: LinkState::Up,
            ..ServiceReport::default()
        })
    }
}

fn eth0() -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..4].copy_from_slice(b"eth0");
    out
}

fn at(secs: i64) -> Duration64 {
    Duration64::from_secs(secs)
}

/// The peer asking who holds the stack's address, which teaches the stack
/// where the peer is.
fn asked_by_peer() -> Vec<u8> {
    let mut frame = vec![0u8; ETHERNET_HEADER_LEN as usize + ARP_PACKET_LEN];
    frame[..6].copy_from_slice(MacAddress::BROADCAST.as_octets());
    frame[6..12].copy_from_slice(PEER.as_octets());
    frame[12..14].copy_from_slice(&[0x08, 0x06]);
    ArpPacket {
        operation: OP_REQUEST,
        sender_hardware: PEER,
        sender_protocol: PEER_V4,
        target_hardware: MacAddress([0; 6]),
        target_protocol: OWN_V4,
    }
    .write(&mut frame[ETHERNET_HEADER_LEN as usize..])
    .expect("an ARP packet fits");
    frame
}

/// Send one full segment to the peer and queue it for the device.
fn send(stack: &mut Netstack, fs: &mut impl FrameService, seq: u32, payload: &[u8]) {
    let meta = TcpSegmentMeta {
        source_port: 40_000,
        destination_port: 80,
        seq: SeqNumber::new(seq),
        ack: SeqNumber::new(1),
        flags: TcpFlags::ACK,
        window: 65_535,
        urgent: 0,
        options: TcpOptions::default(),
    };
    let mut tx = stack.batch();
    stack
        .send_tcp_on(
            eth0(),
            IpAddr::V4(OWN_V4),
            IpAddr::V4(PEER_V4),
            &meta,
            payload,
            None,
            Ecn::NotEct,
            at(2),
            &mut tx,
        )
        .expect("sent");
    let [(tag, frames)] = tx.as_mut_slice() else {
        panic!("one channel carries it");
    };
    assert_eq!(*tag, eth0());
    assert_eq!(frames.len(), 1, "the peer is known: one frame, no question");
    stack.queue_tx(eth0(), fs, frames).expect("queued");
    stack.recycle_batch(tx);
    fs.service().expect("the device takes it");
}

/// Regression: a frame handed on was dropped with its buffer, so the engine
/// allocated and zeroed a fresh one for every segment it sent; and each send
/// built its batch, and the vector its frames sat in, afresh.
#[test]
fn a_steady_send_allocates_nothing() {
    let mut stack = Netstack::new(
        Box::new(|| Box::new(FixedRandom) as Box<dyn RandomSource>),
        Box::new(|| Box::new(|| 0u32) as Box<dyn FnMut() -> u32>),
        tairix_hash::HashSeed::from_words(0xF10E_5EED_0000_0001, 0xF10E_5EED_0000_0002),
    );
    let facts = Sink.device_facts().expect("facts");
    stack
        .add_interface(eth0(), facts, 0, at(0))
        .expect("add interface");
    let mut own = [0u8; 16];
    own[..4].copy_from_slice(&OWN_V4.octets());
    stack
        .addr_add(eth0(), NetAddrFamily::V4, 24, own, at(0))
        .expect("address");
    let mut buffer = vec![0u8; GEOMETRY.region_len() + REGION_ALIGN_PADDING];
    let mut fs = LocalFrameService::new(Sink, &mut buffer, GEOMETRY, BufferClass::NonSensitive)
        .expect("frame service");
    FrameRings::bind(fs.region(), GEOMETRY, BufferClass::NonSensitive)
        .expect("bind")
        .rx_ring(0)
        .expect("rx0")
        .push(facts.attachment.generation, &asked_by_peer())
        .expect("received");
    stack
        .service_interface(eth0(), &mut fs, at(1), ServiceHint::default())
        .expect("pump");

    // The first segments size the engine's buffers to the stream's.
    let payload = [0x5Au8; 1400];
    let mut seq = 1;
    for _ in 0..4 {
        send(&mut stack, &mut fs, seq, &payload);
        seq += 1400;
    }
    let ((), metering) = metered(|| send(&mut stack, &mut fs, seq, &payload));
    assert_eq!(metering.allocations, 0, "{metering:?}");
}
