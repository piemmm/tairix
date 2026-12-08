use alloc::vec;
use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::menu::{
    MenuAnswer, MenuPlateView, MenuRowMarks, MenuRowView, MenuTree, MENU_DEPTH_MOST,
    MENU_ROWS_MOST, MENU_TEXT_MOST,
};
use tairix_riscos_kernel::desktop::COORD_MOST;
use tairix_sandbox::wire::{WireError, Writer};

use super::{MenuAnswered, MenuPath, MenuShown, MenuText, ShownPlate, ShownRow};
use crate::protocol::{Command, Event};

const ROWS: [MenuRowView<'static>; 3] = [
    MenuRowView {
        text: b"Info",
        marks: MenuRowMarks::CHILD,
        writable: None,
    },
    MenuRowView {
        text: b"Name \x7F\xA9",
        marks: MenuRowMarks::DOTTED,
        writable: Some(12),
    },
    MenuRowView {
        text: b"Quit",
        marks: MenuRowMarks::TICKED,
        writable: None,
    },
];

/// `bound`, a protocol's small bound, as a wire word.
fn word(bound: usize) -> u32 {
    u32::try_from(bound).expect("a small bound")
}

const CHILD: [MenuRowView<'static>; 1] = [MenuRowView {
    text: b"Shaded",
    marks: MenuRowMarks::SHADED,
    writable: None,
}];

