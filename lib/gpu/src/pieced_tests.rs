//! Bytes copied in pieces: what lands and what is refused whatever pieces a copy falls
//! into, and how many turns it takes.

use alloc::vec;
use alloc::vec::Vec;

use super::*;

/// Pieces of a few pages, so a copy is several.
const OF: Pieces = Pieces {
    read: READ,
    written: WRITTEN,
};
const READ: usize = 4 << 10;
const WRITTEN: usize = 64 << 10;

const LEN: usize = 3 * WRITTEN + 100;

fn pattern(len: usize) -> Vec<u8> {
    (1..=251).cycle().take(len).collect()
}

/// Every copy lands where it is asked and nowhere else, however its pieces fall,
/// each piece in a turn of its own.
#[test]
fn a_copy_lands_whole_a_piece_in_each_turn() {
    let pieced = Pieced::new(vec![0; LEN], OF);
    assert_eq!(pieced.len(), LEN);
    let mut turns = 0;
    let mut taken = |copied: Result<(), Error>, pieces| {
        assert_eq!(copied, Ok(()));
        turns += pieces;
        assert_eq!(pieced.held.turns(), turns, "for {pieces} pieces");
    };
    let mut expected = vec![0; LEN];
    for (offset, len) in [
        (0, 0),
        (LEN, 0),
        (7, 1),
        (0, WRITTEN),
        (WRITTEN - 1, WRITTEN + 1),
        (3, LEN - 3),
    ] {
        let bytes = pattern(len);
        taken(pieced.write(offset, &bytes), len.div_ceil(WRITTEN));
        expected[offset..offset + len].copy_from_slice(&bytes);
        let mut held = vec![0; LEN];
        taken(pieced.read(0, &mut held), LEN.div_ceil(READ));
        assert!(held == expected, "{len} at {offset}");
    }
    let mut part = vec![0; READ + 5];
    taken(pieced.read(1234, &mut part), 2);
    assert!(part == expected[1234..1234 + READ + 5], "across a piece");
    taken(pieced.zero(5, WRITTEN + 1), 2);
    expected[5..WRITTEN + 6].fill(0);
    taken(pieced.write_words([(0, 7), (LEN - 4, 0x0102_0304)]), 1);
    expected[..4].copy_from_slice(&7u32.to_le_bytes());
    expected[LEN - 4..].copy_from_slice(&[4, 3, 2, 1]);
    let mut held = vec![0; LEN];
    taken(pieced.read(0, &mut held), LEN.div_ceil(READ));
    assert!(held == expected, "zeroed and patched");
}

/// A copy past the end is refused and nothing of it is copied, but the words
/// before one past it.
#[test]
fn a_copy_past_the_end_is_refused_whole() {
    let pieced = Pieced::new(vec![9u8; LEN], OF);
    let past = Err(Error::OutOfRange);
    for (offset, len) in [(LEN, 1), (1, LEN), (LEN - 1, 2), (usize::MAX, 1)] {
        assert_eq!(pieced.write(offset, &vec![1; len]), past);
        assert_eq!(pieced.zero(offset, len), past);
        let mut out = vec![5; len];
        assert_eq!(pieced.read(offset, &mut out), past);
        assert!(out.iter().all(|&byte| byte == 5));
    }
    assert_eq!(pieced.write_words([(LEN - 3, 0)]), past);
    let mut held = vec![0; LEN];
    pieced.read(0, &mut held).expect("all of it");
    assert!(held.iter().all(|&byte| byte == 9));
    assert_eq!(pieced.write_words([(0, 0), (usize::MAX, 0)]), past);
    let mut word = [1; 5];
    pieced.read(0, &mut word).expect("held");
    assert_eq!(word, [0, 0, 0, 0, 9]);
}

/// A borrower is told where among the bytes it asked for each piece lies, is handed every
/// one of them once, and is heard where it refuses one.
#[test]
fn bytes_are_lent_a_piece_at_a_time_each_told_where_it_lies() {
    let bytes = pattern(LEN);
    let pieced = Pieced::new(bytes.clone(), OF);
    let (at, len) = (READ - 3, 2 * READ + 7);
    let mut seen = Vec::new();
    let mut times = 0;
    let lent = pieced.lend(at, len, |from, piece| {
        assert_eq!(from, seen.len());
        seen.extend_from_slice(piece);
        times += 1;
        Ok(())
    });
    assert_eq!((lent, times), (Ok(()), 3));
    assert_eq!(seen, bytes[at..at + len]);

    let mut written = 0;
    let refused = pieced.lend_mut(0, LEN, |from, piece| {
        if from > 0 {
            return Err(Error::Destroyed);
        }
        piece.fill(0);
        written += piece.len();
        Ok(())
    });
    assert_eq!((refused, written), (Err(Error::Destroyed), WRITTEN));
    let past = pieced.lend(LEN, 1, |_, _| unreachable!("nothing is lent"));
    assert_eq!(past, Err(Error::OutOfRange));
}

/// A short copy is never kept waiting for more than a piece of a long one.
#[test]
fn a_short_copy_has_its_turn_between_two_pieces_of_a_long_one() {
    use core::sync::atomic::{AtomicBool, Ordering};

    let pieced = Pieced::new(vec![0u8; LEN], OF);
    let asked = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut times = 0;
        let mut short = None;
        let long = pieced.lend_mut(0, LEN, |_, _| {
            times += 1;
            if times == 1 {
                short = Some(scope.spawn(|| {
                    asked.store(true, Ordering::Release);
                    pieced.write(0, &[7]).expect("held");
                    pieced.held.turns()
                }));
                // Until it is next in turn: this piece's is the first, and its the second.
                while !asked.load(Ordering::Acquire) || pieced.held.turns() < 2 {
                    std::thread::yield_now();
                }
            }
            Ok(())
        });
        assert_eq!((long, times), (Ok(()), 4));
        let turns = short.expect("asked").join().expect("written");
        assert!(turns < 5, "after {turns} turns, each piece's among them");
    });
}
