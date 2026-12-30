use alloc::vec::Vec;

use super::{accesses, most_stored, Access, Holds, Part, Place, MOST_WORDS};
use crate::program::Threads;
use crate::texture::AccessType;

/// `count` words of a value, from `byte` on.
fn words(byte: u32, count: u32) -> Vec<Part> {
    (0..count)
        .map(|word| Part {
            word,
            byte: byte + 4 * word,
            bytes: 4,
        })
        .collect()
}

/// `count` 16-bit scalars of a value, from `byte` on.
fn halves(byte: u32, count: u32) -> Vec<Part> {
    (0..count)
        .map(|word| Part {
            word,
            byte: byte + 2 * word,
            bytes: 2,
        })
        .collect()
}

/// Where each access of `parts` starts and what it moves.
fn made(parts: Vec<Part>, place: Place, most: usize) -> Vec<(u32, AccessType)> {
    let accesses = accesses(parts, place, most).expect("room");
    let told = |access: &Access| (access.byte, access.ty());
    accesses.iter().map(told).collect()
}

#[test]
fn a_place_is_what_every_step_leaves_known_of_it() {
    use AccessType::{Four, Pair, Three, Word};
    let run = |place| made(words(0, 4), place, MOST_WORDS);
    assert_eq!(run(Place::at(0)), [(0, Four)]);
    assert_eq!(run(Place::at(32)), [(0, Four)]);
    assert_eq!(run(Place::at(4)), [(0, Three), (12, Word)]);
    assert_eq!(run(Place::at(24)), [(0, Pair), (8, Pair)]);
    assert_eq!(run(Place::at(0).ahead(12)), [(0, Word), (4, Three)]);
    assert_eq!(run(Place::at(12).ahead(u32::MAX - 11)), [(0, Four)]);
    // Any number of whole blocks on, a byte lies where it did in its own.
    for stride in [0, 16, 48, 1 << 31] {
        assert_eq!(run(Place::at(0).stepped(stride)), [(0, Four)], "{stride}");
    }
    // Of eights, in one half of a block or the other.
    assert_eq!(run(Place::at(16).stepped(24)), [(0, Pair), (8, Pair)]);
    let from_the_middle = [(0, Word), (4, Pair), (12, Word)];
    assert_eq!(run(Place::at(4).stepped(8)), from_the_middle);
    for nowhere in [
        Place::at(0).stepped(20),
        Place::at(0).stepped(2),
        Place::ANYWHERE,
    ] {
        let alone = [(0, Word), (4, Word), (8, Word), (12, Word)];
        assert_eq!(run(nowhere), alone, "{nowhere:?}");
    }
    assert!(Place::at(0).stepped(20).aligns(4));
    assert!(!Place::at(0).stepped(2).aligns(4));
    assert!(!Place::at(2).stepped(4).aligns(4));
    assert!(Place::at(2).stepped(4).aligns(2));
}

#[test]
fn words_are_joined_where_they_follow_one_another() {
    use AccessType::{Half, Pair, Three, Word};
    // A matrix's columns laid across its rows: each word where it lies, whatever
    // word of the value it is.
    let across = [(0, 0), (1, 16), (2, 4), (3, 20)].map(|(word, byte)| Part {
        word,
        byte,
        bytes: 4,
    });
    let joined = accesses(across.to_vec(), Place::at(0), MOST_WORDS).expect("room");
    let holds: Vec<(u32, &[Holds])> = joined.iter().map(|a| (a.byte, &*a.holds)).collect();
    let (first, second) = (
        [Holds::Word(0), Holds::Word(2)],
        [Holds::Word(1), Holds::Word(3)],
    );
    assert_eq!(holds, [(0, &first[..]), (16, &second[..])]);
    // A gap, and a half, part them.
    let mut parts = words(0, 1);
    parts.extend(words(8, 2));
    assert_eq!(made(parts, Place::at(0), 4), [(0, Word), (8, Pair)]);
    let mut parts = halves(0, 1);
    parts.extend(words(4, 3));
    assert_eq!(made(parts, Place::at(0), 4), [(0, Half), (4, Three)]);
    // No access moves more than it may.
    assert_eq!(made(words(0, 4), Place::at(0), 3), [(0, Three), (12, Word)]);
}

#[test]
fn two_halves_are_a_word_where_one_starts_there() {
    use AccessType::{Four, Half, Pair, Word};
    let run = |parts, place| made(parts, place, MOST_WORDS);
    assert_eq!(run(halves(0, 8), Place::at(0)), [(0, Four)]);
    assert_eq!(run(halves(0, 3), Place::at(8)), [(0, Word), (4, Half)]);
    assert_eq!(
        run(halves(2, 4), Place::at(0)),
        [(2, Half), (4, Word), (8, Half)]
    );
    assert_eq!(run(halves(0, 4), Place::at(0).stepped(8)), [(0, Pair)]);
    assert_eq!(
        run(halves(0, 2), Place::at(0).stepped(2)),
        [(0, Half), (2, Half)]
    );
    let joined = accesses(halves(0, 2), Place::at(0), MOST_WORDS).expect("room");
    assert_eq!(*joined[0].holds, [Holds::Halves([0, 1])]);
}

#[test]
fn an_access_says_what_it_moves() {
    for (parts, words, unit) in [
        (words(0, 1), 1, 4),
        (words(0, 3), 3, 4),
        (halves(0, 1), 1, 2),
        (halves(0, 6), 3, 4),
    ] {
        let accesses = accesses(parts, Place::at(0), MOST_WORDS).expect("room");
        let [access] = accesses.as_slice() else {
            panic!("one access");
        };
        let said = (access.words(), access.unit(), access.bytes());
        assert_eq!(said, (words, unit, words * unit));
    }
}

#[test]
fn a_store_writes_no_more_than_a_thread_s_share_of_the_queue() {
    assert_eq!(most_stored(Threads::Two), 4);
    assert_eq!(
        most_stored(Threads::Four),
        3,
        "and the write that issues it"
    );
}
