//! Every key and every row asks for one thing, and a menu shows what is set.

use alloc::vec::Vec;

use tairix_abi::input::{Modifiers, PhysicalKey};
use tairix_abi::window_ipc::AppMenuRowView;

use super::*;

fn key(physical: PhysicalKey, key: KeyValue, down: bool) -> KeyInput {
    let (key, modifiers) = (Some(key), Modifiers::default());
    if down {
        KeyInput::Pressed {
            key,
            modifiers,
            physical,
        }
    } else {
        KeyInput::Released {
            key,
            modifiers,
            physical,
        }
    }
}

#[test]
fn keys_ask_as_they_go_down_and_not_as_they_come_up() {
    let named = KeyValue::Named;
    let asked = |value, down| Keys::default().take(&key(PhysicalKey::A, value, down));
    for (value, asks) in [
        (KeyValue::Char(' '), Asked::Hold),
        (named(NamedKeyCode::Right), Asked::Skip(SKIP)),
        (named(NamedKeyCode::Left), Asked::Skip(-SKIP)),
        (named(NamedKeyCode::Home), Asked::Restart),
        (named(NamedKeyCode::F11), Asked::FullScreen),
        (named(NamedKeyCode::Escape), Asked::Windowed),
        (KeyValue::Char('f'), Asked::FullScreen),
        (KeyValue::Char('S'), Asked::Statistics),
        (KeyValue::Char('g'), Asked::Grading),
        (KeyValue::Char('u'), Asked::Upscaling),
    ] {
        assert_eq!(asked(value, true), Some(asks), "{value:?}");
        assert_eq!(asked(value, false), None, "{value:?} let go");
    }
    assert_eq!(asked(KeyValue::Char('x'), true), None);
    assert_eq!(asked(named(NamedKeyCode::Tab), true), None);
}

/// Held, a key that turns something over asks once, or it would flicker as fast as keys
/// repeat; one that skips goes on skipping.
#[test]
fn a_key_held_asks_once_unless_it_skips() {
    let mut keys = Keys::default();
    let space = |down| key(PhysicalKey::SPACE, KeyValue::Char(' '), down);
    let right = key(PhysicalKey::A, KeyValue::Named(NamedKeyCode::Right), true);
    assert_eq!(keys.take(&space(true)), Some(Asked::Hold));
    for _ in 0..3 {
        assert_eq!(keys.take(&space(true)), None, "it repeats");
    }
    assert_eq!(keys.take(&space(false)), None);
    assert_eq!(keys.take(&space(true)), Some(Asked::Hold), "pressed again");
    for _ in 0..3 {
        assert_eq!(keys.take(&right), Some(Asked::Skip(SKIP)));
    }
    assert_eq!(keys.take(&space(true)), Some(Asked::Hold), "after another");
    keys.let_go();
    assert_eq!(
        keys.take(&space(true)),
        Some(Asked::Hold),
        "not heard come up"
    );
}

/// The demo's own rows of a declaration where no more than `set` is set.
fn rows(set: Option<Asked>) -> Vec<(AppMenuItemId, AppMenuMark)> {
    let bar = declaration(7, |asks| Some(asks) == set).expect("the fixed rows fit");
    assert_eq!((bar.event_endpoint, bar.click), (7, SLOT_CLICK));
    bar.menu
        .rows()
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Item(item) if item.id.get() != QUIT_ROW => Some((item.id, item.mark)),
            _ => None,
        })
        .collect()
}

#[test]
fn each_row_asks_for_what_it_says() {
    let asks: Vec<_> = rows(None).into_iter().map(|(id, _)| by_row(id)).collect();
    let wanted = [
        Asked::Hold,
        Asked::FullScreen,
        Asked::Statistics,
        Asked::Grading,
        Asked::Upscaling,
    ];
    assert_eq!(asks, wanted.map(Some));
    let id = |raw| AppMenuItemId::new(raw).expect("one is no nought");
    assert_eq!(by_row(id(QUIT_ROW)), Some(Asked::Quit));
    assert_eq!(by_row(id(QUIT_ROW + 6)), None, "a row never declared");
}

#[test]
fn what_is_set_is_ticked_and_nothing_else() {
    let marks = |set| {
        rows(set)
            .into_iter()
            .map(|(_, mark)| mark)
            .collect::<Vec<_>>()
    };
    let (off, on) = (AppMenuMark::None, AppMenuMark::Check);
    assert_eq!(marks(None), [off; 5]);
    for (at, asks) in [
        (0, Asked::Hold),
        (2, Asked::Statistics),
        (3, Asked::Grading),
        (4, Asked::Upscaling),
    ] {
        let mut wanted = [off; 5];
        wanted[at] = on;
        assert_eq!(marks(Some(asks)), wanted, "{asks:?}");
    }
}
