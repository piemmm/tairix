//! Host tests for the desktop's fades as pure functions of the clock.
//!
//! The backdrop's: what a step part-way through shows, when the desktop must next wake
//! to draw one, that the desktop is painted over the arriving ground once, that arriving
//! lets the ground being left go, and that a reduced-motion theme is arrived before it
//! has drawn anything. The screen's: how evenly its frames are told to have come.

use tairix_wm::{Color, Surface};

use super::{BackdropFade, Ground, Steps};
use tairix_abi::driver::display::RefreshRate;
use tairix_abi::NO_TIMEOUT_NS;
use tairix_log::FieldValue;

/// The span the desktop's own theme gives a backdrop change, in milliseconds.
const SPAN_MS: u16 = 600;

/// That span in nanoseconds, for readable instants.
const SPAN_NS: u64 = SPAN_MS as u64 * 1_000_000;

/// An arbitrary instant to begin at, well away from zero so a test cannot
/// pass by treating "no time yet" as "arrived".
const BEGAN_NS: u64 = 90_000_000_000;

/// A ground to leave behind: a small opaque picture standing in for a screen-sized one.
fn ground() -> Ground {
    Ground {
        colour: Color::rgb(200, 100, 50),
        picture: Surface::new(4, 4),
    }
}

fn begun() -> BackdropFade {
    let mut fade = BackdropFade::default();
    fade.begin(BEGAN_NS, SPAN_MS, ground());
    fade
}

#[test]
fn a_backdrop_that_has_never_changed_owes_nothing() {
    let mut fade = BackdropFade::default();
    assert!(fade.settled());
    assert_eq!(fade.strength(), u8::MAX);
    assert!(fade.left().is_none() && !fade.take_unpainted());
    assert_eq!(fade.advance(BEGAN_NS), None);
    assert_eq!(
        fade.park_deadline_ns(BEGAN_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "an idle desktop arms no timer for a fade it is not running"
    );
}

#[test]
fn a_backdrop_dissolves_from_the_ground_being_left_into_the_arriving_one() {
    let mut fade = begun();
    assert_eq!(fade.strength(), 0, "so the first frame is what was there");
    assert_eq!(fade.advance(BEGAN_NS), None, "nothing has moved yet");

    let midway = fade.advance(BEGAN_NS + SPAN_NS / 2).expect("a step");
    assert!(
        (100..=155).contains(&midway),
        "half way through is {midway}"
    );
    assert_eq!(fade.strength(), midway);
    assert_eq!(fade.advance(BEGAN_NS + SPAN_NS / 2), None, "shown already");

    assert_eq!(fade.advance(BEGAN_NS + SPAN_NS), Some(u8::MAX));
    assert!(fade.settled());
    assert_eq!(fade.advance(BEGAN_NS + SPAN_NS * 2), None);
}

/// Whoever is told the desktop is to be painted over the arriving ground paints it, so
/// one is told so once a change: a step of the dissolve paints nothing.
#[test]
fn the_desktop_is_painted_over_the_arriving_ground_once() {
    let mut fade = begun();
    assert!(fade.take_unpainted());
    assert!(!fade.take_unpainted());
    fade.advance(BEGAN_NS + SPAN_NS / 2);
    assert!(!fade.take_unpainted());
    fade.begin(BEGAN_NS + SPAN_NS / 2, SPAN_MS, ground());
    assert!(fade.take_unpainted(), "and again for the next");
    fade.begin(BEGAN_NS + SPAN_NS / 2, SPAN_MS, ground());
    fade.advance(BEGAN_NS + 2 * SPAN_NS);
    assert!(!fade.take_unpainted(), "arrived, it is simply the ground");
}

#[test]
fn the_ground_being_left_is_let_go_once_the_new_one_arrives() {
    // It holds a screen-sized picture nobody can see any more.
    let mut fade = begun();
    assert!(fade.left().is_some());
    fade.advance(BEGAN_NS + SPAN_NS / 2);
    assert!(fade.left().is_some(), "still part-way through");
    fade.advance(BEGAN_NS + SPAN_NS);
    assert!(fade.left().is_none());

    let mut fade = begun();
    fade.arrive();
    assert!(fade.left().is_none() && fade.settled());
    assert_eq!(fade.strength(), u8::MAX);
}

#[test]
fn a_reduced_motion_theme_arrives_before_it_has_drawn_anything() {
    // Every duration is zero under reduced motion, which reads as "change it
    // now".
    let mut fade = BackdropFade::default();
    fade.begin(BEGAN_NS, 0, ground());
    assert!(fade.settled() && fade.left().is_none() && !fade.take_unpainted());
    assert_eq!(
        fade.park_deadline_ns(BEGAN_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS
    );
}

#[test]
fn a_dissolving_backdrop_tightens_the_park_and_an_arrived_one_leaves_it() {
    let mut fade = begun();
    let deadline = fade.park_deadline_ns(BEGAN_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED);
    assert!(
        deadline > 0 && deadline < NO_TIMEOUT_NS,
        "the desktop wakes for the next frame of the fade, got {deadline}"
    );

    fade.advance(BEGAN_NS + SPAN_NS);
    assert_eq!(
        fade.park_deadline_ns(BEGAN_NS + SPAN_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "an arrived fade hands the wait straight back"
    );
}

#[test]
fn a_clock_that_jumped_backwards_arrives_rather_than_stalling() {
    // The desktop would otherwise sit on a half-dissolved backdrop until the
    // clock caught up with where the fade began.
    let mut fade = begun();
    assert_eq!(fade.advance(BEGAN_NS - SPAN_NS), Some(u8::MAX));
    assert!(fade.settled());
    assert!(fade.left().is_none());
}

/// The frames counted are those something was moving towards, and the wait told is
/// the longest between two of them, with when it came: a desktop standing still
/// waits for nothing.
#[test]
fn only_a_frame_the_arrival_was_waiting_for_is_a_step_of_it() {
    let told = |frames: &[(u64, bool)]| {
        let mut steps = Steps {
            began_ns: BEGAN_NS,
            dark_ns: 61_000_000,
            ..Steps::default()
        };
        for &(at_us, moving) in frames {
            steps.note(BEGAN_NS + at_us * 1000, moving);
        }
        steps.fields().map(|field| match field.value {
            FieldValue::UnsignedInt(value) => (field.key, value),
            _ => panic!("a count"),
        })
    };
    let of = |frames, longest, from| {
        [
            ("frames", frames),
            ("longest_us", longest),
            ("longest_from_us", from),
            ("dark_us", 61_000),
            ("papered_us", 0),
        ]
    };
    assert_eq!(told(&[]), of(0, 0, 0));
    assert_eq!(told(&[(0, false), (900_000, false)]), of(0, 0, 0));
    // A fade of three steps, a second of nothing, and a dissolve of two.
    let arrival = [
        (0, true),
        (16_700, true),
        (50_000, true),
        (66_700, false),
        (900_000, false),
        (1_000_000, true),
        (1_016_700, true),
        (1_040_000, false),
    ];
    assert_eq!(told(&arrival), of(5, 33_300, 16_700));
}
