use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt::Debug;

use tairix_fuzzseed::Prng;

use super::*;
use crate::regalloc::Loc;

/// A word of a class, the places the multi-word tests move between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spot(u32, u32);

impl Place for Spot {
    fn class(self) -> u32 {
        self.0
    }

    fn word(self) -> u32 {
        self.1
    }
}

/// Every word from `place` for `words` words, as a class and word.
fn words_of<P: Place>(place: P, words: u32) -> impl Iterator<Item = (u32, u32)> {
    (0..words).map(move |k| (place.class(), place.word() + k))
}

/// `moves` sequenced through `temp`, then made one at a time, leave every
/// destination holding what its source held before, and every other word
/// but the temporary's as it was, at most one save a cycle, no single move
/// reading where it writes.
fn check<P: Place + Debug>(moves: &[Move<P>], temp: P) {
    let mut before = BTreeMap::new();
    for (n, m) in (1u32..).zip(moves) {
        for (k, word) in (0..).zip(words_of(m.from, m.words).chain(words_of(m.to, m.words))) {
            before.entry(word).or_insert(n * 1000 + k);
        }
    }
    let longest = moves.iter().map(|m| m.words).max().unwrap_or(0);
    for word in words_of(temp, longest) {
        before.insert(word, 7777);
    }
    let steps = sequence(moves, temp).unwrap_or_else(|e| panic!("{e:?} for {moves:?}"));
    let mut after = before.clone();
    for step in &steps {
        assert!(
            !meets(step.from, step.words, step.to, step.words),
            "{step:?} reads where it writes"
        );
        let read: Vec<u32> = words_of(step.from, step.words)
            .map(|word| after[&word])
            .collect();
        for (word, value) in words_of(step.to, step.words).zip(read) {
            after.insert(word, value);
        }
    }
    for m in moves {
        for (to, from) in words_of(m.to, m.words).zip(words_of(m.from, m.words)) {
            assert_eq!(after[&to], before[&from], "{moves:?} as {steps:?}");
        }
    }
    let written = |word: (u32, u32)| {
        words_of(temp, longest).any(|t| t == word)
            || moves
                .iter()
                .any(|m| words_of(m.to, m.words).any(|t| t == word))
    };
    for (&word, &value) in &before {
        if !written(word) {
            assert_eq!(after[&word], value, "{word:?} untouched by {moves:?}");
        }
    }
    let made = moves
        .iter()
        .filter(|m| m.words > 0 && m.from != m.to)
        .count();
    assert!(
        steps.len() - made <= made / 2,
        "one save a cycle at most: {steps:?}"
    );
}

const TEMP: Loc = Loc::Reg(99);

const fn mv(from: Loc, to: Loc) -> Move<Loc> {
    Move { from, to, words: 1 }
}

const fn run(from: Spot, to: Spot, words: u32) -> Move<Spot> {
    Move { from, to, words }
}

#[test]
fn cycles_chains_and_fans_are_kept() {
    use Loc::{Reg as R, Slot as S};
    check(&[mv(R(1), R(2)), mv(R(2), R(1))], TEMP);
    check(&[mv(R(1), R(2)), mv(R(2), R(3)), mv(R(3), R(1))], TEMP);
    check(&[mv(R(1), S(0)), mv(S(0), R(1)), mv(R(2), R(3))], TEMP);
    check(&[mv(R(1), R(1)), mv(R(2), R(3))], TEMP);
    check(&[mv(R(1), R(2)), mv(R(1), R(3)), mv(R(2), R(4))], TEMP);
    check(
        &[
            mv(R(1), R(2)),
            mv(R(2), R(1)),
            mv(R(3), R(4)),
            mv(R(4), R(3)),
        ],
        TEMP,
    );
    check(&[], TEMP);
}

