use alloc::vec::Vec;

use super::*;

/// Mode 12's screen: 640 by 256 pixels, each two OS units across and four
/// up.
const MODE_12: Screen = Screen {
    width: 640,
    height: 256,
    x_eig: 1,
    y_eig: 2,
    border: 0,
    blanked: false,
};

#[test]
fn each_key_s_edge_goes_once_by_its_low_level_number() {
    let mut held = Held::default();
    let a = PhysicalKey::A;
    let number = low_level(a).unwrap();
    assert_eq!(
        held.key(a, true),
        Some(InputEvent::Transition {
            key: number,
            down: true
        })
    );
    assert_eq!(held.key(a, true), None, "a press of a key already down");
    assert_eq!(
        held.key(a, false),
        Some(InputEvent::Transition {
            key: number,
            down: false
        })
    );
    assert_eq!(held.key(a, false), None, "a release of one that is up");
}

#[test]
fn a_key_with_no_low_level_number_goes_nowhere() {
    let unmapped = (0..=u16::MAX)
        .filter_map(PhysicalKey::from_usage)
        .find(|&key| low_level(key).is_none())
        .unwrap();
    assert_eq!(Held::default().key(unmapped, true), None);
}

#[test]
fn losing_the_keyboard_lets_go_of_every_key_and_button() {
    let mut held = Held::default();
    let (a, space) = (PhysicalKey::A, PhysicalKey::SPACE);
    held.key(a, true);
    held.key(space, true);
    held.button(ButtonOrder::Roles, PointerButtonCode::Primary, true);
    let (keys, buttons) = held.release();
    let mut released: Vec<InputEvent> = keys.collect();
    released.sort_by_key(|event| match event {
        InputEvent::Transition { key, .. } => *key,
        _ => u32::MAX,
    });
    let mut expected = [low_level(a).unwrap(), low_level(space).unwrap()];
    expected.sort_unstable();
    let expected: Vec<InputEvent> = expected
        .into_iter()
        .map(|key| InputEvent::Transition { key, down: false })
        .collect();
    assert_eq!(released, expected);
    assert!(buttons);
    assert_eq!(held, Held::default());
    let (keys, buttons) = held.release();
    assert_eq!(keys.count(), 0);
    assert!(!buttons, "nothing held twice");
}

#[test]
fn the_buttons_go_in_either_order() {
    let roles = [
        (PointerButtonCode::Primary, buttons::SELECT),
        (PointerButtonCode::Secondary, buttons::MENU),
        (PointerButtonCode::Middle, buttons::ADJUST),
    ];
    let mouse = [
        (PointerButtonCode::Primary, buttons::SELECT),
        (PointerButtonCode::Middle, buttons::MENU),
        (PointerButtonCode::Secondary, buttons::ADJUST),
    ];
    for (order, pairs) in [(ButtonOrder::Roles, roles), (ButtonOrder::Mouse, mouse)] {
        for (code, button) in pairs {
            assert_eq!(order.button(code), button, "{order:?} {code:?}");
        }
    }
    let mut held = Held::default();
    assert_eq!(
        held.button(ButtonOrder::Roles, PointerButtonCode::Primary, true),
        buttons::SELECT
    );
    assert_eq!(
        held.button(ButtonOrder::Roles, PointerButtonCode::Secondary, true),
        buttons::SELECT | buttons::MENU
    );
    assert_eq!(
        held.button(ButtonOrder::Roles, PointerButtonCode::Primary, false),
        buttons::MENU
    );
}

#[test]
fn a_window_pixel_is_its_screen_pixel_in_os_units_from_the_bottom_left() {
    let whole = Region {
        x: 0,
        y: 0,
        width: 640,
        height: 256,
    };
    assert_eq!(os_units(&MODE_12, whole, (0, 255)), (0, 0));
    assert_eq!(os_units(&MODE_12, whole, (0, 0)), (0, 255 * 4));
    assert_eq!(os_units(&MODE_12, whole, (639, 0)), (639 * 2, 255 * 4));
    let doubled = Region {
        x: 40,
        y: 20,
        width: 1280,
        height: 512,
    };
    assert_eq!(
        os_units(&MODE_12, doubled, (40 + 2 * 100, 20 + 2 * 55)),
        (200, 200 * 4)
    );
}

