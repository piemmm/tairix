use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::testing::{software, Granted, Loopback, CACHE_LINE};
use tairix_parallel::Serial;

use super::*;

/// The machine each GPU here is of.
const MACHINE: u64 = 1 << 26;

/// The process the tests check as, and the region its requests cross in.
const CHECKER: u8 = 1;
const CHANNEL: usize = 1 << 20;

/// What a GPU that maps its clients' memory is found to write, `out_of_reach` or
/// not, into memory that `forgets` to settle or does not.
fn found(out_of_reach: bool, forgets: bool) -> InPlace {
    let gpu = Loopback::mapping_clients(MACHINE).expect("served");
    if out_of_reach {
        gpu.put_out_of_reach();
    }
    let device = gpu.connect(CHECKER, CHANNEL).expect("connected");
    let region = |len| {
        let granted = Granted::new(&gpu, CHECKER, len);
        Some(if forgets {
            granted.never_settled()
        } else {
            granted
        })
    };
    in_place(&device, region).expect("nothing refused")
}

#[test]
fn a_gpu_writing_this_program_s_memory_is_held_to_every_byte_of_it() {
    assert_eq!(found(false, false), InPlace::Right);
    assert_eq!(found(true, false), InPlace::Unmapped);
    let InPlace::Wrong { at, reads, held } = found(false, true) else {
        panic!("what the caches held before passed for what was written");
    };
    // The first byte of the first picture is nought, as it was before.
    assert_eq!((at, reads, held), (1, 0, picture(0)[1]));
}

/// This program's memory on a machine whose caches hold two stripes, and whose
/// settling leaves what they hold of `forgets` there.
struct SmallCaches<'g> {
    gpu: &'g Loopback,
    grant: u64,
    read: Vec<u8>,
    forgets: Range<usize>,
    /// The lines they hold, and in what order they were read.
    holds: Vec<bool>,
    lines: VecDeque<usize>,
}

impl<'g> SmallCaches<'g> {
    fn new(gpu: &'g Loopback, len: usize, forgets: Range<usize>) -> Self {
        Self {
            gpu,
            grant: gpu.grant(CHECKER, len),
            read: vec![0; len],
            forgets,
            holds: vec![false; len.div_ceil(CACHE_LINE)],
            lines: VecDeque::new(),
        }
    }
}

impl Attachable for SmallCaches<'_> {
    fn bytes(&self) -> &[u8] {
        &self.read
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.read
    }

    fn region(&self) -> Option<u64> {
        Some(self.grant)
    }

    // What is settled is read next.
    fn sync(&mut self, at: usize, len: usize) -> Result<(), Error> {
        for line in at / CACHE_LINE..(at + len).div_ceil(CACHE_LINE) {
            let from = line * CACHE_LINE;
            if self.holds[line] && self.forgets.contains(&from) {
                continue;
            }
            let end = self.read.len().min(from + CACHE_LINE);
            let read = &mut self.read[from..end];
            self.gpu.settle_region(self.grant, from, read.len())?;
            self.gpu.read_region(self.grant, from, read);
            if !core::mem::replace(&mut self.holds[line], true) {
                self.lines.push_back(line);
            }
            if self.lines.len() * CACHE_LINE > 2 * STRIPE {
                let oldest = self.lines.pop_front().expect("some are held");
                self.holds[oldest] = false;
            }
        }
        Ok(())
    }
}

/// Lines left in caches too small to keep what was read of the memory before are
/// found all the same: each picture's stripe is read just before it is written,
/// and first after.
#[test]
fn a_line_small_caches_keep_from_before_is_found() {
    let gpu = Loopback::mapping_clients(MACHINE).expect("served");
    let device = gpu.connect(CHECKER, CHANNEL).expect("connected");
    let found = |forgets: Range<usize>| {
        let region = |len| Some(SmallCaches::new(&gpu, len, forgets));
        in_place(&device, region).expect("nothing refused")
    };
    assert_eq!(found(0..0), InPlace::Right);
    let second = FRAME..2 * FRAME;
    let InPlace::Wrong { at, reads, held } = found(second.clone()) else {
        panic!("what the caches held before passed for what was written");
    };
    assert!(second.contains(&at) && at < FRAME + STRIPE, "{at}");
    assert_eq!((reads, held), (0, picture(2)[at - FRAME]));
}

/// A GPU stating no such memory is held to none, and none is made for it.
#[test]
fn a_gpu_that_states_none_is_asked_for_nothing() {
    let device = software(MACHINE, Arc::new(Serial), None).expect("a device");
    let never = |_: usize| -> Option<Vec<u8>> { panic!("no memory is asked for") };
    assert_eq!(in_place(&device, never), Ok(InPlace::Unstated));
}

#[test]
fn memory_that_cannot_be_had_is_a_refusal_of_the_step() {
    let gpu = Loopback::mapping_clients(MACHINE).expect("served");
    let device = gpu.connect(CHECKER, CHANNEL).expect("connected");
    let refused = in_place(&device, |_| None::<Granted>).expect_err("no memory");
    assert_eq!((refused.step, refused.why), (STEP, Error::OutOfMemory));
}

/// Memory a client lends is none the GPU makes, so the transfers never ask for
/// any of it as memory the GPU keeps to itself.
#[test]
fn a_gpu_that_states_it_is_still_held_to_its_transfers() {
    let gpu = Loopback::mapping_clients(MACHINE).expect("served");
    let device = gpu.connect(CHECKER, CHANNEL).expect("connected");
    let near = near(&device).expect("memory the CPU reads");
    let ran = crate::transfers(&device, (near, 0)).expect("nothing refused");
    let reference = software(MACHINE, Arc::new(Serial), None).expect("a device");
    let expected = crate::transfers(&reference, (near, 0)).expect("nothing refused");
    assert_eq!(ran, expected);
}

/// Each round's picture tells at every texel from the last one's in its frame,
/// so a stale line is never taken for what was written.
#[test]
fn a_picture_left_from_the_round_before_is_told_apart() {
    for round in 1..ROUNDS {
        let pictures = [picture(round - 1), picture(round)];
        let words = pictures.each_ref().map(|bytes| bytes.as_chunks::<4>().0);
        let alike = words[0].iter().zip(words[1]).filter(|(a, b)| a == b);
        assert_eq!(alike.count(), 0, "{round}");
    }
    let whole = (0..ROUNDS).filter(|&round| part(round).0 == (0, HEIGHT));
    assert_eq!(whole.count(), FRAMES, "every frame written whole first");
    let shortest = (0..ROUNDS)
        .map(|round| part(round).0)
        .min_by_key(|rows| rows.1 - rows.0);
    let (top, bottom) = shortest.expect("rounds");
    assert!(
        STRIPE <= (bottom - top) as usize * STRIDE,
        "all of it written"
    );
}
