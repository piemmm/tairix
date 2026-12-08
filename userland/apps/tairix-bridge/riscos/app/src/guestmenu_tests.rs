use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{
    AppMenu, AppMenuItemId, AppMenuMark, AppMenuRowView, MenuChild, MenuOutcome, MenuOwner,
    MenuRefusal, WindowEvent, APP_MENU_MAX_ROWS,
};
use tairix_abi::Errno;
use tairix_fuzzseed::meter::refusing_after;
use tairix_riscos_kernel::desktop::menu::{
    MenuPlateView, MenuRowMarks, MenuRowView, MenuTree, MENU_DEPTH_MOST, MENU_ROWS_MOST,
};
use tairix_riscos_kernel::desktop::wimp::handle::BAR_LEFT;
use tairix_riscos_session::protocol::{MenuAnswered, MenuPath, MenuShown};

use super::{field_id, place_of, row_id, Anchoring, Clicked, Desk, GuestMenu, Refused, Unfollowed};

const OWNER: MenuOwner = MenuOwner::Slot(9);

#[derive(Clone, Debug, PartialEq)]
enum Call {
    Open(Anchoring, AppMenu),
    Restate(u32, AppMenu),
    Give(AppMenuItemId, MenuChild),
    End(u64),
    AskText(u64),
}

/// The desktop as the tests see it: each call recorded, opens numbered from
/// 100, and the Wimp windows it shows.
#[derive(Default)]
struct Recorded {
    calls: Vec<Call>,
    opened: u64,
    refuse: bool,
    windows: Vec<(u32, u64)>,
}

impl Desk for Recorded {
    fn open(&mut self, anchoring: Anchoring, menu: &AppMenu) -> Result<(MenuOwner, u64), Errno> {
        if self.refuse {
            return Err(Errno::NotFound);
        }
        self.calls.push(Call::Open(anchoring, *menu));
        self.opened += 1;
        Ok((OWNER, 99 + self.opened))
    }

    fn restate(
        &mut self,
        _: MenuOwner,
        _: u64,
        revision: u32,
        menu: &AppMenu,
    ) -> Result<(), Errno> {
        self.calls.push(Call::Restate(revision, *menu));
        Ok(())
    }

    fn give(
        &mut self,
        _: MenuOwner,
        (_, item): (u64, AppMenuItemId),
        child: &MenuChild,
    ) -> Result<(), Errno> {
        self.calls.push(Call::Give(item, *child));
        Ok(())
    }

    fn end(&mut self, _: MenuOwner, open_id: u64) -> Result<(), Errno> {
        self.calls.push(Call::End(open_id));
        Ok(())
    }

    fn ask_text(&mut self, _: MenuOwner, open_id: u64) -> Result<(), Errno> {
        self.calls.push(Call::AskText(open_id));
        Ok(())
    }

    fn window_of(&self, window: u32) -> Option<u64> {
        self.windows
            .iter()
            .find_map(|&(shown, id)| (shown == window).then_some(id))
    }
}

fn row(text: &'static [u8], marks: MenuRowMarks) -> MenuRowView<'static> {
    MenuRowView {
        text,
        marks,
        writable: None,
    }
}

const ROOT: [MenuRowView<'static>; 2] = [
    MenuRowView {
        text: b"Info",
        marks: MenuRowMarks::CHILD.with(MenuRowMarks::DOTTED, true),
        writable: None,
    },
    MenuRowView {
        text: b"Quit",
        marks: MenuRowMarks::TICKED,
        writable: None,
    },
];

const CHILD: [MenuRowView<'static>; 1] = [MenuRowView {
    text: b"Deeper",
    marks: MenuRowMarks::CHILD,
    writable: None,
}];

fn rows<'a>(
    title: &'a [u8],
    rows: &'a [MenuRowView<'a>],
    reached: Option<u32>,
) -> MenuPlateView<'a> {
    MenuPlateView::Rows {
        title,
        rows,
        reached,
    }
}

