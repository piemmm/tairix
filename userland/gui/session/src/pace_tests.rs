//! Host tests for the session's frame deadline.
//!
//! The pacer is a pure function of a monotonic instant and the compositor's
//! own damage answer, so none of this needs a kernel or a screen: how many
//! composites a flood of samples costs, that an idle desktop arms nothing,
//! and that a held frame always arms exactly one deadline and never a
//! zero-length one.

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::NO_TIMEOUT_NS;
use tairix_theme::Timeline;

use super::FramePacer;

/// The output the pacer is driven against.
const RATE: RefreshRate = RefreshRate::ASSUMED;

/// Nanoseconds between two pointer samples from a hand on the mouse: fast
/// enough that several land inside one frame period.
const SAMPLE_NS: u64 = RATE.frame_ns() / 8;

#[test]
fn a_faster_output_is_paced_at_its_own_period() {
    for mhz in [50_000, 144_000, 240_000] {
        let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
        let mut pacer = FramePacer::new();
        let mut composites = 0u64;
        let mut at = 0u64;
        while at < 10 * rate.frame_ns() {
            if pacer.admit(at, true, true, rate) {
                composites += 1;
            }
            at += 1_000;
        }
        assert_eq!(composites, 10, "{mhz} mHz: a frame each of its periods");
    }
}

#[test]
fn the_first_damaged_frame_is_admitted_at_once() {
    let mut pacer = FramePacer::new();
    assert!(
        pacer.admit(0, true, true, RATE),
        "a desktop coming up draws its first frame immediately"
    );
    assert_eq!(
        pacer.park_deadline_ns(0, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS,
        "a frame that was admitted holds nothing, so it arms nothing"
    );
}

#[test]
fn a_flood_of_samples_inside_one_period_composites_once() {
    let mut pacer = FramePacer::new();
    let mut composites = 0u32;
    // Sixteen samples, all of them landing inside a single frame period.
    for step in 0..16u64 {
        if pacer.admit(step * (RATE.frame_ns() / 16), true, true, RATE) {
            composites += 1;
        }
    }
    assert_eq!(
        composites, 1,
        "the flood costs the one frame it opened with, not sixteen"
    );
}

#[test]
fn a_sustained_flood_costs_no_more_than_one_composite_per_period() {
    let mut pacer = FramePacer::new();
    let periods = 10u64;
    let span = RATE.frame_ns() * periods;
    let mut composites = 0u64;
    let mut at = 0u64;
    while at <= span {
        if pacer.admit(at, true, true, RATE) {
            composites += 1;
        }
        at += SAMPLE_NS;
    }
    assert!(
        composites <= periods + 1,
        "eight samples a period cost {composites} composites over {periods} periods"
    );
    // A producer can only composite on one of its own samples, so a
    // sample-driven flood realises a whole number of samples per frame and
    // lands just under the cadence rather than above it.
    assert!(
        composites >= periods - 1,
        "the screen still gets its frames: {composites}"
    );
}

#[test]
fn a_held_frame_arms_exactly_the_time_left_of_its_period() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    assert!(
        !pacer.admit(SAMPLE_NS, true, true, RATE),
        "the screen cannot show it yet"
    );
    assert_eq!(
        pacer.park_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE),
        RATE.frame_ns() - SAMPLE_NS,
        "an indefinite park is bounded to the moment the held frame comes due"
    );
    // Every later sample inside the period leaves the same one deadline,
    // counting down: the flood never re-arms and never shortens to nothing.
    for step in 2..8 {
        let now = SAMPLE_NS * step;
        assert!(!pacer.admit(now, true, true, RATE));
        let park = pacer.park_deadline_ns(now, NO_TIMEOUT_NS, RATE);
        assert_eq!(park, RATE.frame_ns() - now);
        assert!(park > 0, "a deadline of nothing would be a busy poll");
    }
}

#[test]
fn a_park_already_shorter_than_the_deadline_is_left_alone() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    assert!(!pacer.admit(SAMPLE_NS, true, true, RATE));
    assert_eq!(
        pacer.park_deadline_ns(SAMPLE_NS, SAMPLE_NS, RATE),
        SAMPLE_NS,
        "the soonest deadline wins, exactly as every other folded one does"
    );
}

#[test]
fn admitting_the_held_frame_folds_the_park_back_to_indefinite() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    assert!(!pacer.admit(SAMPLE_NS, true, true, RATE));
    assert!(
        pacer.admit(RATE.frame_ns(), true, true, RATE),
        "the deadline elapsed, so the accumulated damage is composited"
    );
    assert_eq!(
        pacer.park_deadline_ns(RATE.frame_ns(), NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS
    );
}

