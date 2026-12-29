//! The Window Manager's menus, held to what genuine RISC OS 5.30 was probed
//! giving: `Wimp_DecodeMenu`'s text, and a menu tree opened, answered and
//! closed as probes 174 and 176 showed.

/// Every request this binary makes, metered per thread, so a test can have
/// the heap refuse one as an exhausted one would.
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

mod common;

use common::{
    bar_session, dragging, drained_with, initialise, input, poll, swi, template, wimp_session,
    BLOCK, NOT_HERE, NULLS_MASKED,
};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::menu::{MenuAnswer, MenuPath, MenuPlateView, MenuRowMarks};
use tairix_riscos_kernel::desktop::wimp::reason::{
    CLOSE_WINDOW_REQUEST, MENU_SELECTION, OPEN_WINDOW_REQUEST, REDRAW_WINDOW_REQUEST,
    SCROLL_REQUEST, USER_DRAG_BOX, USER_MESSAGE,
};
use tairix_riscos_kernel::desktop::{Asked, Under};
use tairix_riscos_kernel::input::buttons::SELECT;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::swi::wimp;

/// Where a test keeps its menus, its selections, the text decoded, a
/// writable row's buffer, the blocks it reads state into, and a window.
const ROOT: u32 = 0xA000;
const SUB: u32 = 0xA200;
const OTHER: u32 = 0xA300;
const SELECTION: u32 = 0xA400;
const TEXT: u32 = 0xA500;
const BUFFER: u32 = 0xA600;
const STATE: u32 = 0xA700;
const POINTER: u32 = 0xA780;
const DEFINITION: u32 = 0xA800;
/// A menu item's icon flags: text, filled, black on white; and indirected.
const ITEM_ICON: u32 = 0x0700_0021;
const INDIRECTED: u32 = 1 << 8;
/// A menu item's flags.
const WRITABLE: u32 = 1 << 2;
const WARNS: u32 = 1 << 3;
const LAST: u32 = 0x80;
const NONE: u32 = u32::MAX;
const SHADED: u32 = 1 << 22;
/// The messages the Wimp sends about a menu.
const MENU_WARNING: u32 = 0x400C0;
const MENUS_DELETED: u32 = 0x400C9;
/// A window's flag saying it is open.
const OPEN: u32 = 1 << 16;

/// A menu block titled `title` of `items`, each its flags, submenu and
/// text.
fn menu(s: &mut Session, at: u32, title: &[u8], items: &[(u32, u32, &[u8])]) {
    let twelve = |text: &[u8]| {
        let mut block = [0; 12];
        block[..text.len()].copy_from_slice(text);
        block
    };
    let mut os = s.kernel.os();
    os.write_bytes(at, &twelve(title)).expect("its title");
    let colours = u32::from_le_bytes([7, 2, 7, 0]);
    os.write_words(at + 12, &[colours, 200, 44, 0])
        .expect("its header");
    for (n, &(flags, submenu, text)) in (0..).zip(items) {
        let item = at + 28 + 24 * n;
        os.write_words(item, &[flags, submenu, ITEM_ICON])
            .expect("an item");
        os.write_bytes(item + 12, &twelve(text)).expect("its text");
    }
}

/// `Wimp_DecodeMenu`'s text for `selection` of the menus [`ROOT`] holds,
/// written over a buffer holding `untouched\r`: its first sixteen bytes.
fn decoded(s: &mut Session, selection: &[i32]) -> Vec<u8> {
    let mut os = s.kernel.os();
    let words: Vec<u32> = selection.iter().map(|&n| n.cast_unsigned()).collect();
    os.write_words(SELECTION, &words).expect("the selection");
    os.write_bytes(TEXT, b"untouched\r\0\0\0\0\0\0")
        .expect("the buffer");
    swi(s, wimp::DECODE_MENU, &[0, ROOT, SELECTION, TEXT]).expect("decoded");
    s.kernel.os().read_vec(TEXT, 16).expect("its text")
}

/// Probe 174's menus: Root of One, opening Sub of Alpha, and Two.
fn probed() -> Session {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[(0, SUB, b"One"), (LAST, NONE, b"Two")],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    s
}