#[test]
fn every_permutation_of_four_places_is_kept() {
    let places = [Loc::Reg(1), Loc::Reg(2), Loc::Slot(0), Loc::Slot(1)];
    let mut order = [0usize, 1, 2, 3];
    // Every permutation, by Heap's algorithm.
    let mut c = [0usize; 4];
    let mut all = Vec::from([order]);
    let mut i = 1;
    while i < 4 {
        if c[i] < i {
            if i % 2 == 0 {
                order.swap(0, i);
            } else {
                order.swap(c[i], i);
            }
            all.push(order);
            c[i] += 1;
            i = 1;
        } else {
            c[i] = 0;
            i += 1;
        }
    }
    assert_eq!(all.len(), 24);
    for perm in all {
        let moves: Vec<Move<Loc>> = (0..4).map(|n| mv(places[n], places[perm[n]])).collect();
        check(&moves, TEMP);
    }
}

#[test]
fn a_part_read_where_it_lies_is_read_before_its_whole_is_written() {
    let whole = Spot(0, 10);
    let temp = Spot(0, 100);
    // The part goes out of the whole before the whole is written, whichever
    // order the moves come in.
    let part_out = run(Spot(0, 11), Spot(0, 0), 2);
    let whole_in = run(Spot(0, 20), whole, 4);
    check(&[part_out, whole_in], temp);
    check(&[whole_in, part_out], temp);
    let steps = sequence(&[whole_in, part_out], temp).expect("sequenced");
    assert_eq!(steps, [part_out, whole_in], "no save where nothing cycles");
    // A chain of parts, each read out of the next one's destination.
    check(
        &[
            run(Spot(1, 11), Spot(1, 0), 1),
            run(Spot(1, 21), Spot(1, 10), 2),
            run(Spot(1, 30), Spot(1, 20), 3),
        ],
        temp,
    );
}

#[test]
fn a_cycle_of_values_several_words_wide_is_broken_through_as_many() {
    let temp = Spot(2, 0);
    let a = Spot(0, 0);
    let b = Spot(1, 8);
    let swap = [run(a, b, 3), run(b, a, 3)];
    check(&swap, temp);
    let steps = sequence(&swap, temp).expect("sequenced");
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().any(|step| step.to == temp && step.words == 3));
    // Two cycles and a part read out of one of them.
    check(
        &[
            run(a, b, 3),
            run(b, a, 3),
            run(Spot(0, 4), Spot(0, 6), 2),
            run(Spot(0, 6), Spot(0, 4), 2),
            run(Spot(1, 9), Spot(3, 0), 1),
        ],
        temp,
    );
}

#[test]
fn moves_of_no_words_or_onto_themselves_are_dropped() {
    let temp = Spot(9, 0);
    let steps = sequence(
        &[
            run(Spot(0, 0), Spot(0, 0), 4),
            run(Spot(0, 4), Spot(0, 8), 0),
            run(Spot(0, 12), Spot(0, 13), 1),
        ],
        temp,
    )
    .expect("sequenced");
    assert_eq!(steps, [run(Spot(0, 12), Spot(0, 13), 1)]);
}