/// A tree of opening `serial` from a Menu click on icon-bar icon 3.
fn tree(serial: u32, plates: &[MenuPlateView<'_>]) -> Vec<u8> {
    let tree = MenuTree {
        serial,
        at: [100, 900],
        from: Some((BAR_LEFT, 3)),
        closing: false,
        plates,
    };
    let mut bytes = Vec::new();
    MenuShown::encode(&tree, &mut bytes).expect("carried");
    bytes
}

/// `bytes` told and settled: the answers given, and what settling said.
fn settled(
    menu: &mut GuestMenu,
    desk: &mut Recorded,
    bytes: &[u8],
) -> (Vec<MenuAnswered>, Result<(), Unfollowed>) {
    menu.told(1, MenuShown::of(bytes).expect("a tree"))
        .expect("memory");
    let mut answers = Vec::new();
    let settled = menu.settle(desk, &mut |answered| answers.push(answered));
    (answers, settled)
}

fn event(menu: &mut GuestMenu, desk: &mut Recorded, event: &WindowEvent) -> Vec<MenuAnswered> {
    let mut answers = Vec::new();
    assert!(menu.event(event, desk, &mut |answered| answers.push(answered)));
    answers
}

fn id(depth: usize, row: usize) -> AppMenuItemId {
    row_id(depth, row).expect("an id")
}

fn path(rows: &[u32]) -> MenuPath {
    MenuPath::of(rows).expect("a path")
}

/// Each row of `menu` as its label, whether it gives its child, its mark,
/// whether it is enabled and repeatable, and its field's id; a rule as "-".
fn shape(menu: &AppMenu) -> Vec<(String, bool, AppMenuMark, bool, bool, Option<u16>)> {
    menu.rows()
        .map(|(row, _)| match row {
            AppMenuRowView::Item(item) => (
                String::from(item.label),
                item.gives_child,
                item.mark,
                item.enabled,
                item.repeatable,
                item.entry.map(|entry| entry.id.get()),
            ),
            _ => (
                String::from("-"),
                false,
                AppMenuMark::None,
                false,
                false,
                None,
            ),
        })
        .collect()
}

#[test]
fn a_tree_from_the_bar_opens_its_chain_at_the_icon_and_shows_its_rows_as_the_guest_has_them() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let bytes = tree(7, &[rows(b"Calc", &ROOT, None)]);
    assert_eq!(settled(&mut menu, &mut desk, &bytes), (vec![], Ok(())));
    let [Call::Open(anchoring, root)] = desk.calls.as_slice() else {
        panic!("one chain opened: {:?}", desk.calls);
    };
    assert_eq!(
        *anchoring,
        Anchoring {
            context: 1,
            at: [100, 900],
            clicked: Clicked::Bar(3)
        },
        "at its icon"
    );
    assert_eq!(root.title(), "Calc");
    assert_eq!(
        shape(root),
        [
            (
                String::from("Info"),
                true,
                AppMenuMark::None,
                true,
                true,
                None
            ),
            (
                String::from("-"),
                false,
                AppMenuMark::None,
                false,
                false,
                None
            ),
            (
                String::from("Quit"),
                false,
                AppMenuMark::Check,
                true,
                true,
                None
            ),
        ]
    );
    assert!(!root.states_every_function(), "a guest's rows state none");
    let (_, settled) = settled(&mut menu, &mut desk, &bytes);
    assert_eq!(
        (desk.calls.len(), settled),
        (1, Ok(())),
        "the same tree again"
    );
}

#[test]
fn a_choice_is_answered_by_its_place_with_adjust_kept_up_and_select_closing() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let chosen = WindowEvent::MenuChosen {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 1),
    };
    assert_eq!(
        event(&mut menu, &mut desk, &chosen),
        [MenuAnswered::Chosen {
            serial: 7,
            path: path(&[1]),
            adjust: true,
            text: None
        }]
    );
    let closed = WindowEvent::MenuClosed {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        outcome: MenuOutcome::Chosen(id(0, 1)),
    };
    assert_eq!(
        event(&mut menu, &mut desk, &closed),
        [MenuAnswered::Chosen {
            serial: 7,
            path: path(&[1]),
            adjust: false,
            text: None
        }]
    );
    let mut none = Vec::new();
    assert!(
        !menu.event(&closed, &mut desk, &mut |answered| none.push(answered)),
        "a chain closed answers nothing more"
    );
    let other = WindowEvent::MenuClosed {
        owner: MenuOwner::Window(4),
        open_id: 100,
        revision: 0,
        outcome: MenuOutcome::Dismissed,
    };
    assert!(!menu.event(&other, &mut desk, &mut |answered| none.push(answered)));
    assert!(none.is_empty());
}