#[test]
fn a_selection_decodes_to_its_items_texts_joined_by_full_stops() {
    let mut s = probed();
    assert_eq!(decoded(&mut s, &[0, 0, -1]), b"One.Alpha\r\0\0\0\0\0\0");
    assert_eq!(
        decoded(&mut s, &[1, -1]),
        b"Two\ruched\r\0\0\0\0\0\0",
        "nothing written past its return"
    );
    assert_eq!(
        decoded(&mut s, &[1, 0, -1]),
        b"Two\ruched\r\0\0\0\0\0\0",
        "ended with an item that opens no menu"
    );
}

#[test]
fn no_selection_and_one_past_the_last_item_decode_to_a_return_alone() {
    let mut s = probed();
    for selection in [&[-1][..], &[5, -1]] {
        assert_eq!(
            decoded(&mut s, selection),
            b"\rntouched\r\0\0\0\0\0\0",
            "{selection:?}"
        );
    }
}

/// Probe 176's menus: Root of One, Two, Three warning of Sub, and Four; Sub
/// of Alpha; Other of Only.
fn probe_176() -> Session {
    let mut s = bar_session();
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[
            (0, NONE, b"One"),
            (0, NONE, b"Two"),
            (WARNS, SUB, b"Three"),
            (LAST, NONE, b"Four"),
        ],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    menu(&mut s, OTHER, b"Other", &[(LAST, NONE, b"Only")]);
    s
}

/// A plate as the desktop is shown it: its rows' texts and marks, or a
/// window.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Rows(Vec<(String, u8)>),
    Window(u32),
}

/// The menu open as the desktop is shown it: its serial and its plates.
fn shown(s: &mut Session) -> Option<(u32, Vec<Shown>)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp");
    let mut seen = None;
    (desktop.menu)(&mut os, &mut |view| {
        let plates = view
            .tree
            .plates
            .iter()
            .map(|plate| match plate {
                MenuPlateView::Rows { rows, .. } => Shown::Rows(
                    rows.iter()
                        .map(|row| {
                            (
                                String::from_utf8_lossy(row.text).into_owned(),
                                row.marks.bits(),
                            )
                        })
                        .collect(),
                ),
                MenuPlateView::Window(handle) => Shown::Window(*handle),
            })
            .collect();
        seen = Some((view.tree.serial, plates));
    });
    seen
}

/// The open menu's serial.
fn serial(s: &mut Session) -> u32 {
    shown(s).expect("a menu open").0
}

/// `answer` given the Wimp as the desktop gives it.
fn answer(s: &mut Session, answer: MenuAnswer<'_>) {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp");
    (desktop.answer_menu)(&mut os, answer).expect("answered");
}

/// A mask with a bit set for each event RISC OS 5.30 was probed giving
/// whatever its mask says, and for nulls and redraws, which it holds back.
#[test]
fn a_mask_holds_back_no_request_of_a_window_no_drag_s_end_and_no_choice() {
    const MASK: u32 = 0x0011_C68C | NULLS_MASKED | 1 << REDRAW_WINDOW_REQUEST;
    let mut s = probe_176();
    let window = dragging::window(&mut s, dragging::WINDOW, dragging::TITLED, dragging::CLICK);
    let place = |over| InputEvent::Over {
        window,
        x: 100,
        y: 150,
        buttons: over,
    };
    input(&mut s, place(0));
    input(&mut s, place(SELECT));
    let reasons = |s: &mut Session| -> Vec<u32> {
        let given = drained_with(s, MASK);
        given.into_iter().map(|(reason, _)| reason).collect()
    };
    let _ = reasons(&mut s);
    let ask = |s: &mut Session, asked: Asked| {
        let mut os = s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp");
        (desktop.ask)(&mut os, asked).expect("asked");
    };
    ask(
        &mut s,
        Asked::Open {
            window,
            visible: dragging::WINDOW,
            scroll: [0, 0],
            behind: NONE,
            serial: 1,
        },
    );
    ask(&mut s, Asked::Scroll { window, x: 0, y: 1 });
    ask(&mut s, Asked::Close { window });
    assert_eq!(
        reasons(&mut s),
        [OPEN_WINDOW_REQUEST, SCROLL_REQUEST, CLOSE_WINDOW_REQUEST]
    );
    let block = dragging::block(window, dragging::FIXED, dragging::BOX, dragging::PARENT);
    s.kernel
        .os()
        .write_words(BLOCK, &block)
        .expect("the drag's block");
    swi(&mut s, wimp::DRAG_BOX, &[0, BLOCK]).expect("begun");
    let _ = reasons(&mut s);
    let let_go = InputEvent::Dragged {
        x: 100,
        y: 150,
        over: Under::Window(window),
        buttons: 0,
    };
    input(&mut s, let_go);
    assert!(reasons(&mut s).contains(&USER_DRAG_BOX));
    create(&mut s, ROOT);
    let _ = reasons(&mut s);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[1]),
            adjust: false,
            text: None,
        },
    );
    assert_eq!(reasons(&mut s), [MENU_SELECTION]);
}

