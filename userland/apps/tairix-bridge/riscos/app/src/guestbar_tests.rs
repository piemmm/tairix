use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::*;
use tairix_riscos_kernel::input::buttons::{ADJUST, MENU, SELECT};

const SESSION: SessionId = 3;
const ENDPOINT: u64 = 0x900d;

/// Icon `icon` of context `context` drawn two by one: the slots then owed
/// presenting.
fn drawn(bar: &mut GuestBar, context: Context, icon: u32, label: &str) -> Vec<u64> {
    bar.drawn(
        (context, icon),
        String::from(label),
        [2, 1],
        vec![0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0],
    )
    .expect("noted");
    unsent(bar)
}

/// The icons ordered as `order` has them: the slots then owed presenting.
fn ordered(bar: &mut GuestBar, order: &[u32]) -> Vec<u64> {
    bar.ordered(order.iter().copied());
    unsent(bar)
}

fn unsent(bar: &mut GuestBar) -> Vec<u64> {
    let mut out = Vec::new();
    bar.take_unsent(&mut out);
    out
}

#[test]
fn a_new_icon_is_presented_once_placed_and_again_as_it_is_drawn_or_moves() {
    let mut bar = GuestBar::new(SESSION);
    assert_eq!(drawn(&mut bar, 1, 0, "SciCalc"), [], "not yet placed");
    assert_eq!(drawn(&mut bar, 2, 4, "Disc"), []);
    assert_eq!(
        ordered(&mut bar, &[4, 0]),
        [slot_of(SESSION, 0), slot_of(SESSION, 4)]
    );
    assert_eq!(drawn(&mut bar, 1, 0, "SciCalc"), [slot_of(SESSION, 0)]);
    assert_eq!(ordered(&mut bar, &[4, 0]), [], "nothing moved");
    assert_eq!(
        ordered(&mut bar, &[0, 4]),
        [slot_of(SESSION, 0), slot_of(SESSION, 4)]
    );
    let (slot, pixels) = bar
        .declaration(slot_of(SESSION, 4), ENDPOINT)
        .expect("held");
    assert_eq!(
        (slot.place, slot.label.as_str(), slot.event_endpoint),
        (1, "Disc", ENDPOINT)
    );
    assert_eq!(
        (
            slot.picture.width_px,
            slot.picture.stride_bytes,
            pixels.len()
        ),
        (2, 8, 8)
    );
    assert_eq!(bar.gone(4), Some(slot_of(SESSION, 4)));
    assert_eq!(bar.gone(4), None, "gone once");
    assert_eq!(bar.slots().collect::<Vec<_>>(), [slot_of(SESSION, 0)]);
}

#[test]
fn a_press_is_its_icons_click_unless_made_under_an_older_declaration() {
    let mut bar = GuestBar::new(SESSION);
    drawn(&mut bar, 1, 6, "SciCalc");
    ordered(&mut bar, &[6]);
    let slot = slot_of(SESSION, 6);
    let revision = bar.declaration(slot, ENDPOINT).expect("held").0.revision;
    for (order, [secondary, middle]) in [
        (ButtonOrder::Roles, [MENU, ADJUST]),
        (ButtonOrder::Mouse, [ADJUST, MENU]),
    ] {
        for (press, button) in [
            (SlotPress::Primary, SELECT),
            (SlotPress::Secondary, secondary),
            (SlotPress::Middle, middle),
        ] {
            assert_eq!(
                bar.pressed(slot, (press, order), revision),
                Some(InputEvent::BarClick { icon: 6, button }),
                "{order:?}"
            );
        }
    }
    let roles = (SlotPress::Primary, ButtonOrder::Roles);
    drawn(&mut bar, 1, 6, "SciCalc");
    assert_eq!(
        bar.pressed(slot, roles, revision),
        None,
        "drawn again since"
    );
    assert_eq!(
        bar.pressed(slot_of(SESSION + 1, 6), roles, revision),
        None,
        "another session's"
    );
}

#[test]
fn a_tasks_windows_stand_under_its_leftmost_icon() {
    let mut bar = GuestBar::new(SESSION);
    drawn(&mut bar, 1, 0, "Right");
    drawn(&mut bar, 1, 5, "Left");
    drawn(&mut bar, 2, 7, "Other");
    ordered(&mut bar, &[5, 7, 0]);
    assert_eq!(bar.slot_for(1), Some(slot_of(SESSION, 5)));
    bar.gone(5);
    assert_eq!(bar.slot_for(1), Some(slot_of(SESSION, 0)), "its other icon");
    assert_eq!(bar.slot_for(9), None);
}

