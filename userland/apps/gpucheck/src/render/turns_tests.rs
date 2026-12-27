//! What passes in turn leave held to the rules alone, and a turn drawn by the
//! words of another told by the picture.

use super::*;
use crate::render::rules::{crowd_into, found, ground, hold, number};
use crate::tests::expected;

/// The picture of points where each turn's are placed by the words of the turn
/// `by` answers for it and the way they are drawn, nothing yet stored holding
/// nought.
fn placed_by(by: impl Fn(u32, By) -> Option<u32>) -> Vec<[u32; 4]> {
    let mut shown = ground();
    for turn in 0..TURNS {
        for (way, drawn) in (0..).zip(WAYS) {
            let held = |at| by(turn, drawn).map_or(0, |turn| stored(turn, at));
            let from = way * POINTS;
            let numbers: Vec<u32> = match drawn {
                By::Read | By::Fed | By::Named => (from..from + POINTS).map(held).collect(),
                By::Counted => {
                    let first = held(RECORD + 2);
                    (first..first + held(RECORD)).collect()
                }
            };
            for number in numbers {
                let at = number * STEP % WORDS;
                shown[at as usize] = [at, turn, way, 1];
            }
        }
    }
    shown
}

/// What a turn stores in word `at`: the number of one of a picture's pixels, or
/// a record of its points.
const fn stored(turn: u32, at: u32) -> u32 {
    match at.checked_sub(RECORD) {
        None | Some(4..) => (at + turn * LATER) % WORDS,
        Some(0) => POINTS,
        Some(1) => 1,
        // Past what the other ways' points are placed by.
        Some(2) => (COUNTED + turn * LATER) % WORDS,
        Some(3) => 0,
    }
}

#[test]
fn passes_in_turn_leave_what_each_stores_and_draws() {
    let pictures = expected().render.expect("drawn").pictures;
    let words: Vec<u32> = (0..WORDS).map(|at| stored(TURNS - 1, at)).collect();
    let mut spilt = ground();
    crowd_into(&mut spilt, (0..TURNS).flat_map(halves));
    for (name, bytes) in [
        (
            DRAWN,
            bytes_of(placed_by(|turn, _| Some(turn)).as_flattened()),
        ),
        (STORED, bytes_of(&words)),
        (SPILT, bytes_of(spilt.as_flattened())),
    ] {
        hold(found(&pictures, Subject::Named(name)), bytes);
    }
}

/// Every point has a pixel of its own, so any turn's drawn any one way by the
/// words of the turn before it, or of the next, are missed where they belong.
#[test]
fn points_drawn_by_another_turn_s_words_are_told() {
    let right = placed_by(|turn, _| Some(turn));
    let drawn = right.iter().filter(|texel| **texel != UNMEASURED);
    let ways = u32::try_from(WAYS.len()).expect("few");
    assert_eq!(drawn.count(), (TURNS * ways * POINTS) as usize);
    for wrong in 0..TURNS {
        for way in WAYS {
            for other in [wrong.checked_sub(1), Some(wrong + 1)] {
                let left = placed_by(|turn, by| {
                    if (turn, by) == (wrong, way) {
                        other
                    } else {
                        Some(turn)
                    }
                });
                assert!(left != right, "turn {wrong} {way:?} by {other:?}");
            }
        }
    }
}

/// Every turn of the crowded programs leaves some of the picture, so what any of
/// them lost shows.
#[test]
fn every_turn_of_the_crowded_programs_shows() {
    let mut shown = ground();
    crowd_into(&mut shown, (0..TURNS).flat_map(halves));
    for [left, right] in (0..TURNS).map(halves) {
        for half in [left, right] {
            let red = number(half.colour[0]);
            assert!(shown.iter().any(|texel| texel[2] == red), "{red}");
        }
    }
    assert!(!shown.contains(&UNMEASURED));
}