/// `Wimp_CreateMenu` of `root` at 400, 800.
fn create(s: &mut Session, root: u32) {
    swi(s, wimp::CREATE_MENU, &[0, root, 400, 800]).expect("made");
}

/// `Wimp_GetMenuState`'s first six words, the block cleared to -7 first.
fn state(s: &mut Session, asked: u32, window: u32) -> [i32; 6] {
    s.kernel
        .os()
        .write_words(STATE, &[(-7i32).cast_unsigned(); 6])
        .expect("cleared");
    swi(s, wimp::GET_MENU_STATE, &[asked, STATE, window, 0]).expect("read");
    let mut words = [0; 6];
    s.kernel
        .os()
        .read_words(STATE, &mut words)
        .expect("its words");
    words.map(u32::cast_signed)
}

/// The buttons `Wimp_GetPointerInfo` reads as held.
fn buttons(s: &mut Session) -> u32 {
    swi(s, wimp::GET_POINTER_INFO, &[0, POINTER]).expect("read");
    s.kernel.os().read_word(POINTER + 8).expect("its buttons")
}

/// What one poll gives at once: its reason and block, none where it would
/// wait.
fn polled(s: &mut Session) -> Option<(u32, [u32; 8])> {
    match poll(s, NULLS_MASKED) {
        Ok(given) => Some(given),
        Err(NOT_HERE) => None,
        Err(other) => panic!("polled: {other:#X}"),
    }
}

/// The message one poll gives, as its action and the words it carries.
fn message(s: &mut Session) -> Option<(u32, Vec<u32>)> {
    let (reason, words) = polled(s)?;
    assert_eq!(reason, USER_MESSAGE, "a message");
    assert_eq!(words[1], 0, "sent by the Wimp");
    let carried = (words[0] - 20) / 4;
    let mut data = vec![0; carried as usize];
    s.kernel
        .os()
        .read_words(BLOCK + 20, &mut data)
        .expect("its data");
    Some((words[4], data))
}

const PROBED_ROOT: [(&str, u8); 4] = [("One", 0), ("Two", 0), ("Three", 8), ("Four", 0)];

fn rows(rows: &[(&str, u8)]) -> Shown {
    Shown::Rows(
        rows.iter()
            .map(|&(text, marks)| (String::from(text), marks))
            .collect(),
    )
}

#[test]
fn a_choice_is_given_its_task_and_its_tree_closes_untold_at_its_next_poll() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    assert_eq!(shown(&mut s).expect("shown").1, [rows(&PROBED_ROOT)]);
    assert_eq!(polled(&mut s), None);
    for (adjust, held) in [(false, 4), (true, 1)] {
        if shown(&mut s).is_none() {
            create(&mut s, ROOT);
            assert_eq!(polled(&mut s), None);
        }
        let serial = serial(&mut s);
        answer(
            &mut s,
            MenuAnswer::Chosen {
                serial,
                path: path(&[1]),
                adjust,
                text: None,
            },
        );
        let (reason, block) = polled(&mut s).expect("the choice");
        assert_eq!((reason, &block[..2]), (MENU_SELECTION, &[1, NONE][..]));
        assert_eq!(buttons(&mut s), held, "held as it was chosen");
        assert_eq!(state(&mut s, 0, 0)[..2], [1, -1], "open until it polls");
        assert_eq!(polled(&mut s), None, "no MenusDeleted");
        assert_eq!(state(&mut s, 0, 0)[..2], [-1, -7], "closed: Adjust too");
        assert!(shown(&mut s).is_none());
    }
}

#[test]
fn a_tree_made_again_after_its_choice_stays_open_with_its_row_reached() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[1]),
            adjust: true,
            text: None,
        },
    );
    assert_eq!(
        polled(&mut s).map(|(reason, _)| reason),
        Some(MENU_SELECTION)
    );
    assert_eq!(closing(&mut s), Some(true), "chosen from, it closes");
    create(&mut s, ROOT);
    assert_eq!(closing(&mut s), Some(false), "made again, it does not");
    assert_eq!(polled(&mut s), None);
    assert_eq!(state(&mut s, 0, 0)[..3], [1, -1, -7]);
    assert_eq!(shown(&mut s).expect("still open").0, serial, "one opening");
}