#[test]
fn an_idle_session_arms_no_timer() {
    let mut pacer = FramePacer::new();
    assert_eq!(
        pacer.park_deadline_ns(0, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS,
        "a session that has composited nothing owes nothing"
    );
    assert!(pacer.admit(0, true, true, RATE));
    // Woken repeatedly with nothing to draw — a served call, a reaped child,
    // a pressure band — the pacer arms nothing at any of them.
    for step in 1..4 {
        let now = SAMPLE_NS * step;
        assert!(
            pacer.admit(now, false, true, RATE),
            "an undamaged frame is never held"
        );
        assert_eq!(
            pacer.park_deadline_ns(now, NO_TIMEOUT_NS, RATE),
            NO_TIMEOUT_NS
        );
    }
}

#[test]
fn an_undamaged_frame_does_not_start_the_period() {
    let mut pacer = FramePacer::new();
    // The frame-report deadline wakes an otherwise idle desktop to present
    // its undamaged frame. The motion that follows a moment later must not
    // be held behind a frame that moved no pixels.
    assert!(pacer.admit(0, false, true, RATE));
    assert!(
        pacer.admit(SAMPLE_NS, true, true, RATE),
        "the first frame that changed something is still the first frame"
    );
}

#[test]
fn a_frame_slower_than_the_period_is_never_held() {
    let mut pacer = FramePacer::new();
    let mut at = 0u64;
    for _ in 0..4 {
        assert!(
            pacer.admit(at, true, true, RATE),
            "an interaction slower than the screen pays no latency at all"
        );
        at += RATE.frame_ns();
    }
}

#[test]
fn an_animations_cadence_frames_are_never_deferred() {
    // Every animated surface asks for its next frame at the shared cadence,
    // so the pacer admits each step as it is drawn: deferring one would halve
    // the frame rate of every fade on the desktop.
    let mut pacer = FramePacer::new();
    let timeline = Timeline::start(0, 200);
    let mut at = 0u64;
    let mut frames = 0u32;
    while timeline
        .next_frame_in(at, RATE)
        .is_some_and(|delta| delta == RATE.frame_ns())
    {
        assert!(pacer.admit(at, true, true, RATE), "at {at}");
        frames += 1;
        at += RATE.frame_ns();
    }
    assert!(
        frames > 10,
        "a fade of a fifth of a second is {frames} frames"
    );
}

#[test]
fn a_clock_that_jumped_backwards_admits_rather_than_stalling() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(RATE.frame_ns() * 4, true, true, RATE));
    assert!(
        pacer.admit(0, true, true, RATE),
        "a jump behind the last frame must not freeze the screen for its length"
    );
    assert_eq!(
        pacer.park_deadline_ns(0, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS
    );
}

#[test]
fn a_long_hold_across_a_background_spell_comes_due_rather_than_waiting() {
    // A background session folds no deadline at all, so a frame held as it
    // stepped aside is armed by nothing. It must be due the moment the
    // session is woken again rather than waiting for a deadline nobody armed.
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    assert!(!pacer.admit(SAMPLE_NS, true, true, RATE));
    assert!(pacer.admit(RATE.frame_ns() * 10_000, true, true, RATE));
}

#[test]
fn a_flood_of_samples_inside_one_period_steps_the_animations_once() {
    let mut pacer = FramePacer::new();
    let mut steps = 0u32;
    let mut at = 0;
    while at < RATE.frame_ns() * 4 {
        if pacer.due(at, RATE) {
            steps += 1;
        }
        let _ = pacer.admit(at, true, true, RATE);
        at += SAMPLE_NS;
    }
    assert_eq!(steps, 4, "one step a frame period, not one a sample");
}

#[test]
fn an_animation_overdue_between_frames_parks_until_its_frame() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    let now = SAMPLE_NS;
    assert_eq!(
        pacer.step_deadline_ns(now, NO_TIMEOUT_NS, 0, RATE),
        RATE.frame_ns() - now,
        "an overdue step waits for the frame rather than spinning"
    );
    assert_eq!(
        pacer.step_deadline_ns(now, NO_TIMEOUT_NS, RATE.frame_ns() * 3, RATE),
        RATE.frame_ns() * 3,
        "a step owed after the frame is left where it is"
    );
    assert_eq!(
        pacer.step_deadline_ns(now, 1, 0, RATE),
        1,
        "a shorter park stands"
    );
    assert_eq!(
        pacer.step_deadline_ns(now, NO_TIMEOUT_NS, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS,
        "nothing owed arms nothing"
    );
    assert_eq!(
        pacer.step_deadline_ns(RATE.frame_ns(), NO_TIMEOUT_NS, 0, RATE),
        0,
        "a frame that is due takes the step at once"
    );
}

#[test]
fn a_frame_the_display_cannot_take_waits_for_its_latch_with_no_deadline() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    pacer.presented(true);
    assert!(
        !pacer.admit(RATE.frame_ns() * 2, true, false, RATE),
        "the display still reads the last frame"
    );
    assert_eq!(
        pacer.park_deadline_ns(RATE.frame_ns() * 2, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS,
        "the latch wakes the session, so nothing is armed for it"
    );
}