#[test]
fn moves_breaking_the_rules_are_refused() {
    let temp = Spot(9, 0);
    let refused = |moves: &[Move<Spot>], why: &str| {
        assert_eq!(
            sequence(moves, temp),
            Err(Refusal::Overlap),
            "{why}: {moves:?}"
        );
    };
    refused(
        &[
            run(Spot(1, 0), Spot(0, 0), 4),
            run(Spot(1, 8), Spot(0, 3), 2),
        ],
        "destinations meeting",
    );
    refused(
        &[
            run(Spot(1, 0), Spot(0, 0), 4),
            run(Spot(1, 8), Spot(0, 0), 1),
        ],
        "destinations starting together",
    );
    refused(
        &[
            run(Spot(0, 2), Spot(1, 0), 4),
            run(Spot(1, 8), Spot(0, 0), 4),
        ],
        "a source crossing a destination's end",
    );
    refused(
        &[
            run(Spot(0, 0), Spot(1, 0), 4),
            run(Spot(1, 8), Spot(0, 2), 4),
        ],
        "a source crossing a destination's start",
    );
    refused(
        &[
            run(Spot(0, 1), Spot(1, 0), 2),
            run(Spot(1, 8), Spot(0, 0), 2),
            run(Spot(1, 9), Spot(0, 2), 2),
        ],
        "a source spanning two destinations",
    );
    refused(
        &[run(Spot(0, 1), Spot(0, 0), 4)],
        "a source over its destination's end",
    );
    refused(
        &[run(Spot(0, 0), Spot(0, 1), 2)],
        "a source over its destination's start",
    );
    refused(&[run(temp, Spot(0, 0), 1)], "a source at the temporary");
    refused(
        &[run(Spot(0, 0), Spot(9, 2), 4)],
        "a destination the temporary reaches",
    );
    assert!(
        sequence(&[run(Spot(0, 0), Spot(9, 4), 4)], temp).is_ok(),
        "a destination just past the temporary's words"
    );
}

/// A draw below `n`.
fn below(rng: &mut Prng, n: u32) -> u32 {
    u32::try_from(rng.below(n as usize)).expect("below a u32")
}

/// `count` moves at random: destinations of up to four words apart in two
/// classes, each source a run of another's destination or of words none
/// holds.
fn random_moves(rng: &mut Prng, count: usize) -> Vec<Move<Spot>> {
    let mut destinations: Vec<(Spot, u32)> = Vec::new();
    let mut next = [0u32; 2];
    for _ in 0..count {
        let class = below(rng, 2);
        let words = 1 + below(rng, 4);
        let at = &mut next[class as usize];
        *at += below(rng, 3);
        destinations.push((Spot(class, *at), words));
        *at += words;
    }
    destinations
        .iter()
        .map(|&(to, words)| {
            let &(holder, held) = rng.pick(&destinations);
            let from = if below(rng, 3) == 0 || holder == to || held < words {
                Spot(2, below(rng, 64))
            } else {
                Spot(holder.0, holder.1 + below(rng, held - words + 1))
            };
            run(from, to, words)
        })
        .collect()
}

#[test]
fn random_parallel_moves_are_kept() {
    for seed in 0..400 {
        let mut rng = Prng::new(seed);
        let count = 1 + rng.below(12);
        let mut moves = random_moves(&mut rng, count);
        // Shuffled, so no order the moves were drawn in is relied upon.
        for i in (1..moves.len()).rev() {
            moves.swap(i, rng.below(i + 1));
        }
        check(&moves, Spot(4, 0));
    }
}

#[test]
fn a_long_cycle_and_the_chains_off_it_are_sequenced_in_n_log_n() {
    const N: u32 = 1 << 16;
    let mut moves: Vec<Move<Spot>> = (0..N)
        .map(|n| run(Spot(0, (n + 1) % N), Spot(0, n), 1))
        .collect();
    moves.extend((0..N).map(|n| run(Spot(0, n), Spot(1, n), 1)));
    let steps = sequence(&moves, Spot(2, 0)).expect("sequenced");
    assert_eq!(steps.len(), moves.len() + 1, "one save for the one cycle");
    check(&moves[..64], Spot(2, 0));
    let mut held: Vec<u32> = (0..2 * N).collect();
    let at = |spot: Spot| (spot.0 * N + spot.1) as usize;
    let mut temp = 0;
    for step in &steps {
        let value = if step.from == Spot(2, 0) {
            temp
        } else {
            held[at(step.from)]
        };
        if step.to == Spot(2, 0) {
            temp = value;
        } else {
            held[at(step.to)] = value;
        }
    }
    for n in 0..N {
        assert_eq!(held[n as usize], (n + 1) % N, "word {n}");
        assert_eq!(held[at(Spot(1, n))], n, "word {n} of the chains");
    }
}
