//! Packets waiting for their next hop's link-layer address (RFC 4861 §7.2.2).
//!
//! Each next hop has a queue of its own, so a burst to one that never answers
//! costs only that burst. Both bounds are on bytes, and both make room by
//! dropping what has waited longest: within one next hop's queue its oldest
//! packet, as the RFC asks, and across them the oldest packet of the next hop
//! waited on longest.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_collections::LruMap;
use tairix_hash::{BuildSipHash13, HashSeed};

use crate::addr::IpAddr;
use crate::stack::TxOffload;

/// Bytes one next hop's queue holds: a largest-size IP datagram whole, however
/// many fragments its path cuts it into.
pub(crate) const PER_HOP_BYTES: usize = 128 * 1024;

/// Bytes every queue of an interface holds together.
pub(crate) const TOTAL_BYTES: usize = 8 * PER_HOP_BYTES;

/// What holding a packet costs beyond its own bytes, so that a flood of small
/// ones is bounded by what it takes up.
const PACKET_OVERHEAD: usize = 64;

/// A packet parked while its next hop resolves (stored without its Ethernet
/// header; the header is prepended once the MAC is known).
#[derive(Debug)]
pub(crate) struct ParkedPacket {
    pub(crate) ethertype: u16,
    pub(crate) packet: Vec<u8>,
    /// The transmit offload to attach once the frame is emitted (the
    /// checksum-offset fields are relative to the Ethernet frame, so they are
    /// unaffected by prepending the header here).
    pub(crate) offload: TxOffload,
}

impl ParkedPacket {
    fn cost(&self) -> usize {
        self.packet.len() + PACKET_OVERHEAD
    }
}

/// One next hop's queue, oldest packet first.
#[derive(Debug, Default)]
struct Hop {
    packets: VecDeque<ParkedPacket>,
    bytes: usize,
}

/// The packets an interface holds for next hops still being resolved.
#[derive(Debug)]
pub(crate) struct ParkedPackets {
    /// Keyed by next hop, the one waited on longest first: parking a further
    /// packet for a next hop does not refresh it.
    hops: LruMap<IpAddr, Hop, BuildSipHash13>,
    bytes: usize,
}

impl ParkedPackets {
    pub(crate) fn new(key: HashSeed) -> Self {
        Self {
            hops: LruMap::with_hasher(BuildSipHash13::with_seed(key)),
            bytes: 0,
        }
    }

    /// Whether anything is parked for `next_hop`.
    pub(crate) fn holds(&self, next_hop: IpAddr) -> bool {
        self.hops.contains_key(&next_hop)
    }

    /// Park `packet` for `next_hop`, handing each packet given up for it to
    /// `dropped` — `packet` itself when it can never be held.
    pub(crate) fn park(
        &mut self,
        next_hop: IpAddr,
        packet: ParkedPacket,
        mut dropped: impl FnMut(ParkedPacket),
    ) {
        let cost = packet.cost();
        if cost > PER_HOP_BYTES {
            dropped(packet);
            return;
        }
        while self
            .hops
            .peek(&next_hop)
            .is_some_and(|hop| hop.bytes + cost > PER_HOP_BYTES)
        {
            self.drop_oldest_for(next_hop, &mut dropped);
        }
        while self.bytes + cost > TOTAL_BYTES {
            let Some(oldest) = self.hops.peek_lru().map(|(hop, _)| *hop) else {
                break;
            };
            self.drop_oldest_for(oldest, &mut dropped);
        }
        if !self.holds(next_hop) && self.hops.try_insert(next_hop, Hop::default()).is_err() {
            dropped(packet);
            return;
        }
        let Some(hop) = self.hops.peek_mut(&next_hop) else {
            dropped(packet);
            return;
        };
        if hop.packets.try_reserve(1).is_err() {
            if hop.packets.is_empty() {
                self.hops.remove(&next_hop);
            }
            dropped(packet);
            return;
        }
        hop.packets.push_back(packet);
        hop.bytes += cost;
        self.bytes += cost;
    }

    /// Give up the packet that has waited longest for `next_hop`, and the
    /// queue with it once empty.
    fn drop_oldest_for(&mut self, next_hop: IpAddr, dropped: &mut impl FnMut(ParkedPacket)) {
        let Some(hop) = self.hops.peek_mut(&next_hop) else {
            return;
        };
        if let Some(packet) = hop.packets.pop_front() {
            hop.bytes -= packet.cost();
            self.bytes -= packet.cost();
            dropped(packet);
        }
        if hop.packets.is_empty() {
            self.hops.remove(&next_hop);
        }
    }

    /// Take everything parked for `next_hop`, oldest first.
    pub(crate) fn take(&mut self, next_hop: IpAddr) -> VecDeque<ParkedPacket> {
        let Some(hop) = self.hops.remove(&next_hop) else {
            return VecDeque::new();
        };
        self.bytes -= hop.bytes;
        hop.packets
    }

    /// Take the queue of the next hop waited on longest.
    pub(crate) fn take_oldest(&mut self) -> Option<VecDeque<ParkedPacket>> {
        let (_, hop) = self.hops.pop_lru()?;
        self.bytes -= hop.bytes;
        Some(hop.packets)
    }
}

#[cfg(test)]
#[path = "parked_tests.rs"]
mod tests;