/// Whether the tree open says it closes at its task's next poll.
fn closing(s: &mut Session) -> Option<bool> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp");
    let mut seen = None;
    (desktop.menu)(&mut os, &mut |view| seen = Some(view.tree.closing));
    seen
}

#[test]
fn the_user_closing_a_tree_tells_its_task_with_its_root() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(&mut s, MenuAnswer::Dismissed { serial });
    assert_eq!(message(&mut s), Some((MENUS_DELETED, vec![ROOT])));
    assert_eq!(state(&mut s, 0, 0)[..2], [-1, -7]);
    answer(&mut s, MenuAnswer::Dismissed { serial });
    assert_eq!(polled(&mut s), None, "an opening closes once");
}

#[test]
fn closing_by_minus_one_or_opening_another_tells_a_task_that_has_polled_since() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    swi(&mut s, wimp::CREATE_MENU, &[0, NONE]).expect("closed");
    assert_eq!(polled(&mut s), None, "probe 174: never shown, untold");
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    swi(&mut s, wimp::CREATE_MENU, &[0, NONE]).expect("closed");
    assert_eq!(message(&mut s), Some((MENUS_DELETED, vec![ROOT])));
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    create(&mut s, OTHER);
    assert_eq!(message(&mut s), Some((MENUS_DELETED, vec![ROOT])));
    assert_eq!(shown(&mut s).expect("the other").1, [rows(&[("Only", 0)])]);
}

#[test]
fn a_warning_rows_child_is_asked_of_its_task_and_given_by_create_sub_menu() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[2]),
        },
    );
    // Genuine RISC OS 5.30 sized the plate to its text, 144 wide, so it put
    // the child at x 544; the Wimp puts it beside the block's stated width.
    assert_eq!(
        message(&mut s),
        Some((MENU_WARNING, vec![SUB, 600, 712, 2, NONE])),
        "probe 176's warning: the row's top, beside the plate"
    );
    swi(&mut s, wimp::CREATE_SUB_MENU, &[0, SUB, 600, 712]).expect("given");
    assert_eq!(state(&mut s, 0, 0)[..4], [2, -1, -1, -7]);
    assert_eq!(
        shown(&mut s).expect("shown").1,
        [rows(&PROBED_ROOT), rows(&[("Alpha", 0)])]
    );
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[2, 0]),
            adjust: false,
            text: None,
        },
    );
    let (reason, block) = polled(&mut s).expect("the choice");
    assert_eq!((reason, &block[..3]), (MENU_SELECTION, &[2, 0, NONE][..]));
}

/// RISC OS 5.30 shows no arrow by a row whose submenu word is nought, as
/// programs from before RISC OS 3 leave it, and one by any other but -1.
#[test]
fn a_row_s_submenu_word_left_at_nought_opens_nothing() {
    let mut s = bar_session();
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[
            (0, 0, b"Quacking"),
            (0, NONE, b"None"),
            (0, SUB, b"Sub"),
            (0, SUB + 1, b"Window"),
            (LAST, 0, b"Quit"),
        ],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    assert_eq!(
        shown(&mut s).expect("shown").1,
        [rows(&[
            ("Quacking", 0),
            ("None", 0),
            ("Sub", 8),
            ("Window", 8),
            ("Quit", 0),
        ])]
    );
    assert_eq!(
        decoded(&mut s, &[4, 0, -1]),
        b"Quit\rched\r\0\0\0\0\0\0",
        "nor is anything read through it"
    );
}

#[test]
fn a_submenu_is_read_as_its_row_is_reached_and_let_go_as_another_is() {
    let mut s = bar_session();
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[(0, SUB, b"One"), (LAST, NONE, b"Two")],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Beta")]);
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[0]),
        },
    );
    assert_eq!(
        polled(&mut s),
        None,
        "read in the task's poll, nothing given"
    );
    let plates = shown(&mut s).expect("shown").1;
    assert_eq!(plates[1], rows(&[("Beta", 0)]), "read as it was reached");
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[1]),
        },
    );
    assert_eq!(polled(&mut s), None);
    assert_eq!(
        shown(&mut s).expect("shown").1,
        [rows(&[("One", 8), ("Two", 0)])]
    );
    assert_eq!(state(&mut s, 0, 0)[..3], [1, -1, -7]);
}

