use super::*;
use crate::window_ipc::{
    AppMenuEntry, AppMenuEntryText, AppMenuItem, AppMenuLabel, AppMenuRow, AppMenuRowView,
    AppMenuSymbol, MenuOutcome, WindowRequest, APP_MENU_ROW_MORE_OFFSET, APP_MENU_ROW_WIRE_LEN,
    TITLED_MENU_ROWS,
};

/// A request as a caller sends it.
#[derive(Clone, Copy)]
struct Frame {
    bytes: [u8; WindowRequest::MAX_WIRE_LEN],
    len: usize,
}

impl core::ops::Deref for Frame {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl core::ops::DerefMut for Frame {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes[..self.len]
    }
}

fn encoded(request: &WindowRequest) -> Frame {
    let mut bytes = [0; WindowRequest::MAX_WIRE_LEN];
    let len = request.encode(&mut bytes).expect("encodable");
    Frame { bytes, len }
}

fn id(raw: u16) -> AppMenuItemId {
    AppMenuItemId::new(raw).expect("an id")
}

fn label(text: &str) -> AppMenuLabel {
    AppMenuLabel::new(text).expect("a label")
}

/// A guest's plate: a row stating no function that gives its child, and one
/// that states its own.
fn guest_rows() -> AppMenu {
    let mut menu = AppMenu::titled(label("SciCalc"));
    menu.push(AppMenuRow::Item(
        AppMenuItem::unstated(id(1), label("Info")).giving_its_child(),
    ))
    .expect("room");
    menu.push(AppMenuRow::Item(AppMenuItem::new(
        id(2),
        label("Quit"),
        AppMenuSymbol::Quit,
    )))
    .expect("room");
    menu
}

fn region() -> WindowRegion {
    WindowRegion::new(-12, 40, 96, 20).expect("a region")
}

/// Every request naming a chain, in each of its forms, handed in turn to
/// `each`: one at a time, as a request is the size of the menu it carries.
fn each_request(mut each: impl FnMut(WindowRequest)) {
    let window = MenuOwner::Window(3);
    let slot = MenuOwner::Slot(0x0003_0000_0001);
    let menu = guest_rows();
    each(WindowRequest::OpenMenu {
        anchor: MenuAnchor::Window {
            window_id: 3,
            region: region(),
        },
        open_id: 9,
        menu,
    });
    each(WindowRequest::OpenMenu {
        anchor: MenuAnchor::Slot { slot_id: slot.id() },
        open_id: 9,
        menu,
    });
    each(WindowRequest::RestateMenu {
        owner: window,
        open_id: 9,
        revision: 4,
        menu,
    });
    each(WindowRequest::RestateMenu {
        owner: slot,
        open_id: 9,
        revision: 4,
        menu,
    });
    each(WindowRequest::TakeMenuText {
        owner: window,
        open_id: 9,
    });
    each(WindowRequest::TakeMenuText {
        owner: slot,
        open_id: 9,
    });
    each(WindowRequest::GiveMenuChild {
        owner: window,
        open_id: 9,
        item: id(1),
        child: MenuChild::Rows(menu),
    });
    each(WindowRequest::GiveMenuChild {
        owner: slot,
        open_id: 9,
        item: id(1),
        child: MenuChild::Rows(menu),
    });
    each(WindowRequest::GiveMenuChild {
        owner: window,
        open_id: 9,
        item: id(1),
        child: MenuChild::Window(7),
    });
    each(WindowRequest::GiveMenuChild {
        owner: slot,
        open_id: 9,
        item: id(1),
        child: MenuChild::Window(7),
    });
    each(WindowRequest::EndMenu {
        owner: window,
        open_id: 9,
    });
    each(WindowRequest::EndMenu {
        owner: slot,
        open_id: 9,
    });
}

#[test]
fn every_form_of_a_request_naming_a_chain_round_trips() {
    each_request(|request| {
        let frame = encoded(&request);
        assert_eq!(frame.len(), request.wire_len(), "{request:?}");
        assert_eq!(WindowRequest::from_bytes(&frame), Ok(request));
    });
}

