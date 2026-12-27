//! What holds of a context's pools whatever its frames, its program and the
//! machine do: no two frames in hand share a block, everything held is paid for
//! and nothing else is, no more is assured than a frame has taken and no less than
//! one in hand counts on, nothing goes while a frame is in hand, and none alone is
//! refused what there is memory for.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use tairix_fuzzseed::Prng;
use tairix_gpu::Allocation;

use super::super::tests::{needs, Fixture};
use super::super::Needs;
use super::*;
use crate::frame::CHUNK_BYTES;
use crate::gpu_model::{Knobs, Model};

/// A frame in hand: its number, the blocks it lies in by where the GPU reaches
/// them, and the bytes its binner has been given.
struct InHand {
    number: u64,
    blocks: Vec<u32>,
    given: u32,
}

/// What a context keeps, and all that has been done with it.
struct Bench {
    fixture: Fixture,
    in_hand: VecDeque<InHand>,
    /// The number the last frame took.
    number: u64,
    /// What the context is charged beside what is assured and allocated, and may
    /// be in all.
    besides: u64,
    limit: u64,
    /// The most of each pool one frame has held.
    most: [u64; 3],
}

impl Bench {
    /// A context whose limit leaves it `room` bytes.
    fn new(room: u64) -> Self {
        let fixture = Fixture::with_room(room);
        let besides = fixture.used();
        Self {
            fixture,
            in_hand: VecDeque::new(),
            number: 0,
            besides,
            limit: besides + room,
            most: [0; 3],
        }
    }

    fn oldest(&self) -> Option<u64> {
        self.in_hand.front().map(|frame| frame.number)
    }

    /// `of` each pool.
    fn each<T>(&self, of: impl Fn(&Pool<Model>) -> T) -> [T; 3] {
        let kept = self.fixture.kept();
        let read = kept.read.lock();
        [&read.parts, &read.lists, &*kept.tiles.lock()].map(of)
    }

    /// The bytes the machine still has for carves.
    fn left(&self) -> u64 {
        let model = &self.fixture.rig.model;
        let most = model.knobs().most_carved;
        most.map_or(u64::MAX, |most| {
            most.saturating_sub(model.carved_bytes()) as u64
        })
    }

    /// Note what frame `number` holds.
    fn note(&mut self, number: u64) {
        let held = self.each(|pool| pool.taken(number, Block::bytes));
        for (most, held) in self.most.iter_mut().zip(held) {
            *most = held.max(*most);
        }
    }

    /// The last frame placed, and what each pool assures.
    fn assured(&self) -> (u64, [u64; 3]) {
        (self.number, self.each(Pool::assured))
    }

    /// That as much is assured as was before of what one frame in hand then, `last`
    /// or one before it, counts on: `of` each block its lists or its binner took. What
    /// else it reads is its job's needs to say, and this job has none.
    fn keeps(
        &self,
        (last, before): (u64, [u64; 3]),
        of: fn(&Block<<Model as Platform>::Carve>) -> u64,
    ) {
        let now = self.each(|pool| {
            let frames = self.in_hand.iter().filter(|frame| frame.number <= last);
            let taken = frames.map(|frame| pool.taken(frame.number, of));
            (pool.assured(), taken.max().unwrap_or(0))
        });
        for ((assured, counted), before) in now.into_iter().zip(before).skip(1) {
            let kept = assured >= before.min(counted);
            assert!(kept, "{assured} of {before}, {counted} taken");
        }
    }

    /// Have what can make way for memory refused, as the engine does: all that a
    /// binner in hand has been given stays assured it.
    fn make_way(&self) {
        let before = self.assured();
        self.fixture.make_way(self.oldest());
        self.keeps(before, Block::bytes);
    }

    /// What the context is charged but for what it is assured.
    fn bare(&self) -> u64 {
        let assured: u64 = self.each(Pool::assured).iter().sum();
        self.fixture.used() - assured
    }