#[test]
fn a_row_reached_asks_the_wimp_for_its_child_which_is_given_the_row_and_let_go_with_it() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let wanted = WindowEvent::MenuChildWanted {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    assert_eq!(
        event(&mut menu, &mut desk, &wanted),
        [MenuAnswered::Reached {
            serial: 7,
            path: path(&[0])
        }]
    );
    let deeper = tree(
        7,
        &[rows(b"Calc", &ROOT, Some(0)), rows(b"More", &CHILD, None)],
    );
    assert_eq!(settled(&mut menu, &mut desk, &deeper), (vec![], Ok(())));
    let Some(Call::Give(item, MenuChild::Rows(child))) = desk.calls.last() else {
        panic!("its child given: {:?}", desk.calls);
    };
    assert_eq!(*item, id(0, 0));
    assert_eq!(child.title(), "More");
    assert_eq!(
        shape(child),
        [(
            String::from("Deeper"),
            true,
            AppMenuMark::None,
            true,
            true,
            None
        )]
    );
    let given = desk.calls.len();
    let _ = settled(&mut menu, &mut desk, &deeper);
    assert_eq!(desk.calls.len(), given, "given once");
    let chosen = WindowEvent::MenuClosed {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        outcome: MenuOutcome::Chosen(id(1, 0)),
    };
    let left = WindowEvent::MenuChildLeft {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    assert_eq!(
        event(&mut menu, &mut desk, &left),
        [MenuAnswered::Left {
            serial: 7,
            path: path(&[0])
        }]
    );
    assert_eq!(
        event(&mut menu, &mut desk, &chosen),
        [],
        "a row on a plate let go names nothing"
    );
}

#[test]
fn a_plate_the_wimp_shows_unasked_is_not_given_and_one_past_a_fresh_chain_is_let_go() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let deeper = tree(
        7,
        &[rows(b"Calc", &ROOT, Some(0)), rows(b"More", &CHILD, None)],
    );
    let (answers, _) = settled(&mut menu, &mut desk, &deeper);
    assert_eq!(
        answers,
        [MenuAnswered::Left {
            serial: 7,
            path: path(&[0])
        }],
        "the chain shows the root alone"
    );
    let _ = settled(&mut menu, &mut desk, &deeper);
    assert!(
        !desk.calls.iter().any(|call| matches!(call, Call::Give(..))),
        "never asked for: {:?}",
        desk.calls
    );
}

#[test]
fn a_dialogue_box_under_a_row_is_lent_as_the_window_showing_it() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    desk.windows.push((0x3F01, 77));
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let wanted = WindowEvent::MenuChildWanted {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    let _ = event(&mut menu, &mut desk, &wanted);
    let boxed = tree(
        7,
        &[rows(b"Calc", &ROOT, Some(0)), MenuPlateView::Window(0x3F01)],
    );
    let _ = settled(&mut menu, &mut desk, &boxed);
    assert_eq!(
        desk.calls.last(),
        Some(&Call::Give(id(0, 0), MenuChild::Window(77)))
    );
    assert_eq!(menu.lent(), Some(0x3F01));
}

#[test]
fn a_tree_made_again_restates_its_root_where_it_changed() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let unticked = [ROOT[0], row(b"Quit", MenuRowMarks::default())];
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &unticked, None)]),
    );
    let Some(Call::Restate(revision, root)) = desk.calls.last() else {
        panic!("restated: {:?}", desk.calls);
    };
    assert_eq!(*revision, 1);
    assert_eq!(shape(root)[2].2, AppMenuMark::None);
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &unticked, None)]),
    );
    assert_eq!(desk.calls.len(), 2, "unchanged");
}

