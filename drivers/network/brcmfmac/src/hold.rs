//! The data frames the radio read while no stack could take them: held back
//! to back in the order they came, storage committed only as they come,
//! until a service hands them on.

use tairix_abi::driver::net_ring::RingBudget;
use tairix_abi::BootFacts;
use tairix_collections::ByteQueue;

use crate::radio::MAX_FRAME;
use crate::sdpcm::READ_BOUND;

/// A held frame's length, ahead of its bytes.
const LEN_BYTES: usize = 2;

/// What the longest frame costs held.
const RECORD_MAX: usize = LEN_BYTES + MAX_FRAME as usize;

/// The fewest bytes held: what one read of the bus can bring.
const FLOOR: usize = READ_BOUND * RECORD_MAX;

/// The most: a frame behind this many is stale by the time a stack takes it.
const CEILING: usize = 256 * RECORD_MAX;

/// Frames held for the stack.
pub struct Held {
    queue: ByteQueue,
}

impl Held {
    /// A hold as large as `machine`'s ring budget affords.
    #[must_use]
    pub fn for_machine(machine: Option<&BootFacts>) -> Self {
        let bound = RingBudget::for_machine(machine)
            .bytes()
            .clamp(FLOOR, CEILING);
        Self {
            queue: ByteQueue::new(bound),
        }
    }

    /// Hold `frame`, answering whether it could be: the hold may be full, or
    /// its storage not to be had.
    #[must_use]
    pub fn push(&mut self, frame: &[u8]) -> bool {
        let Ok(len) = u16::try_from(frame.len()) else {
            return false;
        };
        let Ok(record) = self.queue.append_slot(LEN_BYTES + frame.len()) else {
            return false;
        };
        let (head, body) = record.split_at_mut(LEN_BYTES);
        head.copy_from_slice(&len.to_le_bytes());
        body.copy_from_slice(frame);
        true
    }

    /// The oldest frame held.
    #[must_use]
    pub fn front(&self) -> Option<&[u8]> {
        let (len, rest) = self.queue.pending().split_first_chunk::<LEN_BYTES>()?;
        rest.get(..usize::from(u16::from_le_bytes(*len)))
    }

    /// Let the oldest frame go.
    pub fn pop(&mut self) {
        if let Some(len) = self.front().map(<[u8]>::len) {
            self.queue.consume(LEN_BYTES + len);
        }
    }

    /// Let every frame go.
    pub fn clear(&mut self) {
        self.queue.clear();
    }

    /// Whether nothing is held.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn drained(held: &mut Held) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(frame) = held.front() {
            out.push(frame.to_vec());
            held.pop();
        }
        out
    }

    #[test]
    fn frames_come_out_whole_in_the_order_they_went_in() {
        let mut held = Held::for_machine(None);
        assert!(held.is_empty());
        assert!(held.push(&[1; 60]));
        assert!(held.push(&[2; MAX_FRAME as usize]));
        assert!(held.push(&[]));
        assert!(held.push(&[3; 14]));
        assert_eq!(
            drained(&mut held),
            [
                [1; 60].to_vec(),
                [2; MAX_FRAME as usize].to_vec(),
                Vec::new(),
                [3; 14].to_vec()
            ]
        );
        assert!(held.is_empty());
    }

    #[test]
    fn a_full_hold_refuses_and_takes_again_once_drained() {
        let mut held = Held::for_machine(None);
        let mut taken = 0;
        while held.push(&[0x5A; MAX_FRAME as usize]) {
            taken += 1;
        }
        assert_eq!(taken, READ_BOUND, "an unattested machine holds one read");
        assert!(!held.push(&[]), "not even an empty frame");
        held.pop();
        assert!(held.push(&[7; MAX_FRAME as usize]), "room again");
        held.clear();
        assert!(held.is_empty());
        assert_eq!(held.front(), None);
    }

    #[test]
    fn the_hold_scales_with_the_machine_within_its_bounds() {
        let facts = |memory_bytes| BootFacts {
            arch: tairix_abi::Arch::Aarch64,
            cpu_name: tairix_abi::CpuName::UNKNOWN,
            cpu_count: 4,
            memory_bytes,
        };
        let count = |machine: Option<&BootFacts>| {
            let mut held = Held::for_machine(machine);
            let mut taken = 0;
            while held.push(&[0; MAX_FRAME as usize]) {
                taken += 1;
            }
            taken
        };
        let small = count(Some(&facts(64 << 20)));
        let board = count(Some(&facts(1 << 30)));
        let large = count(Some(&facts(64 << 30)));
        assert_eq!(small, READ_BOUND);
        assert!(board > small && board < 256, "{board}");
        assert_eq!(large, 256);
    }
}