#[test]
fn a_pixel_beyond_the_picture_is_held_to_its_edge() {
    let placed = Region {
        x: 100,
        y: 50,
        width: 640,
        height: 256,
    };
    assert_eq!(os_units(&MODE_12, placed, (0, 0)), (0, 255 * 4));
    assert_eq!(os_units(&MODE_12, placed, (5000, 5000)), (639 * 2, 0));
}

#[test]
fn locked_motion_goes_up_rather_than_down() {
    assert_eq!(
        motion(3, 5, buttons::ADJUST),
        InputEvent::Motion {
            dx: 3,
            dy: -5,
            buttons: buttons::ADJUST
        }
    );
    assert_eq!(
        motion(0, i32::MIN, 0),
        InputEvent::Motion {
            dx: 0,
            dy: i32::MAX,
            buttons: 0
        }
    );
}

#[test]
fn the_pointer_goes_as_a_place_until_the_guest_sets_it_and_the_window_locks_it() {
    let mut pointing = Pointing::default();
    let place = (100, 200);
    assert_eq!(
        pointing.at(place, 0),
        Some(InputEvent::Pointer {
            x: 100,
            y: 200,
            buttons: 0
        })
    );
    assert_eq!(pointing.moved((3, 4), 0), None, "no motion unlocked");
    let (event, ask) = pointing.buttons(place, 0, true);
    assert_eq!(
        event,
        InputEvent::Pointer {
            x: 100,
            y: 200,
            buttons: 0
        }
    );
    assert!(!ask, "the guest has not set the pointer");
    pointing.guest_set();
    assert!(pointing.buttons(place, 0, true).1, "asked once it has");
    assert!(
        !pointing.buttons(place, buttons::SELECT, false).1,
        "only on a release"
    );
    let mut held = Held::default();
    assert_eq!(pointing.locked(true, &mut held), None);
    assert!(pointing.is_locked());
    assert_eq!(pointing.at(place, 0), None, "no place while locked");
    assert_eq!(
        pointing.moved((3, 4), buttons::MENU),
        Some(motion(3, 4, buttons::MENU))
    );
    assert_eq!(
        pointing.buttons(place, buttons::SELECT, false),
        (motion(0, 0, buttons::SELECT), false)
    );
    assert_eq!(pointing.locked(false, &mut held), None, "nothing held");
    assert!(
        pointing.buttons(place, 0, true).1,
        "asked again once released"
    );
}

#[test]
fn a_relaunched_program_has_not_set_the_pointer() {
    let mut pointing = Pointing::default();
    pointing.guest_set();
    pointing.relaunched();
    let (_, lock) = pointing.buttons((0, 0), 0, true);
    assert!(
        !lock,
        "a click takes no lock for a program that asked for none"
    );
}

#[test]
fn a_lock_s_end_lets_go_of_the_buttons_held_into_it_where_the_pointer_stands() {
    let mut pointing = Pointing::default();
    pointing.guest_set();
    let mut held = Held::default();
    assert_eq!(
        pointing.locked(true, &mut held),
        None,
        "a start lets go of nothing"
    );
    let buttons = held.button(ButtonOrder::Roles, PointerButtonCode::Primary, true);
    assert_eq!(
        pointing.buttons((0, 0), buttons, false).0,
        motion(0, 0, buttons::SELECT)
    );
    assert_eq!(
        pointing.locked(false, &mut held),
        Some(motion(0, 0, 0)),
        "the desktop leaves the window to let go of what the lock held"
    );
    assert_eq!(held.buttons(), 0);
    assert!(!pointing.is_locked());
    assert_eq!(pointing.locked(false, &mut held), None, "an end ends once");
}