/// Window `handle`'s redraw run to its end, drawing nothing.
fn redrawn(s: &mut Session, handle: u32) {
    s.kernel.os().write_word(BLOCK, handle).expect("its handle");
    let mut more = swi(s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun").r[0];
    while more != 0 {
        more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("next").r[0];
    }
}

/// A window titled Info, made: its handle.
fn info_window(s: &mut Session) -> u32 {
    let block = template::window(0x3D, template::title(b"Info"), &[]);
    s.kernel
        .os()
        .write_bytes(DEFINITION, &block)
        .expect("its block");
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// Window `handle`'s visible area and flags.
fn window_state(s: &mut Session, handle: u32) -> ([i32; 4], u32) {
    s.kernel.os().write_word(BLOCK, handle).expect("its handle");
    swi(s, wimp::GET_WINDOW_STATE, &[0, BLOCK]).expect("read");
    let mut words = [0; 9];
    s.kernel
        .os()
        .read_words(BLOCK, &mut words)
        .expect("its state");
    let visible = [words[1], words[2], words[3], words[4]].map(u32::cast_signed);
    (visible, words[8])
}

#[test]
fn a_dialogue_box_opens_where_its_row_is_reached_and_closes_with_its_tree() {
    let mut s = bar_session();
    let info = info_window(&mut s);
    menu(
        &mut s,
        ROOT,
        b"App",
        &[(0, info, b"Info"), (LAST, NONE, b"Quit")],
    );
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[0]),
        },
    );
    let (reason, block) = polled(&mut s).expect("a redraw");
    assert_eq!((reason, block[0]), (1, info), "the dialogue box drawn");
    redrawn(&mut s, info);
    assert_eq!(polled(&mut s), None);
    assert_eq!(
        shown(&mut s).expect("shown").1[1],
        Shown::Window(info),
        "the dialogue box a plate"
    );
    let (visible, flags) = window_state(&mut s, info);
    assert_eq!(
        (visible[0], visible[3]),
        (600, 800),
        "its top left beside its row"
    );
    assert_ne!(flags & OPEN, 0);
    assert_eq!(state(&mut s, 1, info)[..2], [0, -1], "the rows before it");
    answer(&mut s, MenuAnswer::Dismissed { serial });
    assert_eq!(message(&mut s), Some((MENUS_DELETED, vec![ROOT])));
    assert_eq!(window_state(&mut s, info).1 & OPEN, 0, "closed with it");
}

#[test]
fn a_writable_rows_text_reaches_its_buffer_before_its_choice_and_a_shaded_row_is_not_chosen() {
    let mut s = bar_session();
    s.kernel
        .os()
        .write_bytes(BUFFER, b"old\r")
        .expect("its buffer");
    let mut os = s.kernel.os();
    os.write_bytes(ROOT, b"Save\0\0\0\0\0\0\0\0")
        .expect("its title");
    os.write_words(ROOT + 12, &[u32::from_le_bytes([7, 2, 7, 0]), 200, 44, 0])
        .expect("its header");
    os.write_words(
        ROOT + 28,
        &[WRITABLE, NONE, ITEM_ICON | INDIRECTED, BUFFER, NONE, 8],
    )
    .expect("a writable item");
    os.write_words(
        ROOT + 52,
        &[LAST, NONE, ITEM_ICON | SHADED, 0x6461_6853, 0x0000_6465, 0],
    )
    .expect("a shaded item");
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp");
    let mut seen = Vec::new();
    (desktop.menu)(&mut os, &mut |view| {
        if let MenuPlateView::Rows { rows, .. } = view.tree.plates[0] {
            seen.extend(
                rows.iter()
                    .map(|row| (row.text.to_vec(), row.marks, row.writable)),
            );
        }
    });
    assert_eq!(
        seen,
        [
            (b"old".to_vec(), MenuRowMarks::default(), Some(7)),
            (b"Shaded".to_vec(), MenuRowMarks::SHADED, None),
        ]
    );
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[1]),
            adjust: false,
            text: None,
        },
    );
    assert_eq!(polled(&mut s), None, "a shaded row is not chosen");
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial: serial.wrapping_add(1),
            path: path(&[0]),
            adjust: false,
            text: Some(b"stale"),
        },
    );
    assert_eq!(polled(&mut s), None, "another opening's answer");
    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[0]),
            adjust: false,
            text: Some(b"hello world"),
        },
    );
    let (reason, block) = polled(&mut s).expect("the choice");
    assert_eq!((reason, &block[..2]), (MENU_SELECTION, &[0, NONE][..]));
    assert_eq!(
        s.kernel.os().read_vec(BUFFER, 8).expect("its text"),
        b"hello w\r",
        "cut to its buffer, ended by a return"
    );
}

