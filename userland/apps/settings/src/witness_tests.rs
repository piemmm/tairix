use super::SettledWitness;
use crate::registry::{Category, Location, Pane};

const GENERAL: Location = Location {
    category: Category::General,
    pane: Pane::About,
};
const APPEARANCE: Location = Location {
    category: Category::Appearance,
    pane: Pane::Appearance,
};

#[test]
fn a_settled_pane_is_witnessed_once_the_frame_carrying_it_is_on_screen() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, true, Some(4)), None);
    assert_eq!(witness.presented(3, true), None, "an earlier frame");
    assert_eq!(witness.presented(4, true), Some(GENERAL));
    assert_eq!(witness.presented(5, true), None, "once for each showing");
    assert_eq!(witness.note(GENERAL, true, Some(5)), None);
}

#[test]
fn a_frame_on_screen_before_the_pane_settled_counts_only_if_it_carries_it() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, false, Some(1)), None);
    assert_eq!(witness.presented(1, true), None, "the pane still looking");
    // The landing changed nothing drawn: the frame on screen already holds it.
    assert_eq!(witness.note(GENERAL, true, Some(1)), Some(GENERAL));

    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, false, Some(1)), None);
    assert_eq!(witness.presented(1, true), None);
    assert_eq!(witness.note(GENERAL, true, Some(2)), None, "drawn anew");
    assert_eq!(witness.presented(2, true), Some(GENERAL));
}

#[test]
fn a_drawing_not_yet_sent_waits_for_the_present_that_carries_it() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, true, None), None);
    assert_eq!(witness.presented(6, true), None, "nothing named yet");
    assert_eq!(witness.note(GENERAL, true, Some(7)), None);
    assert_eq!(witness.presented(7, true), Some(GENERAL));
}

#[test]
fn a_reading_asked_again_before_the_frame_lands_waits_for_it_to_land_too() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, true, Some(2)), None);
    assert_eq!(witness.note(GENERAL, false, Some(2)), None);
    assert_eq!(witness.presented(2, true), None);
    assert_eq!(witness.note(GENERAL, true, Some(3)), None);
    assert_eq!(witness.presented(3, true), Some(GENERAL));
}

#[test]
fn a_frame_set_aside_unseen_is_not_the_witness() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, true, Some(2)), None);
    assert_eq!(witness.presented(2, false), None, "nobody could see it");
    assert_eq!(witness.note(GENERAL, true, Some(2)), None);
    assert_eq!(
        witness.presented(3, true),
        Some(GENERAL),
        "the redraw shown"
    );
}

#[test]
fn every_pane_put_on_show_is_witnessed_afresh() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, true, Some(1)), None);
    assert_eq!(witness.presented(1, true), Some(GENERAL));
    assert_eq!(witness.note(APPEARANCE, false, Some(1)), None);
    assert_eq!(witness.note(APPEARANCE, true, Some(2)), None);
    assert_eq!(witness.presented(2, true), Some(APPEARANCE));
    // Back to a pane witnessed before: it is put on show anew.
    assert_eq!(witness.note(GENERAL, true, Some(3)), None);
    assert_eq!(witness.presented(3, true), Some(GENERAL));
}

#[test]
fn a_pane_left_before_it_settled_is_never_witnessed() {
    let mut witness = SettledWitness::default();
    assert_eq!(witness.note(GENERAL, false, Some(1)), None);
    assert_eq!(witness.note(APPEARANCE, true, Some(2)), None);
    assert_eq!(witness.presented(2, true), Some(APPEARANCE));
}