fn pressed(key: KeyValue, modifiers: u16) -> KeyInput {
    KeyInput::Pressed {
        key: Some(key),
        modifiers: tairix_abi::input::Modifiers::from_bits(modifiers).expect("modifiers"),
        physical: PhysicalKey::A,
    }
}

#[test]
fn a_wimp_task_is_given_risc_os_s_codes_for_the_keys_typed() {
    let code = |key, modifiers| wimp_code(&pressed(key, modifiers));
    assert_eq!(code(KeyValue::Char('a'), 0), Some(0x61));
    assert_eq!(
        code(KeyValue::Char('\u{E9}'), 0),
        Some(0xE9),
        "Latin-1 as itself"
    );
    assert_eq!(
        code(KeyValue::Char('\u{20AC}'), 0),
        None,
        "no code beyond Latin-1"
    );
    assert_eq!(code(KeyValue::Char('u'), MOD_CTRL), Some(0x15), "Ctrl-U");
    assert_eq!(code(KeyValue::Named(NamedKeyCode::Left), 0), Some(0x18C));
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::Left), MOD_SHIFT),
        Some(0x19C)
    );
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::Right), MOD_CTRL),
        Some(0x1AD)
    );
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::Up), MOD_SHIFT | MOD_CTRL),
        Some(0x1BF)
    );
    assert_eq!(code(KeyValue::Named(NamedKeyCode::F3), 0), Some(0x183));
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::F3), MOD_SHIFT),
        Some(0x193)
    );
    assert_eq!(code(KeyValue::Named(NamedKeyCode::F12), 0), Some(0x1CC));
    assert_eq!(code(KeyValue::Named(NamedKeyCode::Tab), 0), Some(0x18A));
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::End), 0),
        Some(0x18B),
        "Copy"
    );
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::PageDown), 0),
        Some(0x19E)
    );
    assert_eq!(
        code(KeyValue::Named(NamedKeyCode::PageUp), MOD_CTRL),
        Some(0x1BF)
    );
    assert_eq!(code(KeyValue::Named(NamedKeyCode::Enter), 0), Some(0x0D));
    assert_eq!(code(KeyValue::Named(NamedKeyCode::Delete), 0), Some(0x7F));
    let released = KeyInput::Released {
        key: Some(KeyValue::Char('a')),
        modifiers: tairix_abi::input::Modifiers::from_bits(0).expect("none"),
        physical: PhysicalKey::A,
    };
    assert_eq!(
        wimp_code(&released),
        None,
        "a key gives its code going down"
    );
}

#[test]
fn the_pointer_over_a_wimp_window_carries_its_buttons_and_its_going_lets_them_go() {
    let mut held = Held::default();
    let window = 0x2015_1099;
    let over =
        |held: &mut Held, action| held.over_window(ButtonOrder::Roles, window, (3, 4), action);
    assert_eq!(
        over(
            &mut held,
            PointerAction::Pressed(PointerButtonCode::Primary)
        ),
        InputEvent::Over {
            window,
            x: 3,
            y: 4,
            buttons: buttons::SELECT,
        }
    );
    assert_eq!(
        over(&mut held, PointerAction::Moved),
        InputEvent::Over {
            window,
            x: 3,
            y: 4,
            buttons: buttons::SELECT,
        },
        "still held"
    );
    assert_eq!(
        over(&mut held, PointerAction::Cancelled),
        InputEvent::Left { window }
    );
    assert_eq!(held.buttons(), 0, "let go, not released over it");
}

/// What `held` says of `event` of a window of the desktop's: each key it
/// has pressed or let go.
fn followed(held: &mut Held, event: WindowEvent) -> Vec<(u32, bool)> {
    let mut told = Vec::new();
    held.follow(&event, &mut |event| match event {
        InputEvent::Transition { key, down } => told.push((key, down)),
        other => panic!("no key of its: {other:?}"),
    });
    told
}

