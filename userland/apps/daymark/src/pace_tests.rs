//! Frames are drawn as often as the display's turns leave time for, or as large where they
//! may be enlarged, and no oftener changed than that changes.

use super::*;

/// Sixty turns a second.
const TURN: u64 = 16_666_666;
const MS: u64 = 1_000_000;

/// A device whose frames cost so much fixed and so much more the larger they are, until
/// `pace` has settled: what it settled on, and how often it changed on the way.
fn settled(pace: &mut Pace, (fixed, whole): (u64, u64), cores: u64) -> (u32, u32, u32) {
    let mut changes = 0;
    for _ in 0..2000 {
        let area = u64::from(pace.eighths * pace.eighths);
        let took = fixed + whole * area / u64::from(WHOLE * WHOLE);
        changes += u32::from(pace.hear(took, cores, TURN));
    }
    (pace.eighths, pace.turns, changes)
}

/// Frames that may be enlarged.
fn enlarged() -> Pace {
    let mut pace = Pace::new();
    pace.upscale(true);
    pace
}

#[test]
fn a_fast_device_draws_every_pixel_at_every_turn() {
    for mut pace in [Pace::new(), enlarged()] {
        let (eighths, turns, _) = settled(&mut pace, (MS, 4 * MS), MS);
        assert_eq!((eighths, turns), (WHOLE, 1));
        assert_eq!(pace.extent((1280, 720)), (1280, 720));
    }
}

/// Unless they may be enlarged, frames are as large as the window however long they take,
/// and come as often as that leaves time for.
#[test]
fn frames_are_as_large_as_the_window_unless_they_may_be_enlarged() {
    for (cost, expected) in [(25, 2), (40, 3), (70, 5), (160, 11), (900, SLOWEST)] {
        let mut pace = Pace::new();
        let (eighths, turns, changes) = settled(&mut pace, (MS, (cost - 1) * MS), MS);
        assert_eq!((eighths, turns, changes), (WHOLE, expected, 1), "{cost} ms");
        assert!(!pace.upscales());
    }
}

/// Asked to enlarge frames, and then not to, each begins as if nothing had been timed.
#[test]
fn what_was_timed_goes_with_how_frames_were_drawn() {
    let mut pace = Pace::new();
    settled(&mut pace, (8 * MS, 50 * MS), MS);
    pace.upscale(true);
    assert!(pace.upscales());
    assert_eq!((pace.extent((1280, 720)), pace.turns()), ((960, 540), 1));
    settled(&mut pace, (8 * MS, 50 * MS), MS);
    pace.upscale(false);
    assert_eq!((pace.extent((1280, 720)), pace.turns()), ((1280, 720), 1));
}

/// The Pi's: a whole frame of a window takes it more than a turn, and a smaller one less.
#[test]
fn a_slower_one_draws_fewer_pixels_at_every_turn() {
    let mut pace = enlarged();
    let (eighths, turns, changes) = settled(&mut pace, (6 * MS, 17 * MS), 10 * MS);
    assert_eq!((eighths, turns), (5, 1));
    assert!(changes <= 2, "{changes} changes before it settled");
    assert_eq!(pace.extent((1280, 720)), (800, 450));
}

/// Before frames are blurred any further they are drawn at every other turn, as clear as
/// that leaves time for.
#[test]
fn a_slower_one_yet_draws_at_every_other_turn() {
    let mut pace = enlarged();
    let (eighths, turns, _) = settled(&mut pace, (8 * MS, 34 * MS), 10 * MS);
    assert_eq!(turns, 2);
    assert!((CLEAR..=WHOLE).contains(&eighths), "{eighths}");
}

#[test]
fn cores_that_fill_a_turn_have_every_other() {
    let mut pace = Pace::new();
    let (eighths, turns, _) = settled(&mut pace, (MS, 4 * MS), 21 * MS);
    assert_eq!((eighths, turns), (WHOLE, 2));
}

#[test]
fn what_nothing_will_do_for_is_drawn_as_small_and_as_seldom_as_it_may_be() {
    let mut pace = enlarged();
    let (eighths, turns, changes) = settled(&mut pace, (300 * MS, 700 * MS), MS);
    assert_eq!((eighths, turns, changes), (LEAST, SMOOTH, 1));
}

/// A frame held up once says nothing of the rest, nor do those begun before a change.
#[test]
fn one_slow_frame_changes_nothing() {
    let mut pace = Pace::new();
    settled(&mut pace, (MS, 4 * MS), MS);
    for frame in 0..400 {
        let took = if frame % 7 == 3 { 90 * MS } else { 5 * MS };
        assert!(!pace.hear(took, MS, TURN), "frame {frame}");
    }
}

/// Whatever a frame costs, what it settles on is settled: it never goes back and forth.
#[test]
fn it_settles_whatever_frames_cost() {
    for fixed in (0..40).step_by(3) {
        for whole in (0..80).step_by(3) {
            for mut pace in [Pace::new(), enlarged()] {
                let cost = (fixed * MS, whole * MS);
                settled(&mut pace, cost, MS);
                let (.., changes) = settled(&mut pace, cost, MS);
                assert_eq!(changes, 0, "{fixed} ms fixed and {whole} ms more");
            }
        }
    }
}

#[test]
fn the_smallest_window_still_has_a_pixel() {
    assert_eq!(Pace::new().extent((1, 1)), (1, 1));
}