fn tree<'a>(plates: &'a [MenuPlateView<'a>]) -> MenuTree<'a> {
    MenuTree {
        serial: 7,
        at: [600, 800],
        from: Some((u32::MAX - 1, 3)),
        closing: true,
        plates,
    }
}

/// Every plate shown as the shown tree reads it back.
fn plates_of(shown: MenuShown<'_>) -> Vec<(Vec<u8>, Option<u32>, Vec<ShownRow<'_>>)> {
    shown
        .plates()
        .map(|plate| match plate {
            ShownPlate::Rows {
                title,
                reached,
                rows,
            } => (title.to_vec(), reached, rows.iter().collect()),
            ShownPlate::Window(handle) => (handle.to_le_bytes().to_vec(), None, Vec::new()),
        })
        .collect()
}

#[test]
fn a_tree_crosses_as_itself_plate_by_plate_and_row_by_row() {
    let plates = [
        MenuPlateView::Rows {
            title: b"SciCalc",
            rows: &ROWS,
            reached: Some(0),
        },
        MenuPlateView::Rows {
            title: b"",
            rows: &CHILD,
            reached: Some(0),
        },
        MenuPlateView::Window(0x3F01),
    ];
    let mut out = Vec::new();
    let shown = MenuShown::encode(&tree(&plates), &mut out).expect("carried");
    assert_eq!(
        (shown.serial(), shown.at(), shown.from(), shown.closing()),
        (7, [600, 800], Some((u32::MAX - 1, 3)), true)
    );
    let read = plates_of(shown);
    assert_eq!(read.len(), 3);
    assert_eq!(read[0].0, b"SciCalc");
    assert_eq!(read[0].1, Some(0));
    let rows: Vec<_> = read[0]
        .2
        .iter()
        .map(|row| (row.text, row.marks, row.writable))
        .collect();
    let views: Vec<_> = ROWS
        .iter()
        .map(|row| (row.text, row.marks, row.writable))
        .collect();
    assert_eq!(rows, views);
    assert_eq!(read[1].2[0].marks, MenuRowMarks::SHADED);
    assert_eq!(read[2].0, 0x3F01_u32.to_le_bytes());
    let event = Event::Menu { context: 4, shown };
    let mut w = Writer::new();
    event.encode(&mut w);
    let bytes = w.finish();
    assert_eq!(Event::decode(&bytes), Ok(event));
    let mut w = Writer::new();
    Event::MenuGone.encode(&mut w);
    assert_eq!(Event::decode(&w.finish()), Ok(Event::MenuGone));
}

#[test]
fn a_tree_from_no_click_reached_nowhere_crosses_and_keeps_its_buffer() {
    let plates = [MenuPlateView::Rows {
        title: b"T",
        rows: &CHILD,
        reached: None,
    }];
    let mut out = Vec::with_capacity(4096);
    let at = out.as_ptr();
    let shown = MenuShown::encode(
        &MenuTree {
            from: None,
            ..tree(&plates)
        },
        &mut out,
    )
    .expect("carried");
    assert_eq!(shown.from(), None);
    assert_eq!(plates_of(shown)[0].1, None);
    assert_eq!(out.as_ptr(), at, "encoded where the buffer was");
}

fn plate<'a>(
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

/// A tree the Wimp could never show, past any of the protocol's bounds, is
/// not encoded.
#[test]
fn a_tree_past_its_bounds_is_not_encoded() {
    let long = vec![b'a'; MENU_TEXT_MOST + 1];
    let long_row = [MenuRowView {
        text: &long,
        ..CHILD[0]
    }];
    let control_row = [MenuRowView {
        text: b"a\rb",
        ..CHILD[0]
    }];
    let roomy_row = [MenuRowView {
        writable: Some(word(MENU_TEXT_MOST) + 1),
        ..CHILD[0]
    }];
    let many_rows = vec![CHILD[0]; MENU_ROWS_MOST + 1];
    let cases: [Vec<MenuPlateView<'_>>; 12] = [
        vec![],
        vec![plate(b"", &CHILD, Some(0)); MENU_DEPTH_MOST + 1],
        vec![plate(b"", &[], None)],
        vec![plate(b"", &many_rows, None)],
        vec![plate(b"", &long_row, None)],
        vec![plate(b"", &control_row, None)],
        vec![plate(b"", &roomy_row, None)],
        vec![plate(&long, &CHILD, None)],
        vec![plate(b"\x1F", &CHILD, None)],
        vec![plate(b"", &CHILD, Some(1))],
        vec![plate(b"", &CHILD, None), plate(b"", &CHILD, None)],
        vec![MenuPlateView::Window(1), plate(b"", &CHILD, None)],
    ];
    for (n, plates) in cases.iter().enumerate() {
        let mut out = Vec::new();
        assert!(
            MenuShown::encode(&tree(plates), &mut out).is_none(),
            "case {n} encoded"
        );
    }
    let plates = [plate(b"", &CHILD, None)];
    for at in [[COORD_MOST + 1, 0], [0, -COORD_MOST - 1]] {
        let mut out = Vec::new();
        assert!(MenuShown::encode(
            &MenuTree {
                at,
                ..tree(&plates)
            },
            &mut out
        )
        .is_none());
    }
}

#[test]
fn a_tree_read_with_bytes_to_spare_or_short_or_with_a_mark_unknown_is_refused() {
    let plates = [MenuPlateView::Rows {
        title: b"T",
        rows: &ROWS,
        reached: None,
    }];
    let mut out = Vec::new();
    let bytes = MenuShown::encode(&tree(&plates), &mut out)
        .expect("carried")
        .bytes()
        .to_vec();
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(MenuShown::of(&longer), Err(WireError::Malformed));
    for cut in 0..bytes.len() {
        assert!(MenuShown::of(&bytes[..cut]).is_err(), "cut at {cut}");
    }
    // The header: its opening, top left, click flag and click, then whether
    // it closes; then the plates' count, kind, title, reached flag and row,
    // and the rows' count and length, after which the first row's marks.
    let from = 4 + 8;
    let closing = from + 1 + 8;
    let kind_at = closing + 1 + 1;
    let marks = kind_at + 1 + 4 + 1 + 1 + 4 + 2 + 4;
    assert_eq!(bytes[marks], MenuRowMarks::CHILD.bits());
    let mut unknown = bytes.clone();
    unknown[marks] = 0x10;
    assert_eq!(MenuShown::of(&unknown), Err(WireError::Malformed));
    let mut kind = bytes.clone();
    kind[kind_at] = 3;
    assert_eq!(MenuShown::of(&kind), Err(WireError::Malformed));
    let mut flagged = bytes.clone();
    flagged[closing] = 2;
    assert_eq!(
        MenuShown::of(&flagged),
        Err(WireError::Malformed),
        "closing is a flag"
    );
    let mut clicked = bytes;
    clicked[from] = 0;
    assert_eq!(
        MenuShown::of(&clicked),
        Err(WireError::Malformed),
        "a click named where none is said"
    );
}

fn path(rows: &[u32]) -> MenuPath {
    MenuPath::of(rows).expect("a path")
}

fn answers() -> [MenuAnswered; 6] {
    [
        MenuAnswered::Chosen {
            serial: 1,
            path: path(&[2]),
            adjust: false,
            text: None,
        },
        MenuAnswered::Chosen {
            serial: 1,
            path: path(&[0, 1, 2, 3, 4, 5, 6, 255]),
            adjust: true,
            text: Some(MenuText::of(b"x \x7F\xFF").expect("text")),
        },
        MenuAnswered::Chosen {
            serial: 2,
            path: path(&[1]),
            adjust: false,
            text: Some(MenuText::of(&[b'a'; MENU_TEXT_MOST]).expect("text")),
        },
        MenuAnswered::Reached {
            serial: 3,
            path: path(&[0, 4]),
        },
        MenuAnswered::Left {
            serial: 3,
            path: path(&[0]),
        },
        MenuAnswered::Dismissed { serial: u32::MAX },
    ]
}

fn command_bytes(answered: &MenuAnswered) -> Vec<u8> {
    let mut w = Writer::new();
    Command::Menu(*answered).encode(&mut w);
    w.finish()
}

#[test]
fn every_answer_crosses_as_itself_and_is_given_the_wimp_as_it_was_made() {
    for answered in answers() {
        assert_eq!(
            Command::decode(&command_bytes(&answered)),
            Ok(Command::Menu(answered))
        );
    }
    assert_eq!(
        answers()[1].answer(),
        MenuAnswer::Chosen {
            serial: 1,
            path: path(&[0, 1, 2, 3, 4, 5, 6, 255]),
            adjust: true,
            text: Some(b"x \x7F\xFF"),
        }
    );
    assert_eq!(
        answers()[3].answer(),
        MenuAnswer::Reached {
            serial: 3,
            path: path(&[0, 4])
        }
    );
    assert_eq!(
        answers()[4].answer(),
        MenuAnswer::Left {
            serial: 3,
            path: path(&[0])
        }
    );
    assert_eq!(
        answers()[5].answer(),
        MenuAnswer::Dismissed { serial: u32::MAX }
    );
}

#[test]
fn a_choice_with_select_and_a_dismissal_end_the_tree_and_nothing_else_does() {
    let ends: Vec<bool> = answers().iter().map(MenuAnswered::ends).collect();
    assert_eq!(ends, [true, false, true, false, false, true]);
}

#[test]
fn a_path_or_text_past_its_bounds_is_not_made() {
    assert_eq!(MenuPath::of(&[]), None);
    assert_eq!(MenuPath::of(&[0; MENU_DEPTH_MOST + 1]), None);
    assert_eq!(MenuPath::of(&[word(MENU_ROWS_MOST)]), None);
    assert_eq!(path(&[0; MENU_DEPTH_MOST]).rows(), [0; MENU_DEPTH_MOST]);
    assert_eq!(MenuText::of(&[b'a'; MENU_TEXT_MOST + 1]), None);
    assert_eq!(MenuText::of(b"a\x1Fb"), None);
    assert_eq!(MenuText::of(b"").expect("empty").as_bytes(), b"");
}

/// An answer the front end could not have made is refused whole.
#[test]
fn an_answer_past_its_bounds_is_refused() {
    let chosen = command_bytes(&answers()[0]);
    // Tag, kind, serial: the path's depth follows, then its one row.
    let depth = 1 + 1 + 4;
    let mut shallow = chosen.clone();
    shallow[depth] = 0;
    shallow.drain(depth + 1..depth + 5);
    assert!(Command::decode(&shallow).is_err(), "a path of no row");
    let mut deep = chosen.clone();
    deep[depth] = u8::try_from(MENU_DEPTH_MOST + 1).expect("a small bound");
    let deeper = [0u8; 4 * MENU_DEPTH_MOST];
    deep.splice(depth + 5..depth + 5, deeper);
    assert!(Command::decode(&deep).is_err(), "a path past the deepest");
    let mut far = chosen.clone();
    far[depth + 1..depth + 5].copy_from_slice(&word(MENU_ROWS_MOST).to_le_bytes());
    assert!(Command::decode(&far).is_err(), "a row past a plate's");
    let mut kind = chosen.clone();
    kind[1] = 9;
    assert!(Command::decode(&kind).is_err(), "no such answer");
    let with_text = command_bytes(&answers()[1]);
    let at = with_text.len() - 4;
    let mut control = with_text.clone();
    control[at] = b'\n';
    assert!(Command::decode(&control).is_err(), "text below a space");
    let mut longest = command_bytes(&answers()[2]);
    let prefix = longest.len() - MENU_TEXT_MOST - 4;
    longest[prefix..prefix + 4].copy_from_slice(&(word(MENU_TEXT_MOST) + 1).to_le_bytes());
    longest.push(b'a');
    assert!(Command::decode(&longest).is_err(), "text past its bound");
}