#[test]
fn a_frame_cut_short_anywhere_or_carrying_a_byte_more_is_refused() {
    each_request(|request| {
        let frame = encoded(&request);
        for len in 0..frame.len() {
            assert!(
                WindowRequest::from_bytes(&frame[..len]).is_err(),
                "{request:?} cut to {len}"
            );
        }
        let mut longer = frame;
        longer.len += 1;
        assert!(
            WindowRequest::from_bytes(&longer).is_err(),
            "{request:?} +1"
        );
    });
}

#[test]
fn no_owner_open_row_or_window_is_zero_and_a_childs_kind_is_rows_or_a_window() {
    each_request(|request| {
        let good = encoded(&request);
        for (at, what) in [(8, "owner"), (16, "open")] {
            let mut zero = good;
            put_u64(&mut zero, at, 0);
            assert_eq!(
                WindowRequest::from_bytes(&zero),
                Err(Errno::OutOfRange),
                "{request:?}: no {what}"
            );
        }
    });
    let window = encoded(&WindowRequest::GiveMenuChild {
        owner: MenuOwner::Window(3),
        open_id: 9,
        item: id(1),
        child: MenuChild::Window(7),
    });
    let mut no_row = window;
    put_u16(&mut no_row, GIVE_ITEM_OFFSET, 0);
    assert_eq!(WindowRequest::from_bytes(&no_row), Err(Errno::OutOfRange));
    let mut no_window = window;
    put_u64(&mut no_window, GIVE_CHILD_OFFSET, 0);
    assert_eq!(
        WindowRequest::from_bytes(&no_window),
        Err(Errno::OutOfRange)
    );
    for kind in [0, 3, 0xFF] {
        let mut unknown = window;
        unknown[GIVE_KIND_OFFSET] = kind;
        assert_eq!(
            WindowRequest::from_bytes(&unknown),
            Err(Errno::OutOfRange),
            "{kind}"
        );
    }
    let mut reserved = window;
    reserved[GIVE_KIND_OFFSET + 1] = 1;
    assert_eq!(WindowRequest::from_bytes(&reserved), Err(Errno::BadMagic));
}

#[test]
fn a_gift_of_no_rows_is_not_encoded() {
    let mut out = [0; WindowRequest::MAX_WIRE_LEN];
    let empty = WindowRequest::GiveMenuChild {
        owner: MenuOwner::Slot(5),
        open_id: 9,
        item: id(1),
        child: MenuChild::Rows(AppMenu::EMPTY),
    };
    assert_eq!(empty.encode(&mut out), Err(Errno::OutOfRange));
}

/// Every answer and asking of a chain, for a window and for a slot.
fn events() -> [WindowEvent; 8] {
    let window = MenuOwner::Window(4);
    let slot = MenuOwner::Slot(0x0003_0000_0002);
    let [closed_window, closed_slot] = [window, slot].map(|owner| WindowEvent::MenuClosed {
        owner,
        open_id: 9,
        revision: 2,
        outcome: MenuOutcome::Chosen(id(3)),
    });
    let [chosen_window, chosen_slot] = [window, slot].map(|owner| WindowEvent::MenuChosen {
        owner,
        open_id: 9,
        revision: 2,
        item: id(3),
    });
    let [wanted_window, wanted_slot] = [window, slot].map(|owner| WindowEvent::MenuChildWanted {
        owner,
        open_id: 9,
        revision: 2,
        item: id(1),
    });
    let [left_window, left_slot] = [window, slot].map(|owner| WindowEvent::MenuChildLeft {
        owner,
        open_id: 9,
        revision: 2,
        item: id(1),
    });
    [
        closed_window,
        closed_slot,
        chosen_window,
        chosen_slot,
        wanted_window,
        wanted_slot,
        left_window,
        left_slot,
    ]
}

