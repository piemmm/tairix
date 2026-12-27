//! A carve's bytes copied: what lands and what is refused whatever pieces it is
//! copied in, and how many turns a copy takes.

use alloc::vec;
use alloc::vec::Vec;

use super::*;

const LEN: usize = 3 * WRITTEN_BYTES + 100;

fn pattern(len: usize) -> Vec<u8> {
    (1..=251).cycle().take(len).collect()
}

/// Every copy lands where it is asked and nowhere else, however its pieces fall,
/// each piece in a turn of its own.
#[test]
fn a_copy_lands_whole_a_piece_in_each_turn() {
    let carved = Carved::new(vec![0; LEN]);
    assert_eq!(carved.len(), LEN);
    let mut turns = 0;
    let mut taken = |copied: Result<(), DriverError>, pieces| {
        assert_eq!(copied, Ok(()));
        turns += pieces;
        assert_eq!(carved.held.turns(), turns, "for {pieces} pieces");
    };
    let mut expected = vec![0; LEN];
    for (offset, len) in [
        (0, 0),
        (LEN, 0),
        (7, 1),
        (0, WRITTEN_BYTES),
        (WRITTEN_BYTES - 1, WRITTEN_BYTES + 1),
        (3, LEN - 3),
    ] {
        let bytes = pattern(len);
        taken(carved.write(offset, &bytes), len.div_ceil(WRITTEN_BYTES));
        expected[offset..offset + len].copy_from_slice(&bytes);
        let mut held = vec![0; LEN];
        taken(carved.read(0, &mut held), LEN.div_ceil(READ_BYTES));
        assert!(held == expected, "{len} at {offset}");
    }
    let mut part = vec![0; READ_BYTES + 5];
    taken(carved.read(1234, &mut part), 2);
    assert!(
        part == expected[1234..1234 + READ_BYTES + 5],
        "across a piece"
    );
    taken(carved.zero(5, WRITTEN_BYTES + 1), 2);
    expected[5..WRITTEN_BYTES + 6].fill(0);
    taken(carved.write_words([(0, 7), (LEN - 4, 0x0102_0304)]), 1);
    expected[..4].copy_from_slice(&7u32.to_le_bytes());
    expected[LEN - 4..].copy_from_slice(&[4, 3, 2, 1]);
    let mut held = vec![0; LEN];
    taken(carved.read(0, &mut held), LEN.div_ceil(READ_BYTES));
    assert!(held == expected, "zeroed and patched");
}

/// A copy past the end is refused and nothing of it is copied, but the words
/// before one past it.
#[test]
fn a_copy_past_the_end_is_refused_whole() {
    let carved = Carved::new(vec![9u8; LEN]);
    let past = Err(DriverError::OutOfRange);
    for (offset, len) in [(LEN, 1), (1, LEN), (LEN - 1, 2), (usize::MAX, 1)] {
        assert_eq!(carved.write(offset, &vec![1; len]), past);
        assert_eq!(carved.zero(offset, len), past);
        let mut out = vec![5; len];
        assert_eq!(carved.read(offset, &mut out), past);
        assert!(out.iter().all(|&byte| byte == 5));
    }
    assert_eq!(carved.write_words([(LEN - 3, 0)]), past);
    let mut held = vec![0; LEN];
    carved.read(0, &mut held).expect("all of it");
    assert!(held.iter().all(|&byte| byte == 9));
    assert_eq!(carved.write_words([(0, 0), (usize::MAX, 0)]), past);
    let mut word = [1; 5];
    carved.read(0, &mut word).expect("held");
    assert_eq!(word, [0, 0, 0, 0, 9]);
}