    /// Place the next frame, of `needs` and an index list of `listed` bytes,
    /// answering whether it was: it is where none is in hand, and both the limit
    /// and the machine have what it needs, everything kept for others gone.
    fn place(&mut self, (needs, listed): (Needs, u64)) -> bool {
        self.number += 1;
        let alone = self.in_hand.is_empty();
        let own: u64 = self.each(Pool::held).iter().sum();
        let left = self.left().saturating_add(own);
        // The first two are taken as large as they want.
        let Needs { read, tile } = needs.in_blocks().rounded();
        let least = read + tile + listed;
        let bare = self.bare();
        let oldest = self.oldest().unwrap_or(self.number);
        let what = (needs, listed);
        let mut placed = self.fixture.place_listing(self.number, oldest, what);
        if placed.is_err() && alone {
            self.make_way();
            placed = self.fixture.place_listing(self.number, oldest, what);
        }
        let Ok((reads, tiles, list)) = placed else {
            let short = bare + least > self.limit || least > left;
            assert!(!alone || short, "{what:?}");
            // What it took before it was refused more.
            for (most, took) in self.most.iter_mut().zip([read, 0, tile]) {
                *most = took.max(*most);
            }
            return false;
        };
        self.in_hand.push_back(InHand {
            number: self.number,
            blocks: [reads, tiles].into_iter().chain(list).collect(),
            given: u32::try_from(needs.tile).expect("small"),
        });
        self.note(self.number);
        true
    }

    /// Have the binner of frame `at` in hand ask for more, answering whether it
    /// was given any: it is where that frame is alone in hand and both the limit
    /// and the machine have room beside what it has.
    fn ask(&mut self, at: usize) -> bool {
        let left = self.left();
        let bare = self.bare();
        let oldest = self.oldest().expect("in hand");
        let alone = self.in_hand.len() == 1;
        let InHand { number, given, .. } = self.in_hand[at];
        let kept = self.fixture.kept();
        let own = |pool: &Pool<Model>| pool.taken(number, Block::bytes);
        let whole = own(&kept.tiles.lock()) + own(&kept.read.lock().lists) + 2 * PAGE;
        let to = self.fixture.taker(number, oldest);
        let mut more = kept.more(&to, given);
        if more.is_none() && alone {
            self.make_way();
            more = kept.more(&to, given);
        }
        let Some((address, bytes)) = more else {
            assert!(!alone || left < 2 * PAGE || bare + whole > self.limit);
            return false;
        };
        assert!(bytes >= CHUNK_BYTES);
        let frame = &mut self.in_hand[at];
        frame.blocks.push(address);
        frame.given += bytes;
        self.note(number);
        true
    }

    /// Each pool's assured and held bytes, what it can do without paid for and no
    /// more.
    fn pools(&self) -> [(u64, u64); 3] {
        self.each(|pool| {
            let (held, assured) = (pool.held(), pool.assured());
            let spare = held.saturating_sub(assured);
            assert_eq!(pool.spare.bytes(), spare, "{held} held, {assured} assured");
            (assured, held)
        })
    }

    /// What holds whatever has been done, `allocated` bytes the program's own.
    fn holds(&self, allocated: u64) {
        let mut blocks: Vec<u32> = Vec::new();
        for frame in &self.in_hand {
            blocks.extend(&frame.blocks);
        }
        let taken = blocks.len();
        blocks.sort_unstable();
        blocks.dedup();
        assert_eq!(blocks.len(), taken, "a block of two frames in hand");
        let pools = self.pools();
        let most = pools.iter().zip(self.most);
        for (&(assured, _), most) in most {
            assert!(assured <= most, "{assured} assured, {most} taken");
        }
        let assured: u64 = pools.iter().map(|(assured, _)| assured).sum();
        let used = self.fixture.used();
        assert_eq!(used, self.besides + assured + allocated, "charged");
        let submissions = self.fixture.kept().assured.get();
        assert_eq!(
            (submissions.read, submissions.tile),
            (pools[0].0, pools[2].0)
        );
    }
}

/// What a frame holds is assured it, not what it asked for: one lying in a larger
/// block than it asked for is given more wherever the limit has room for that,
/// whatever its context keeps besides that it can do without.
#[test]
fn a_frame_in_a_larger_block_than_it_asked_for_is_given_more_all_the_same() {
    let fixture = Fixture::with_room(14 * PAGE);
    let same = |pages: u64| Ask::charged(pages * PAGE);
    let mut other = Pool::new(DmaAccess::Read, true);
    other.take(&fixture.taker(1, 1), same(4)).expect("assured");
    other.take(&fixture.taker(2, 1), same(4)).expect("spare");
    let mut tiles = Pool::new(DmaAccess::ReadWrite, true);
    let whole = tiles.take(&fixture.taker(3, 3), same(8));
    let frame = fixture.taker(4, 4);
    assert_eq!(tiles.take(&frame, same(2)), whole, "the only one there is");
    assert!(tiles.take(&frame, same(2)).is_some(), "the last two pages");
    assert_eq!(tiles.take(&frame, same(2)), None, "and none past the limit");
    drop((other, tiles));
    fixture.finish();
}

