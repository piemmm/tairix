//! IP identification: the value each datagram's Identification field holds.
//!
//! A value an outsider can predict is a liability (RFC 7739 §4): a host-wide
//! counter shows anyone the host talks to how much it sends to everyone else,
//! lets a third party scan through it, and follows the host from one network to
//! the next. A datagram therefore takes the next value of one of [`BUCKETS`]
//! counters, picked by a keyed hash of its source, destination and protocol
//! (RFC 7739 §5.3), so a destination sees only the traffic that shares its
//! counter. Counters start at random values, and one left idle advances by a
//! random amount below the milliseconds it was idle, so even the traffic
//! sharing one is not counted exactly. Every new attachment but a roam within
//! the same network redraws the key and every counter, so nothing of one
//! network's sequence reaches the next.

use alloc::boxed::Box;
use alloc::vec;
use core::hash::Hasher;

use tairix_abi::time::{Duration64, NANOS_PER_MILLI};
use tairix_hash::{HashSeed, SipHash13};

use crate::iface::RandomSource;

/// Counters flows are hashed onto: enough that two flows seldom share one,
/// the only sharing a destination can observe.
pub const BUCKETS: usize = 2048;

/// Starting values drawn per call to the source when redrawing.
const STARTS_PER_DRAW: usize = 64;

/// One counter: the next value it hands out, and the millisecond it last did.
#[derive(Clone, Copy, Debug, Default)]
struct Bucket {
    next: u32,
    used_ms: u32,
}

/// One interface's identification counters.
#[derive(Debug)]
pub struct Identification {
    key: HashSeed,
    buckets: Box<[Bucket]>,
}

impl Identification {
    /// Counters under a key and starting values drawn from `random`.
    pub fn new(random: &mut dyn RandomSource) -> Self {
        let mut ident = Self {
            key: HashSeed::UNKEYED,
            buckets: vec![Bucket::default(); BUCKETS].into_boxed_slice(),
        };
        ident.redraw(random);
        ident
    }

    /// Draw a new key and new starting values, so no value handed out before
    /// can be related to one handed out after.
    pub fn redraw(&mut self, random: &mut dyn RandomSource) {
        let mut key = [0u8; HashSeed::LEN];
        random.fill_random(&mut key);
        self.key = HashSeed::from_bytes(key);
        let mut starts = [0u8; 4 * STARTS_PER_DRAW];
        for chunk in self.buckets.chunks_mut(STARTS_PER_DRAW) {
            let drawn = &mut starts[..4 * chunk.len()];
            random.fill_random(drawn);
            for (bucket, start) in chunk.iter_mut().zip(drawn.as_chunks::<4>().0) {
                *bucket = Bucket {
                    next: u32::from_le_bytes(*start),
                    used_ms: 0,
                };
            }
        }
    }

    /// Hand out `count` consecutive values for a datagram of `protocol` from
    /// `source` to `destination` at `now`, answering the first: each segment a
    /// device cuts a segmentation offload into takes the next. An IPv4 header
    /// carries the low 16 bits.
    pub fn reserve(
        &mut self,
        source: &[u8],
        destination: &[u8],
        protocol: u8,
        count: u32,
        now: Duration64,
        random: &mut dyn RandomSource,
    ) -> u32 {
        let index = self.index(source, destination, protocol);
        let bucket = &mut self.buckets[index];
        let now_ms = millis(now);
        let idle = now_ms.wrapping_sub(bucket.used_ms);
        if idle != 0 {
            bucket.next = bucket.next.wrapping_add(below(idle, random));
            bucket.used_ms = now_ms;
        }
        let first = bucket.next;
        bucket.next = first.wrapping_add(count);
        first
    }

    /// The counter a flow is hashed onto.
    fn index(&self, source: &[u8], destination: &[u8], protocol: u8) -> usize {
        let mut hasher = SipHash13::new(self.key);
        hasher.write(source);
        hasher.write(destination);
        hasher.write_u8(protocol);
        usize::try_from(hasher.finish() % BUCKETS as u64).unwrap_or(0)
    }
}

/// The engine clock in milliseconds, wrapping: only differences are taken.
fn millis(now: Duration64) -> u32 {
    let ms = u64::try_from(now.total_nanos()).unwrap_or(0) / NANOS_PER_MILLI;
    u32::try_from(ms & u64::from(u32::MAX)).unwrap_or(0)
}

/// A value drawn from `random` below `bound`, which is non-zero.
fn below(bound: u32, random: &mut dyn RandomSource) -> u32 {
    let mut draw = [0u8; 4];
    random.fill_random(&mut draw);
    let scaled = (u64::from(u32::from_le_bytes(draw)) * u64::from(bound)) >> 32;
    u32::try_from(scaled).unwrap_or(0)
}

#[cfg(test)]
#[path = "ident_tests.rs"]
mod tests;