#[test]
fn a_tree_gone_ends_its_chain_and_another_opening_replaces_it() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(8, &[rows(b"Other", &CHILD, None)]),
    );
    assert!(matches!(
        desk.calls.as_slice(),
        [Call::Open(..), Call::End(100), Call::Open(..)]
    ));
    menu.gone();
    let mut answers = Vec::new();
    assert_eq!(menu.settle(&mut desk, &mut |a| answers.push(a)), Ok(()));
    assert_eq!(desk.calls.last(), Some(&Call::End(101)));
    assert!(answers.is_empty());
    let dismissed = WindowEvent::MenuClosed {
        owner: OWNER,
        open_id: 101,
        revision: 0,
        outcome: MenuOutcome::Dismissed,
    };
    assert!(
        !menu.event(&dismissed, &mut desk, &mut |a| answers.push(a)),
        "the end it asked for answers nothing"
    );
}

#[test]
fn a_dismissal_or_a_refusal_closes_the_tree_and_a_chain_that_cannot_open_dismisses_it() {
    for outcome in [
        MenuOutcome::Dismissed,
        MenuOutcome::Refused(MenuRefusal::SeatBusy),
    ] {
        let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
        let _ = settled(
            &mut menu,
            &mut desk,
            &tree(7, &[rows(b"Calc", &ROOT, None)]),
        );
        let closed = WindowEvent::MenuClosed {
            owner: OWNER,
            open_id: 100,
            revision: 0,
            outcome,
        };
        assert_eq!(
            event(&mut menu, &mut desk, &closed),
            [MenuAnswered::Dismissed { serial: 7 }]
        );
    }
    let (mut menu, mut desk) = (
        GuestMenu::default(),
        Recorded {
            refuse: true,
            ..Recorded::default()
        },
    );
    assert_eq!(
        settled(
            &mut menu,
            &mut desk,
            &tree(7, &[rows(b"Calc", &ROOT, None)])
        ),
        (
            vec![MenuAnswered::Dismissed { serial: 7 }],
            Err(Unfollowed::Unopened(Errno::NotFound))
        )
    );
}

#[test]
fn a_writable_row_is_a_field_whose_text_goes_with_its_choice_in_the_guest_s_alphabet() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let named = [MenuRowView {
        text: b"Name",
        marks: MenuRowMarks::default(),
        writable: Some(12),
    }];
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Save", &named, None)]),
    );
    let Some(Call::Open(_, root)) = desk.calls.first() else {
        panic!("opened");
    };
    let field = field_id(0, 0).expect("a field");
    assert_eq!(shape(root)[0].5, Some(field.get()));
    let entered = WindowEvent::MenuClosed {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        outcome: MenuOutcome::Entered(field),
    };
    assert_eq!(event(&mut menu, &mut desk, &entered), []);
    assert_eq!(desk.calls.last(), Some(&Call::AskText(100)));
    let mut answers = Vec::new();
    assert!(!menu.text(OWNER, 101, Some("x"), &mut |a| answers.push(a)));
    assert!(
        menu.text(OWNER, 100, Some("Caf\u{e9}\u{263a}\t!"), &mut |a| answers
            .push(a))
    );
    let [MenuAnswered::Chosen {
        serial: 7,
        path: chosen,
        adjust: false,
        text: Some(text),
    }] = answers.as_slice()
    else {
        panic!("the choice with its text: {answers:?}");
    };
    assert_eq!(chosen.rows(), [0]);
    assert_eq!(text.as_bytes(), b"Caf\xE9?!");
}

#[test]
fn a_plate_past_what_the_chain_shows_is_cut_and_said_once_an_opening() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let long = vec![row(b"Row", MenuRowMarks::DOTTED); APP_MENU_MAX_ROWS + 8];
    let bytes = tree(7, &[rows(b"Fonts", &long, None)]);
    assert_eq!(
        settled(&mut menu, &mut desk, &bytes).1,
        Err(Unfollowed::Cut)
    );
    let Some(Call::Open(_, root)) = desk.calls.first() else {
        panic!("opened");
    };
    assert_eq!(root.len(), APP_MENU_MAX_ROWS, "as many as a plate shows");
    assert!(
        shape(root).iter().all(|row| row.0 == "Row"),
        "rows before the rules between them"
    );
    let mut fewer = long.clone();
    fewer.pop();
    assert_eq!(
        settled(
            &mut menu,
            &mut desk,
            &tree(7, &[rows(b"Fonts", &fewer, None)])
        )
        .1,
        Ok(()),
        "said once"
    );
}