#[test]
fn a_flipping_display_takes_the_next_frame_on_its_latch_however_soon() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    pacer.presented(true);
    assert!(
        pacer.admit(SAMPLE_NS, true, true, RATE),
        "the flip, not the period, is what paces a display that flips"
    );
    pacer.presented(false);
    assert!(
        !pacer.admit(SAMPLE_NS * 2, true, true, RATE),
        "a display that shows each frame at once is paced by the period again"
    );
}

/// Damage laid once the frame was admitted is held: the park wakes for it at
/// the end of the period, and the next admit presents it.
#[test]
fn damage_laid_after_the_frame_wakes_the_park_at_the_next_period() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    pacer.presented(false);
    pacer.hold(true, Some(true));
    assert_eq!(
        pacer.park_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE),
        RATE.frame_ns() - SAMPLE_NS
    );
    assert!(pacer.admit(RATE.frame_ns(), true, true, RATE));
    assert_eq!(
        pacer.park_deadline_ns(RATE.frame_ns(), NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS
    );
}

/// What is owed with no display to show it waits for one, and nothing wakes for it.
/// Regression: a desktop whose monitor was unplugged woke at the screen's rate for
/// good, for a frame nobody could see.
#[test]
fn damage_with_no_display_to_show_it_wakes_nothing() {
    let mut pacer = FramePacer::new();
    for wake in 0..5 {
        let now_ns = wake * 3 * RATE.frame_ns();
        assert!(pacer.admit(now_ns, true, true, RATE));
        pacer.presented(false);
        pacer.hold(true, None);
        assert_eq!(
            pacer.park_deadline_ns(now_ns, NO_TIMEOUT_NS, RATE),
            NO_TIMEOUT_NS
        );
    }
    // Two wakes inside a period cost the one that ends it, and no more.
    let last = 4 * 3 * RATE.frame_ns();
    assert!(!pacer.admit(last + SAMPLE_NS, true, true, RATE));
    pacer.hold(true, None);
    let left = pacer.park_deadline_ns(last + SAMPLE_NS, NO_TIMEOUT_NS, RATE);
    assert_eq!(left, RATE.frame_ns() - SAMPLE_NS);
    let ended = last + RATE.frame_ns();
    assert!(pacer.admit(ended, true, true, RATE));
    pacer.hold(true, None);
    assert_eq!(
        pacer.park_deadline_ns(ended, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS
    );
}

/// On a display still flipping the last frame, late damage waits for the
/// latch, which wakes the session itself; nothing late holds nothing.
#[test]
fn late_damage_waits_for_a_flipping_displays_latch_and_none_holds_nothing() {
    let mut pacer = FramePacer::new();
    assert!(pacer.admit(0, true, true, RATE));
    pacer.presented(true);
    pacer.hold(false, Some(false));
    assert_eq!(
        pacer.park_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS
    );
    pacer.hold(true, Some(false));
    assert_eq!(
        pacer.park_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE),
        NO_TIMEOUT_NS,
        "the latch wakes it"
    );
    assert!(
        pacer.admit(SAMPLE_NS * 2, true, true, RATE),
        "admitted at the latch"
    );
}

/// While no frame reaches the screen, the presents held behind one are
/// answered once a period: the first at once, the next once its period has
/// run.
#[test]
fn a_dark_screen_answers_held_presents_once_a_period() {
    let mut pacer = FramePacer::new();
    assert!(pacer.answers_due(0, RATE), "answered at once");
    assert!(
        !pacer.answers_due(SAMPLE_NS, RATE),
        "the next waits for the period"
    );
    assert_eq!(
        pacer.answers_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE, true),
        RATE.frame_ns() - SAMPLE_NS,
        "its one shot is the period's end"
    );
    assert!(pacer.answers_due(RATE.frame_ns(), RATE));
}

/// Nothing held arms nothing, however long the screen stays dark.
#[test]
fn a_dark_screen_holding_nothing_arms_no_timer() {
    let mut pacer = FramePacer::new();
    assert!(pacer.answers_due(0, RATE));
    assert_eq!(
        pacer.answers_deadline_ns(SAMPLE_NS, NO_TIMEOUT_NS, RATE, false),
        NO_TIMEOUT_NS
    );
}

/// A client streaming into the dark is answered at the screen's own rate
/// however often it presents.
#[test]
fn a_stream_in_the_dark_is_answered_at_the_screens_rate() {
    let mut pacer = FramePacer::new();
    let periods = 10u64;
    let mut answered = 0u64;
    let mut at = 0u64;
    while at <= RATE.frame_ns() * periods {
        if pacer.answers_due(at, RATE) {
            answered += 1;
        }
        at += SAMPLE_NS;
    }
    assert!(
        (periods - 1..=periods + 1).contains(&answered),
        "{answered} answers over {periods} periods"
    );
}

/// A clock that jumped behind the last answer answers rather than stalling a
/// client for the length of the jump.
#[test]
fn a_clock_that_jumped_backwards_answers_held_presents_at_once() {
    let mut pacer = FramePacer::new();
    assert!(pacer.answers_due(RATE.frame_ns() * 4, RATE));
    assert!(pacer.answers_due(0, RATE));
}
