use alloc::vec;

use super::*;
use crate::addr::Ipv4Addr;

const TEST_KEY: HashSeed = HashSeed::from_words(0x5041_524B_4544_0001, 0x5041_524B_4544_0002);

fn hop(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 0, 2, last))
}

/// A packet of `len` bytes, each `mark`.
fn packet(mark: u8, len: usize) -> ParkedPacket {
    ParkedPacket {
        ethertype: 0x0800,
        packet: vec![mark; len],
        offload: TxOffload::None,
    }
}

fn marks(packets: impl IntoIterator<Item = ParkedPacket>) -> Vec<u8> {
    packets.into_iter().map(|parked| parked.packet[0]).collect()
}

/// Park a packet, answering the marks of those given up for it.
fn park(parked: &mut ParkedPackets, next_hop: IpAddr, packet: ParkedPacket) -> Vec<u8> {
    let mut dropped = Vec::new();
    parked.park(next_hop, packet, |given_up| dropped.push(given_up));
    marks(dropped)
}

#[test]
fn each_next_hop_is_released_alone_and_in_order() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    for (next_hop, mark) in [(1, 1), (2, 2), (1, 3)] {
        assert!(park(&mut parked, hop(next_hop), packet(mark, 40)).is_empty());
    }
    assert_eq!(marks(parked.take(hop(1))), [1, 3]);
    assert!(!parked.holds(hop(1)));
    assert!(parked.take(hop(1)).is_empty());
    assert_eq!(marks(parked.take(hop(2))), [2]);
    assert_eq!(parked.bytes, 0);
}

#[test]
fn a_full_queue_drops_its_own_oldest() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    park(&mut parked, hop(9), packet(9, 40));
    let half = PER_HOP_BYTES / 2 - PACKET_OVERHEAD;
    assert!(park(&mut parked, hop(1), packet(1, half)).is_empty());
    assert!(park(&mut parked, hop(1), packet(2, half)).is_empty());
    assert_eq!(park(&mut parked, hop(1), packet(3, half)), [1]);
    assert_eq!(marks(parked.take(hop(1))), [2, 3]);
    assert_eq!(
        marks(parked.take(hop(9))),
        [9],
        "another next hop's is kept"
    );
}

#[test]
fn a_datagram_of_the_largest_size_is_held_whole() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    // 65535 bytes at the smallest IPv6 path MTU.
    let fragments = 65_535usize.div_ceil(1232);
    for _ in 0..fragments {
        assert!(park(&mut parked, hop(1), packet(1, 1280)).is_empty());
    }
    assert_eq!(parked.take(hop(1)).len(), fragments);
}

#[test]
fn full_queues_drop_the_oldest_of_the_next_hop_waited_on_longest() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    let whole = PER_HOP_BYTES - PACKET_OVERHEAD;
    let hops = u8::try_from(TOTAL_BYTES / PER_HOP_BYTES).unwrap();
    for last in 1..=hops {
        assert!(park(&mut parked, hop(last), packet(last, whole)).is_empty());
    }
    assert_eq!(park(&mut parked, hop(100), packet(100, 40)), [1]);
    assert!(!parked.holds(hop(1)));
    assert!(parked.holds(hop(2)));
    assert!(parked.holds(hop(100)));
}

#[test]
fn a_packet_no_queue_could_hold_displaces_nothing() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    park(&mut parked, hop(1), packet(1, 40));
    assert_eq!(park(&mut parked, hop(1), packet(2, PER_HOP_BYTES)), [2]);
    assert_eq!(marks(parked.take(hop(1))), [1]);
}

#[test]
fn emptying_takes_every_queue() {
    let mut parked = ParkedPackets::new(TEST_KEY);
    park(&mut parked, hop(1), packet(1, 40));
    park(&mut parked, hop(2), packet(2, 40));
    assert_eq!(parked.take_oldest().map(marks), Some(vec![1]));
    assert_eq!(parked.take_oldest().map(marks), Some(vec![2]));
    assert!(parked.take_oldest().is_none());
    assert_eq!(parked.bytes, 0);
}
