//! Time passes only while the journey goes on and is looked at, and a look aside is a turn
//! of the head, not of the journey.

use super::*;
use crate::journey::LENGTH;

const SECOND: u64 = NANOS_PER_SEC_U64;
const WINDOW: (u32, u32) = (1000, 500);
/// A frame at every third turn of a display.
const BEAT: u64 = SECOND / 20;
const PRESSED: PointerAction = PointerAction::Pressed(PointerButtonCode::Primary);
const RELEASED: PointerAction = PointerAction::Released(PointerButtonCode::Primary);

/// A watch `after` frames a sixtieth apart.
fn run(watch: &mut Watch, from: u64, frames: u64) -> u64 {
    for frame in 0..=frames {
        watch.go_on(from + frame * SECOND / 60);
    }
    from + frames * SECOND / 60
}

fn near(one: f64, other: f64) -> bool {
    (one - other).abs() < 1e-6
}

#[test]
fn a_second_gone_by_is_a_second_along() {
    let mut watch = Watch::new(3.0, false);
    run(&mut watch, 900 * SECOND, 60);
    assert!(near(watch.at(), 4.0), "{}", watch.at());
}

#[test]
fn held_it_stays_and_goes_on_from_there() {
    let mut watch = Watch::new(3.0, true);
    let now = run(&mut watch, 0, 120);
    assert!(near(watch.at(), 3.0));
    watch.hold(false);
    run(&mut watch, now, 30);
    assert!(near(watch.at(), 3.5), "{}", watch.at());
}

#[test]
fn a_stall_or_a_while_away_is_not_leapt_over() {
    let mut watch = Watch::new(0.0, false);
    watch.go_on(SECOND);
    watch.go_on(60 * SECOND);
    assert!(near(watch.at(), MOST_AT_ONCE), "{}", watch.at());
    watch.away();
    watch.go_on(61 * SECOND);
    assert!(near(watch.at(), MOST_AT_ONCE), "{}", watch.at());
}

#[test]
fn either_end_comes_round_to_the_other() {
    let mut watch = Watch::new(2.0, false);
    watch.skip(-5.0);
    assert!(near(watch.at(), LENGTH - 3.0), "{}", watch.at());
    watch.skip(5.0);
    assert!(near(watch.at(), 2.0), "{}", watch.at());
    watch.skip(LENGTH - 2.0);
    assert!(near(watch.at(), 0.0), "{}", watch.at());
    watch.skip(7.0);
    watch.restart();
    assert!(near(watch.at(), 0.0));
}

/// Dragged to the left the picture goes with it, so whoever watches looks to the right of
/// the way ahead; dragged down, they look up.
#[test]
fn a_drag_draws_the_picture_with_it() {
    let mut watch = Watch::new(10.0, true);
    let ahead = watch.moment(BEAT);
    assert!(!watch.pointer((500, 250), WINDOW, PointerAction::Moved));
    assert!(!watch.pointer((500, 250), WINDOW, PRESSED));
    assert!(watch.pointer((400, 300), WINDOW, PointerAction::Moved));
    let aside = watch.moment(BEAT);
    let right = tairix_util::space::Vec3::new(-ahead.ahead.z, 0.0, ahead.ahead.x);
    assert!(aside.ahead.dot(right) > 0.1, "to the right");
    assert!(aside.ahead.y > ahead.ahead.y + 0.05, "and up");
    assert!(near(aside.ahead.length(), 1.0));
    assert!(near((aside.about - aside.eye).length(), ahead.off));
    assert!(
        near((aside.eye - ahead.eye).length(), 0.0),
        "from where it was"
    );

    assert!(!watch.pointer((400, 300), WINDOW, RELEASED));
    assert!(!watch.pointer((100, 100), WINDOW, PointerAction::Moved));
    assert!(near((watch.moment(BEAT).ahead - aside.ahead).length(), 0.0));
}

#[test]
fn a_look_aside_is_drawn_back_once_it_is_let_go_and_time_goes_on() {
    let mut watch = Watch::new(10.0, false);
    watch.pointer((500, 250), WINDOW, PRESSED);
    watch.pointer((200, 250), WINDOW, PointerAction::Moved);
    let aside = |watch: &Watch| {
        let ahead = Moment::at(watch.at()).ahead;
        (watch.moment(BEAT).ahead - ahead).length()
    };
    let far = aside(&watch);
    let now = run(&mut watch, 0, 60);
    // How far apart the two ways lie hangs a little on how high the way ahead looks.
    let held = aside(&watch);
    assert!(
        (held / far - 1.0).abs() < 0.05,
        "{held} of {far}, held by the drag"
    );
    watch.pointer((200, 250), WINDOW, PointerAction::Cancelled);
    let now = run(&mut watch, now, 42);
    let half = aside(&watch);
    assert!((0.4..0.6).contains(&(half / far)), "{half} of {far}");
    run(&mut watch, now, 60 * 15);
    assert!(near(aside(&watch), 0.0));
}

/// Going on, what is passed from one frame to the next is as far as the journey takes the
/// eye in a beat; held, nothing is passed and all of it is seen sharp.
#[test]
fn nothing_is_passed_while_it_is_held() {
    let mut watch = Watch::new(12.0, false);
    let passed = Moment::at(12.0).since(0.05).come;
    assert!(near((watch.moment(BEAT).come - passed).length(), 0.0));
    let twice = watch.moment(2 * BEAT).come.length() / passed.length();
    assert!((twice - 2.0).abs() < 0.05, "{twice}");
    watch.hold(true);
    assert!(near(watch.moment(BEAT).come.length(), 0.0));
}

/// However far it is dragged, no one looks past straight up or down.
#[test]
fn no_one_looks_over_backwards() {
    let mut watch = Watch::new(10.0, true);
    watch.pointer((500, 0), WINDOW, PRESSED);
    for _ in 0..40 {
        watch.pointer((500, 499), WINDOW, PointerAction::Moved);
        watch.pointer((500, 0), WINDOW, PRESSED);
    }
    let ahead = watch.moment(BEAT).ahead;
    assert!(ahead.y > 0.9 && ahead.x.hypot(ahead.z) > 0.0, "{ahead:?}");
    assert!(near(ahead.length(), 1.0));
}