#[test]
fn a_dialogue_box_opened_as_a_tree_is_dismissed_as_it_loses_the_focus() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(&mut menu, &mut desk, &tree(7, &[MenuPlateView::Window(5)]));
    assert!(desk.calls.is_empty(), "no chain");
    assert_eq!(menu.dialogue(), Some(5));
    let mut answers = Vec::new();
    menu.dialogue_left(6, &mut |a| answers.push(a));
    assert!(answers.is_empty());
    menu.dialogue_left(5, &mut |a| answers.push(a));
    menu.dialogue_left(5, &mut |a| answers.push(a));
    assert_eq!(answers, [MenuAnswered::Dismissed { serial: 7 }]);
    assert_eq!(menu.dialogue(), None);
}

#[test]
fn a_child_the_guest_no_longer_shows_is_asked_for_again_or_let_go_with_its_row_s() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let wanted = WindowEvent::MenuChildWanted {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    let _ = event(&mut menu, &mut desk, &wanted);
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(
            7,
            &[rows(b"Calc", &ROOT, Some(0)), rows(b"More", &CHILD, None)],
        ),
    );
    let (answers, _) = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    assert_eq!(
        answers,
        [MenuAnswered::Reached {
            serial: 7,
            path: path(&[0])
        }],
        "its row still has a child"
    );
    let childless = [row(b"Info", MenuRowMarks::default()), ROOT[1]];
    let (answers, _) = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &childless, None)]),
    );
    assert!(answers.is_empty(), "let go with its row's: {answers:?}");
    assert!(matches!(desk.calls.last(), Some(Call::Restate(..))));
    let chosen = WindowEvent::MenuChosen {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(1, 0),
    };
    assert_eq!(
        event(&mut menu, &mut desk, &chosen),
        [],
        "its rows name nothing"
    );
}

#[test]
fn every_place_has_its_own_ids_which_name_it_back() {
    let mut seen = Vec::new();
    for depth in 0..MENU_DEPTH_MOST {
        for row in 0..MENU_ROWS_MOST {
            let (item, field) = (id(depth, row), field_id(depth, row).expect("a field"));
            let place = Some((depth, u32::try_from(row).expect("small")));
            assert_eq!((place_of(item), place_of(field)), (place, place));
            seen.extend([item.get(), field.get()]);
        }
    }
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 2 * MENU_DEPTH_MOST * MENU_ROWS_MOST);
    assert_eq!(row_id(MENU_DEPTH_MOST, 0).map(place_of), Some(None));
}