#[test]
fn a_long_label_is_cut_at_a_characters_end_and_an_empty_picture_is_not_presented() {
    let mut bar = GuestBar::new(SESSION);
    let long: String = core::iter::repeat_n('é', WINDOW_TITLE_MAX).collect();
    bar.drawn((1, 0), long, [1, 1], vec![0; 4]).expect("noted");
    bar.drawn((1, 1), String::from("Blank"), [0, 0], Vec::new())
        .expect("noted");
    ordered(&mut bar, &[0, 1]);
    let (slot, _) = bar
        .declaration(slot_of(SESSION, 0), ENDPOINT)
        .expect("held");
    assert_eq!(slot.label.as_str().len(), WINDOW_TITLE_MAX);
    assert!(bar.declaration(slot_of(SESSION, 1), ENDPOINT).is_none());
}

/// A session leaving the desktop forgets every icon, so it withdraws each
/// slot once and none of them answers a press or a declaration after.
#[test]
fn a_cleared_bar_holds_no_slot_and_answers_none_of_its_old_ones() {
    let mut bar = GuestBar::new(SESSION);
    let _ = drawn(&mut bar, 1, 0, "SciCalc");
    let _ = ordered(&mut bar, &[0]);
    let slot = slot_of(SESSION, 0);
    assert_eq!(bar.slots().collect::<Vec<_>>(), [slot]);
    bar.clear();
    assert_eq!(bar.slots().count(), 0, "nothing left to withdraw again");
    assert!(bar.declaration(slot, ENDPOINT).is_none());
    assert!(bar
        .pressed(slot, (SlotPress::Primary, ButtonOrder::Roles), 0)
        .is_none());
    assert_eq!(bar.slot_for(1), None);
}

/// A slot drawn and moved any number of times between two paints is owed
/// presenting once.
#[test]
fn a_slot_drawn_and_moved_between_paints_is_presented_once() {
    let mut bar = GuestBar::new(SESSION);
    let _ = drawn(&mut bar, 1, 0, "SciCalc");
    let _ = drawn(&mut bar, 1, 2, "Disc");
    let _ = ordered(&mut bar, &[0, 2]);
    for _ in 0..3 {
        bar.drawn((1, 0), String::from("SciCalc"), [2, 1], vec![0xFF; 8])
            .expect("noted");
        bar.ordered([2, 0].into_iter());
        bar.ordered([0, 2].into_iter());
    }
    assert_eq!(unsent(&mut bar), [slot_of(SESSION, 0), slot_of(SESSION, 2)]);
    assert_eq!(unsent(&mut bar), [], "presented once");
}

/// A session keeps the pictures of no more icons than the desktop's bar
/// shows of one application, and a slot the desktop refused for want of
/// room is not presented again until room may have come.
#[test]
fn a_bar_holds_what_the_desktop_shows_and_a_refused_slot_waits_for_room() {
    let mut bar = GuestBar::new(SESSION);
    let most = u32::try_from(HOSTED_SLOTS_MAX).expect("small");
    for icon in 0..most {
        bar.drawn((1, icon), String::from("Guest"), [1, 1], vec![0; 4])
            .expect("within the bound");
    }
    assert_eq!(
        bar.drawn((1, most), String::from("Guest"), [1, 1], vec![0; 4]),
        Err(Errno::NoSpace)
    );
    bar.drawn((1, 0), String::from("Again"), [1, 1], vec![0; 4])
        .expect("drawn again is no new icon");

    let mut bar = GuestBar::new(SESSION);
    let _ = drawn(&mut bar, 1, 0, "SciCalc");
    let _ = ordered(&mut bar, &[0]);
    let slot = slot_of(SESSION, 0);
    assert!(bar.refused(slot), "refused anew");
    assert!(!bar.refused(slot), "and only once");
    assert!(!bar.refused(slot_of(SESSION + 1, 0)), "another session's");
    let _ = drawn(&mut bar, 1, 0, "SciCalc");
    assert_eq!(unsent(&mut bar), [], "it waits for room");
    bar.room_came();
    assert_eq!(unsent(&mut bar), [slot]);
}