fn key_event(physical: PhysicalKey, press: bool, held: u16) -> WindowEvent {
    let modifiers = Modifiers::from_bits(held).unwrap();
    let key = if press {
        KeyInput::Pressed {
            key: None,
            modifiers,
            physical,
        }
    } else {
        KeyInput::Released {
            key: None,
            modifiers,
            physical,
        }
    };
    WindowEvent::Key { window_id: 1, key }
}

fn pointer_event(held: u16) -> WindowEvent {
    WindowEvent::Pointer {
        window_id: 1,
        x: 0,
        y: 0,
        action: PointerAction::Moved,
        modifiers: Modifiers::from_bits(held).unwrap(),
        at_ns: 0,
    }
}

#[test]
fn the_desktop_s_keys_held_are_told_as_each_goes_down_and_comes_up() {
    let mut held = Held::default();
    let number = |key| low_level(key).unwrap();
    let (right, a) = (PhysicalKey::RIGHT_SHIFT, PhysicalKey::A);
    assert_eq!(
        followed(&mut held, key_event(right, true, MOD_SHIFT)),
        [(number(right), true)],
        "the Shift it is, and no other"
    );
    assert_eq!(
        followed(&mut held, key_event(a, true, MOD_SHIFT)),
        [(number(a), true)]
    );
    assert_eq!(
        followed(&mut held, key_event(a, true, MOD_SHIFT)),
        [],
        "a repeat"
    );
    assert_eq!(
        followed(&mut held, key_event(right, false, 0)),
        [(number(right), false)]
    );
    assert_eq!(
        followed(&mut held, key_event(a, false, 0)),
        [(number(a), false)]
    );
}

/// A window without the keyboard is told no key, only the modifiers the
/// pointer came with.
#[test]
fn the_pointer_tells_the_modifiers_it_came_with() {
    let mut held = Held::default();
    let number = |key| low_level(key).unwrap();
    let [shift, ctrl, alt] = [
        PhysicalKey::LEFT_SHIFT,
        PhysicalKey::LEFT_CTRL,
        PhysicalKey::LEFT_ALT,
    ]
    .map(number);
    assert_eq!(followed(&mut held, pointer_event(0)), []);
    assert_eq!(
        followed(&mut held, pointer_event(MOD_SHIFT | MOD_ALT)),
        [(shift, true), (alt, true)]
    );
    assert_eq!(followed(&mut held, pointer_event(MOD_SHIFT | MOD_ALT)), []);
    assert_eq!(
        followed(&mut held, pointer_event(MOD_CTRL)),
        [(shift, false), (ctrl, true), (alt, false)]
    );
}

#[test]
fn a_modifier_let_go_unseen_lets_go_of_every_key_that_is_it() {
    let mut held = Held::default();
    for key in [PhysicalKey::LEFT_CTRL, PhysicalKey::RIGHT_CTRL] {
        followed(&mut held, key_event(key, true, MOD_CTRL));
    }
    let released = followed(&mut held, pointer_event(0));
    assert_eq!(released.len(), 2, "{released:?}");
    assert!(released.iter().all(|&(_, down)| !down));
}

#[test]
fn the_keyboard_leaving_lets_go_of_the_desktop_s_keys() {
    let mut held = Held::default();
    let focus = |focused| WindowEvent::Focus {
        window_id: 1,
        focused,
    };
    followed(&mut held, key_event(PhysicalKey::A, true, 0));
    held.button(ButtonOrder::Roles, PointerButtonCode::Primary, true);
    assert_eq!(followed(&mut held, focus(true)), []);
    assert_eq!(
        followed(&mut held, focus(false)),
        [(low_level(PhysicalKey::A).unwrap(), false)]
    );
    assert_ne!(held.buttons(), 0, "a button is the pointer's");
}