#[test]
fn a_tasks_tree_closes_untold_as_it_closes_down() {
    let mut s = probe_176();
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    assert!(shown(&mut s).is_some());
    let task = common::TASK;
    let handle = swi(&mut s, wimp::READ_SYS_INFO, &[5]).expect("read").r[0];
    swi(&mut s, wimp::CLOSE_DOWN, &[handle, task]).expect("closed down");
    assert!(shown(&mut s).is_none());
}

/// Each plate's row reached as the desktop is shown it.
fn reached(s: &mut Session) -> Vec<Option<u32>> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp");
    let mut seen = Vec::new();
    (desktop.menu)(&mut os, &mut |view| {
        seen = view
            .tree
            .plates
            .iter()
            .map(|plate| match *plate {
                MenuPlateView::Rows { reached, .. } => reached,
                MenuPlateView::Window(_) => None,
            })
            .collect();
    });
    seen
}

/// A child the user leaves is let go at once, its row no longer reached, as
/// the desktop and `Wimp_GetMenuState` both read it.
#[test]
fn a_child_left_is_let_go_and_its_row_reached_no_longer() {
    let mut s = bar_session();
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[(0, SUB, b"One"), (LAST, NONE, b"Two")],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[0]),
        },
    );
    assert_eq!(polled(&mut s), None);
    assert_eq!(reached(&mut s), [Some(0), None]);
    answer(
        &mut s,
        MenuAnswer::Left {
            serial,
            path: path(&[0]),
        },
    );
    assert_eq!(polled(&mut s), None);
    assert_eq!(reached(&mut s), [None], "its child let go");
    assert_eq!(state(&mut s, 0, 0)[..2], [-1, -1]);
    answer(
        &mut s,
        MenuAnswer::Left {
            serial: serial + 1,
            path: path(&[0]),
        },
    );
    assert_eq!(polled(&mut s), None);
    assert_eq!(
        reached(&mut s),
        [None],
        "another opening's leaving changes nothing"
    );
}

/// The user's answers are given the Wimp in the order they were made: a
/// row reached and left again before its task polls shows no child, and a
/// choice kept up by its task and then a closing gives the choice and then
/// closes.
#[test]
fn a_tree_takes_the_users_answers_in_the_order_they_were_made() {
    let mut s = bar_session();
    menu(
        &mut s,
        ROOT,
        b"Root",
        &[(0, SUB, b"One"), (LAST, NONE, b"Two")],
    );
    menu(&mut s, SUB, b"Sub", &[(LAST, NONE, b"Alpha")]);
    create(&mut s, ROOT);
    assert_eq!(polled(&mut s), None);
    let serial = serial(&mut s);
    answer(
        &mut s,
        MenuAnswer::Reached {
            serial,
            path: path(&[0]),
        },
    );
    answer(
        &mut s,
        MenuAnswer::Left {
            serial,
            path: path(&[0]),
        },
    );
    assert_eq!(polled(&mut s), None);
    assert_eq!(reached(&mut s), [None], "reached, then left");

    answer(
        &mut s,
        MenuAnswer::Chosen {
            serial,
            path: path(&[1]),
            adjust: true,
            text: None,
        },
    );
    answer(&mut s, MenuAnswer::Dismissed { serial });
    assert_eq!(closing(&mut s), Some(true), "told closing at once");
    let (reason, block) = polled(&mut s).expect("the choice");
    assert_eq!((reason, &block[..2]), (MENU_SELECTION, &[1, NONE][..]));
    create(&mut s, ROOT);
    assert_eq!(
        message(&mut s),
        Some((MENUS_DELETED, vec![ROOT])),
        "then its closing"
    );
    assert!(shown(&mut s).is_none());
}

