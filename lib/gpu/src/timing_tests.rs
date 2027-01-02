//! A round goes on until it says something, and no longer; and what it says is the middle
//! frame's and the longest's.

use alloc::string::ToString;

use super::*;
use crate::testing::Manual;

/// A round goes on until it has both frames enough and time enough, and never past the
/// most frames.
#[test]
fn a_round_is_long_enough_and_full_enough_and_no_fuller() {
    let slow = Manual::stepping(ROUND_NS);
    let mut round = Round::new(&slow).expect("room");
    for frame in 0..FEWEST {
        assert!(!round.over(), "over after {frame} frames");
        round.note(1);
    }
    assert!(round.over());

    let brief = Manual::stepping(ROUND_NS / 40);
    let mut round = Round::new(&brief).expect("room");
    let mut frames = 0;
    while !round.over() {
        round.note(1);
        frames += 1;
    }
    assert_eq!(frames, 39, "the round is over with its second");

    let still = Manual::stepping(0);
    let mut round = Round::new(&still).expect("room");
    let mut frames = 0;
    while !round.over() {
        round.note(1);
        frames += 1;
    }
    assert_eq!(frames, MOST);
}

/// The middle frame of a round is told, which one the machine held up does not move, and
/// that one is told beside it.
#[test]
fn the_middle_frame_and_the_longest_are_told() {
    let spread = |middle, longest| Spread { middle, longest };
    assert_eq!(Spread::of(&mut [5, 1, 90, 3, 4]), spread(4, 90));
    assert_eq!(Spread::of(&mut [2, 1]), spread(2, 2));
    assert_eq!(Spread::of(&mut []), spread(0, 0));
}

#[test]
fn a_time_reads_to_the_nearest_tenth() {
    let spread = Spread {
        middle: 9_190_000,
        longest: 1_003_000_000,
    };
    assert_eq!(spread.to_string(), "9.2 (1003.0)");
    for (ns, told) in [
        (0, "0.0"),
        (49_999, "0.0"),
        (50_000, "0.1"),
        (9_949_999, "9.9"),
    ] {
        assert_eq!(Millis(ns).to_string(), told);
    }
    assert_eq!(Millis(9_950_000).to_string(), "10.0");
    assert!(Millis(u64::MAX).to_string().ends_with(".5"), "no further");
}