#[test]
fn every_answer_round_trips_a_windows_addressed_to_it_and_a_slots_to_the_application() {
    for event in events() {
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        let (WindowEvent::MenuClosed { owner, .. }
        | WindowEvent::MenuChosen { owner, .. }
        | WindowEvent::MenuChildWanted { owner, .. }
        | WindowEvent::MenuChildLeft { owner, .. }) = event
        else {
            unreachable!("only answers")
        };
        assert_eq!(event.window_id(), owner.window(), "{event:?}");
        assert_eq!(crate::le::read_u64(&bytes, 8), owner.id());
    }
}

#[test]
fn an_answer_naming_no_owner_open_or_row_or_carrying_spare_bytes_is_refused() {
    for event in events() {
        let good = event.to_le_bytes();
        for at in [8, 16] {
            let mut zero = good;
            put_u64(&mut zero, at, 0);
            assert_eq!(
                WindowEvent::from_bytes(&zero),
                Err(Errno::OutOfRange),
                "{event:?} zero at {at}"
            );
        }
        let end = if matches!(event, WindowEvent::MenuClosed { .. }) {
            MENU_CLOSED_WIRE_END
        } else {
            let mut no_row = good;
            put_u16(&mut no_row, MENU_CHOSEN_ITEM_OFFSET, 0);
            assert_eq!(WindowEvent::from_bytes(&no_row), Err(Errno::OutOfRange));
            MENU_CHOSEN_WIRE_END
        };
        for at in end..WindowEvent::WIRE_LEN {
            let mut spare = good;
            spare[at] = 1;
            assert_eq!(
                WindowEvent::from_bytes(&spare),
                Err(Errno::BadMagic),
                "{event:?} spare byte {at}"
            );
        }
    }
}

#[test]
fn a_row_that_gives_its_child_round_trips_holds_no_field_and_heads_no_plate() {
    let menu = guest_rows();
    let Some((AppMenuRowView::Item(info), None)) = menu.rows().next() else {
        panic!("the row");
    };
    assert!(info.gives_child && info.symbol.is_none());
    let field = AppMenuEntry::new(id(5), AppMenuEntryText::new("x").expect("text"));
    let mut both = AppMenu::EMPTY;
    assert_eq!(
        both.push(AppMenuRow::Item(
            AppMenuItem::new(id(1), label("Save"), AppMenuSymbol::Save)
                .giving_its_child()
                .with_entry(field)
        )),
        Err(Errno::OutOfRange),
        "its child is given, so it holds no field"
    );
    let mut parent = guest_rows();
    assert_eq!(
        parent.push_under(
            AppMenuRow::Item(AppMenuItem::new(id(9), label("Under"), AppMenuSymbol::Open)),
            0
        ),
        Err(Errno::OutOfRange),
        "nothing is filed under a row whose child is given"
    );
    let frame = encoded(&WindowRequest::OpenMenu {
        anchor: MenuAnchor::Slot { slot_id: 5 },
        open_id: 9,
        menu,
    });
    let more_at = |record: usize| {
        OPEN_SLOT_MENU_OFFSET
            + TITLED_MENU_ROWS
            + record * APP_MENU_ROW_WIRE_LEN
            + APP_MENU_ROW_MORE_OFFSET
    };
    for bits in [2, 0x80] {
        let mut unknown = frame;
        unknown[more_at(0)] |= bits;
        assert_eq!(
            WindowRequest::from_bytes(&unknown),
            Err(Errno::OutOfRange),
            "an unknown second flag {bits:#x}"
        );
    }
    let mut asked = frame;
    asked[more_at(1)] = 1;
    let Ok(WindowRequest::OpenMenu { menu, .. }) = WindowRequest::from_bytes(&asked) else {
        panic!("the second row may give its child too");
    };
    assert!(matches!(
        menu.rows().nth(1),
        Some((AppMenuRowView::Item(quit), None)) if quit.gives_child
    ));
}