/// A tree answers the `Menu` click its task made it for, and no other: a
/// click of another button, or a menu made since, leaves the next menu
/// answering none.
#[test]
fn a_tree_answers_only_the_menu_click_its_task_made_it_for() {
    let mut s = bar_session();
    menu(&mut s, ROOT, b"Root", &[(LAST, NONE, b"Info")]);
    let icon = common::bar_icon(&mut s, u32::MAX, 0, [0; 3], (68, 68));
    let from = |s: &mut Session| {
        let mut os = s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp");
        let mut seen = None;
        (desktop.menu)(&mut os, &mut |view| seen = Some(view.tree.from));
        seen.expect("a tree")
    };
    common::bar_click(&mut s, icon, tairix_riscos_kernel::input::buttons::MENU);
    let _ = polled(&mut s);
    create(&mut s, ROOT);
    assert_eq!(
        from(&mut s),
        Some((u32::MAX - 1, icon)),
        "the bar's Menu click"
    );
    swi(&mut s, wimp::CREATE_MENU, &[0, NONE]).expect("closed");
    create(&mut s, ROOT);
    assert_eq!(from(&mut s), None, "taken by the menu made for it");
    swi(&mut s, wimp::CREATE_MENU, &[0, NONE]).expect("closed");
    common::bar_click(&mut s, icon, tairix_riscos_kernel::input::buttons::MENU);
    let _ = polled(&mut s);
    common::bar_click(&mut s, icon, tairix_riscos_kernel::input::buttons::SELECT);
    let _ = polled(&mut s);
    create(&mut s, ROOT);
    assert_eq!(from(&mut s), None, "a later click is not a Menu one");
}

/// The row `rows` names, as an answer carries it.
fn path(rows: &[u32]) -> MenuPath {
    MenuPath::of(rows).expect("a path")
}

/// A submenu the heap refuses room for leaves the tree as it was: whatever
/// request the heap refuses, a refused `Wimp_CreateSubMenu` changes neither
/// the plates shown nor what the desktop is told.
#[test]
fn a_submenu_the_heap_refuses_room_for_leaves_the_tree_as_it_was() {
    let warned = || {
        let mut s = probe_176();
        create(&mut s, ROOT);
        assert_eq!(polled(&mut s), None);
        let serial = serial(&mut s);
        answer(
            &mut s,
            MenuAnswer::Reached {
                serial,
                path: path(&[2]),
            },
        );
        let _ = message(&mut s);
        s
    };
    let give = |s: &mut Session| {
        let mut regs = tairix_riscos_kernel::os::Regs::default();
        regs.r[..4].copy_from_slice(&[0, SUB, 600, 712]);
        s.kernel.os().perform(
            tairix_riscos_kernel::swi::X | wimp::CREATE_SUB_MENU,
            &mut regs,
        )
    };
    let generation = |s: &mut Session| {
        let mut os = s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp");
        (desktop.menu_generation)(&mut os)
    };
    let mut s = warned();
    let (given, taken) = tairix_fuzzseed::meter::metered(|| give(&mut s));
    assert!(given.is_ok() && taken.allocations > 0);
    for granted in 0..taken.allocations {
        let mut s = warned();
        let before = (state(&mut s, 0, 0), generation(&mut s));
        let given = tairix_fuzzseed::meter::refusing_after(granted, || give(&mut s));
        if given.is_err() {
            assert_eq!(
                (state(&mut s, 0, 0), generation(&mut s)),
                before,
                "refused at request {granted}"
            );
        }
    }
    // Made again with its submenu shown, likewise.
    let made = |s: &mut Session| {
        let mut regs = tairix_riscos_kernel::os::Regs::default();
        regs.r[..4].copy_from_slice(&[0, ROOT, 400, 800]);
        s.kernel
            .os()
            .perform(tairix_riscos_kernel::swi::X | wimp::CREATE_MENU, &mut regs)
    };
    let shown_sub = || {
        let mut s = warned();
        give(&mut s).expect("given");
        s
    };
    let mut s = shown_sub();
    let (again, taken) = tairix_fuzzseed::meter::metered(|| made(&mut s));
    assert!(again.is_ok() && taken.allocations > 0);
    for granted in 0..taken.allocations {
        let mut s = shown_sub();
        let before = (state(&mut s, 0, 0), generation(&mut s));
        let again = tairix_fuzzseed::meter::refusing_after(granted, || made(&mut s));
        if again.is_err() {
            assert_eq!(
                (state(&mut s, 0, 0), generation(&mut s)),
                before,
                "made again, refused at request {granted}"
            );
        }
    }
}