/// Frames of every size placed, binned, rendered and taken back, their context's
/// program taking and freeing memory of its own and the machine now and then
/// having little or none, or saying so.
#[test]
fn a_context_s_pools_hold_together_whatever_is_asked_of_them() {
    const STEPS: usize = 4000;
    let seed = tairix_fuzzseed::start(
        "a_context_s_pools_hold_together_whatever_is_asked_of_them",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    );
    let mut rng = Prng::new(seed);
    let mut bench = Bench::new(384 * PAGE);
    let mut own: Vec<(Allocation, u64)> = Vec::new();
    let mut reached = [0; 9];
    for step in 0..STEPS {
        let busy = !bench.in_hand.is_empty();
        let before = bench.assured();
        let carves = bench.fixture.carves() - own.len();
        let model = &bench.fixture.rig.model;
        let bare = !busy && rng.below(24) == 0;
        if bare {
            bench.fixture.kept().clear();
        }
        let little = bare || rng.below(12) == 0;
        let spare = rng.below(24) * PAGE_SIZE;
        model.set(Knobs {
            most_carved: little.then(|| model.carved_bytes() + spare),
            scarce: rng.below(16) == 0,
            ..Knobs::default()
        });
        if !busy && rng.below(2) == 0 {
            // As the engine does with nothing in hand.
            let kept = bench.fixture.kept();
            reached[7] += usize::from(kept.refused.load(Ordering::Relaxed));
            kept.ease(model.scarce());
        }
        match rng.below(10) {
            0..=3 if bench.in_hand.len() < 8 => {
                let mut bytes = || {
                    let most = 1 << rng.below(6);
                    (1 + rng.below(most)) as u64 * PAGE
                };
                // A frame's tiles take more than the least a binner is given.
                let needs = needs(bytes() - 512, bytes() + 2 * PAGE);
                let listed = if rng.below(3) == 0 {
                    (1 + rng.below(24)) as u64 * PAGE
                } else {
                    0
                };
                let placed = bench.place((needs, listed));
                reached[usize::from(placed)] += 1;
                reached[8] += usize::from(!busy && !placed);
            }
            4 | 5 if busy => {
                let at = rng.below(bench.in_hand.len());
                reached[2] += usize::from(bench.ask(at));
            }
            6 | 7 if busy => {
                bench.in_hand.pop_front();
            }
            8 if busy => {
                let last = bench.in_hand.pop_back().expect("in hand");
                bench.fixture.kept().leave(last.number);
                reached[3] += 1;
            }
            8 if rng.below(4) == 0 => {
                bench.fixture.kept().ease(true);
                let resting = |&(assured, held): &(u64, u64)| held <= assured;
                assert!(bench.pools().iter().all(resting), "{step}");
                reached[4] += 1;
            }
            8 => {
                bench.fixture.kept().ease(false);
            }
            _ if own.len() > 3 || (!own.is_empty() && rng.below(2) == 0) => {
                drop(own.swap_remove(rng.below(own.len())));
                bench.fixture.rig.step();
            }
            _ => {
                let used = bench.fixture.used();
                let bytes = (1 + rng.below(96)) as u64 * PAGE;
                if let Some(memory) = bench.fixture.allocated(bytes) {
                    own.push((memory, bench.fixture.used() - used));
                    reached[5] += 1;
                }
            }
        }
        bench.holds(own.iter().map(|&(_, bytes)| bytes).sum());
        bench.keeps(before, |block| block.asked);
        if busy {
            let held = bench.fixture.carves() - own.len();
            assert!(held >= carves, "{step}: let go with frames in hand");
        }
        reached[6] += usize::from(bench.in_hand.len() > 1);
    }
    assert!(reached.iter().all(|&times| times > 0), "{reached:?}");
    assert_eq!(bench.fixture.rig.model.breaches(), []);
    bench.fixture.kept().clear();
    drop(own);
    bench.fixture.finish();
}