#[test]
fn a_refused_opening_closes_the_tree_a_refused_gift_lets_its_plate_go_and_a_refused_restate_is_asked_again(
) {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let root = tree(7, &[rows(b"Calc", &ROOT, None)]);
    let _ = settled(&mut menu, &mut desk, &root);
    let mut answers = Vec::new();
    assert!(
        !menu.refused(5, Refused::Open, &mut |a| answers.push(a)),
        "not its"
    );
    let wanted = WindowEvent::MenuChildWanted {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    let _ = event(&mut menu, &mut desk, &wanted);
    let deeper = tree(
        7,
        &[rows(b"Calc", &ROOT, Some(0)), rows(b"More", &CHILD, None)],
    );
    let _ = settled(&mut menu, &mut desk, &deeper);
    assert!(menu.refused(100, Refused::Give, &mut |a| answers.push(a)));
    let chosen = WindowEvent::MenuChosen {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(1, 0),
    };
    assert_eq!(event(&mut menu, &mut desk, &chosen), [], "its plate let go");
    let unticked = [ROOT[0], row(b"Quit", MenuRowMarks::default())];
    let changed = tree(7, &[rows(b"Calc", &unticked, None)]);
    let _ = settled(&mut menu, &mut desk, &changed);
    let restates = |desk: &Recorded| {
        desk.calls
            .iter()
            .filter(|call| matches!(call, Call::Restate(..)))
            .count()
    };
    assert_eq!(restates(&desk), 1);
    assert!(menu.refused(100, Refused::Restate, &mut |a| answers.push(a)));
    let _ = settled(&mut menu, &mut desk, &changed);
    assert_eq!(restates(&desk), 2, "asked again");
    assert!(menu.refused(100, Refused::Open, &mut |a| answers.push(a)));
    assert_eq!(answers, [MenuAnswered::Dismissed { serial: 7 }]);
    assert!(
        !menu.refused(100, Refused::End, &mut |a| answers.push(a)),
        "none up"
    );
}

#[test]
fn a_dialogue_box_no_window_shows_yet_is_given_once_one_does() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let _ = settled(
        &mut menu,
        &mut desk,
        &tree(7, &[rows(b"Calc", &ROOT, None)]),
    );
    let wanted = WindowEvent::MenuChildWanted {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        item: id(0, 0),
    };
    let _ = event(&mut menu, &mut desk, &wanted);
    let boxed = tree(
        7,
        &[rows(b"Calc", &ROOT, Some(0)), MenuPlateView::Window(0x3F01)],
    );
    let _ = settled(&mut menu, &mut desk, &boxed);
    assert!(
        !matches!(desk.calls.last(), Some(Call::Give(..))),
        "no window yet"
    );
    desk.windows.push((0x3F01, 77));
    let mut answers = Vec::new();
    assert_eq!(menu.settle(&mut desk, &mut |a| answers.push(a)), Ok(()));
    assert_eq!(
        desk.calls.last(),
        Some(&Call::Give(id(0, 0), MenuChild::Window(77))),
        "followed again, untold"
    );
    let given = desk.calls.len();
    assert_eq!(menu.settle(&mut desk, &mut |a| answers.push(a)), Ok(()));
    assert_eq!(desk.calls.len(), given, "and then left alone");
}

#[test]
fn a_tree_there_is_no_room_to_keep_leaves_the_one_followed() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let followed = tree(7, &[rows(b"Calc", &ROOT, None)]);
    let _ = settled(&mut menu, &mut desk, &followed);
    let long = vec![row(b"Row", MenuRowMarks::default()); 30];
    let longer = tree(8, &[rows(b"Fonts", &long, None)]);
    let shown = MenuShown::of(&longer).expect("a tree");
    assert_eq!(
        refusing_after(0, || menu.told(1, shown)),
        Err(Unfollowed::NoMemory)
    );
    assert_eq!(menu.told.as_slice(), followed.as_slice(), "kept");
    let calls = desk.calls.len();
    let mut answers = Vec::new();
    assert_eq!(menu.settle(&mut desk, &mut |a| answers.push(a)), Ok(()));
    assert_eq!(
        (desk.calls.len(), answers.len()),
        (calls, 0),
        "nothing owed"
    );
}

/// A tree chosen from stays open until its task polls; told again in that
/// time it opens no chain, since the choice already closed the one showing
/// it, but made again by its task it opens one anew.
#[test]
fn a_tree_chosen_from_opens_no_chain_again_until_its_task_makes_it_again() {
    let (mut menu, mut desk) = (GuestMenu::default(), Recorded::default());
    let plates = [rows(b"Calc", &ROOT, None)];
    let _ = settled(&mut menu, &mut desk, &tree(7, &plates));
    let chosen = WindowEvent::MenuClosed {
        owner: OWNER,
        open_id: 100,
        revision: 0,
        outcome: MenuOutcome::Chosen(id(0, 1)),
    };
    let _ = event(&mut menu, &mut desk, &chosen);
    desk.calls.clear();
    let closing = {
        let tree = MenuTree {
            serial: 7,
            at: [100, 900],
            from: Some((BAR_LEFT, 3)),
            closing: true,
            plates: &[rows(b"Calc", &ROOT, Some(1))],
        };
        let mut bytes = Vec::new();
        MenuShown::encode(&tree, &mut bytes).expect("carried");
        bytes
    };
    assert_eq!(settled(&mut menu, &mut desk, &closing), (vec![], Ok(())));
    assert!(desk.calls.is_empty(), "no chain opened: {:?}", desk.calls);
    let _ = settled(&mut menu, &mut desk, &tree(7, &plates));
    assert!(
        matches!(desk.calls.as_slice(), [Call::Open(..)]),
        "made again, it opens: {:?}",
        desk.calls
    );
}
