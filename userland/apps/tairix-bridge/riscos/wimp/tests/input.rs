//! The Window Manager's pointer, caret and keys, held to what genuine RISC
//! OS 5.30 was probed giving them: each button type's reports of a click, a
//! double click, a drag and a release; the pointer's coming and going; and a
//! writable icon's editing. What the user does waits for a poll, in the order
//! it came, or for a program that reads the mouse and keyboard itself.

mod common;

use common::{drain, initialise, input, pixel, poll, swi, wimp_session, BLOCK, NULLS_MASKED};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{command, Session, DISC};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::swi::{os, wimp};

const DEFINITION: u32 = 0xA000;
/// The writable icons' texts, each in a buffer of [`ROOM`] bytes.
const TEXT: u32 = 0xB000;
const ROOM: u32 = 20;
const VISIBLE: [i32; 4] = [200, 200, 1800, 500];
/// Each icon's width, in OS units.
const WIDE: i32 = 96;
const POINTER_LEAVING: u32 = 4;
const POINTER_ENTERING: u32 = 5;
const MOUSE_CLICK: u32 = 6;
const KEY_PRESSED: u32 = 8;
const GAIN_CARET: u32 = 12;
const SELECT: u32 = 4;
const MENU: u32 = 2;
const ADJUST: u32 = 1;
const HOT_KEYS: u32 = 1 << 12;
const SELECTED: u32 = 1 << 21;
const SHADED: u32 = 1 << 22;
/// Where a test's validation strings go, [`ROOM`] bytes each.
const VALIDATIONS: u32 = 0xB800;

/// Icon `n`'s block: of button type `kind` and `flags` besides, [`WIDE`]
/// across from x `WIDE * n`, from y -60 to -20; a writable icon's text
/// indirected at `TEXT + 32 * n`.
fn icon(n: u32, kind: u32, flags: u32) -> [u32; 8] {
    let writable = matches!(kind, 14 | 15);
    let x0 = WIDE.cast_unsigned() * n;
    let indirected = if writable { 0x100 } else { 0 };
    let data = if writable {
        [TEXT + 32 * n, u32::MAX, ROOM]
    } else {
        [0; 3]
    };
    [
        x0,
        (-60i32).cast_unsigned(),
        x0 + WIDE.cast_unsigned(),
        (-20i32).cast_unsigned(),
        0x0700_0019 | kind << 12 | indirected | flags,
        data[0],
        data[1],
        data[2],
    ]
}

/// A window of the caller's task at `visible`, its work area of button type
/// 3, with `flags` and `icons`, opened at the front and drawn: its handle.
fn window_of(s: &mut Session, visible: [i32; 4], flags: u32, icons: &[[u32; 8]]) -> u32 {
    let mut words = vec![0u32; 22];
    words[..4].copy_from_slice(&visible.map(i32::cast_unsigned));
    words[6] = u32::MAX;
    words[7] = 0xFF00_0002 | flags;
    words[8] = u32::from_le_bytes([7, 2, 7, 1]);
    words[9] = u32::from_le_bytes([3, 1, 12, 0]);
    words[10..14].copy_from_slice(&[0, (-300i32).cast_unsigned(), 1600, 0]);
    words[14] = 0x19;
    words[15] = 3 << 12;
    words[16] = 1;
    words[21] = u32::try_from(icons.len()).expect("a count");
    words.extend(icons.iter().flatten());
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    let handle = swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0];
    let mut block = vec![handle];
    block.extend(visible.map(i32::cast_unsigned));
    block.extend([0, 0, u32::MAX]);
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
    drain(s);
    handle
}

/// A session with a task whose window holds sixteen icons, icon `n` of
/// button type `n`, each writable one's text `abc`: its window's handle.
fn windowed() -> (Session, u32) {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    for n in [14, 15] {
        s.kernel
            .os()
            .write_terminated(TEXT + 32 * n, b"abc", 13, ROOM as usize)
            .expect("its text");
    }
    let icons: Vec<[u32; 8]> = (0..16).map(|n| icon(n, n, 0)).collect();
    let handle = window_of(&mut s, VISIBLE, 0, &icons);
    (s, handle)
}

/// Where the middle of the icons' row is, in OS units down window
/// `handle`'s work area.
const ROW: i32 = 40;

/// The pointer `x` OS units across window `handle`'s work area and `down`
/// down it, with `buttons` held.
fn at(s: &mut Session, handle: u32, (x, down): (i32, i32), buttons: u32) {
    input(
        s,
        InputEvent::Over {
            window: handle,
            x: x / 2,
            y: down / 2,
            buttons,
        },
    );
}

/// The middle of icon `n`, across.
const fn middle(n: i32) -> i32 {
    WIDE * n + WIDE / 2
}

/// The pointer over the middle of icon `n` of window `handle`.
fn over(s: &mut Session, handle: u32, n: i32, buttons: u32) {
    at(s, handle, (middle(n), ROW), buttons);
}

/// `button` pressed and let go over icon `n`.
fn click(s: &mut Session, handle: u32, n: i32, button: u32) {
    over(s, handle, n, button);
    over(s, handle, n, 0);
}

/// Select pressed and let go near the right of writable icon `n`, past its
/// text's end.
fn click_after_text(s: &mut Session, handle: u32, n: i32) {
    for buttons in [SELECT, 0] {
        at(s, handle, (WIDE * n + WIDE - 6, ROW), buttons);
    }
}

/// The `Mouse_Click`s among `given`: each one's buttons and icon.
fn clicks(given: &[(u32, [u32; 8])]) -> Vec<(u32, u32)> {
    given
        .iter()
        .filter(|&&(reason, _)| reason == MOUSE_CLICK)
        .map(|&(_, words)| (words[2], words[4]))
        .collect()
}

/// The `Key_Pressed`s among `given`: each one's key and the caret's place.
fn keys_given(given: &[(u32, [u32; 8])]) -> Vec<(u32, u32)> {
    given
        .iter()
        .filter(|&&(reason, _)| reason == KEY_PRESSED)
        .map(|&(_, words)| (words[6], words[5]))
        .collect()
}

fn typed(s: &mut Session, codes: &[u32]) {
    for &code in codes {
        input(s, InputEvent::Typed { code });
    }
}

/// Writable icon `n`'s text as it stands.
fn text(s: &mut Session, n: u32) -> Vec<u8> {
    s.kernel
        .os()
        .read_until(TEXT + 32 * n, ROOM as usize, |b| b < b' ')
        .expect("its text")
        .0
}

/// `Wimp_GetCaretPosition`: the window, icon and place in its text.
fn caret(s: &mut Session) -> [u32; 3] {
    swi(s, wimp::GET_CARET_POSITION, &[0, BLOCK]).expect("read");
    let mut words = [0; 6];
    s.kernel.os().read_words(BLOCK, &mut words).expect("read");
    [words[0], words[1], words[5]]
}

#[test]
fn each_button_type_reports_a_click_as_genuine_risc_os_does() {
    // What a Select, an Adjust and a Menu click on each type gave genuine
    // RISC OS 5.30, the second and third well after the one before.
    let reported: [&[(u32, u32)]; 16] = [
        &[(MENU, 0)],
        &[(SELECT, 1), (ADJUST, 1), (MENU, 1)],
        &[(SELECT, 2), (ADJUST, 2), (MENU, 2)],
        &[(SELECT, 3), (ADJUST, 3), (MENU, 3)],
        &[(SELECT, 4), (ADJUST, 4), (MENU, 4)],
        &[(MENU, 5)],
        &[(SELECT, 6), (ADJUST, 6), (MENU, 6)],
        &[(SELECT, 7), (ADJUST, 7), (MENU, 7)],
        &[(MENU, 8)],
        &[(SELECT, 9), (ADJUST, 9), (MENU, 9)],
        &[(SELECT * 256, 10), (ADJUST * 256, 10), (MENU, 10)],
        &[(SELECT, 11), (ADJUST, 11), (MENU, 11)],
        &[(MENU, 12)],
        &[(SELECT, 13), (ADJUST, 13), (MENU, 13)],
        &[(SELECT, 14), (ADJUST, 14), (MENU, 14)],
        &[(MENU, 15)],
    ];
    for (n, expected) in (0..).zip(reported) {
        let (mut s, handle) = windowed();
        for button in [SELECT, ADJUST, MENU] {
            click(&mut s, handle, n, button);
            s.pass_time(200);
        }
        assert_eq!(clicks(&drain(&mut s)), expected, "button type {n}");
    }
}

#[test]
fn a_double_click_is_one_within_the_delay_and_reported_as_its_type_asks() {
    let (mut s, handle) = windowed();
    click(&mut s, handle, 10, SELECT);
    s.pass_time(20);
    click(&mut s, handle, 10, SELECT);
    s.pass_time(200);
    click(&mut s, handle, 5, SELECT);
    s.pass_time(20);
    click(&mut s, handle, 5, SELECT);
    s.pass_time(20);
    click(&mut s, handle, 5, SELECT);
    s.pass_time(200);
    click(&mut s, handle, 8, SELECT);
    s.pass_time(150);
    click(&mut s, handle, 8, SELECT);
    assert_eq!(
        clicks(&drain(&mut s)),
        [(SELECT * 256, 10), (SELECT, 10), (SELECT, 5)],
        "a double click begins no other, and one past the delay is none"
    );
}

#[test]
fn a_press_moved_or_held_becomes_a_drag_and_a_release_counts_only_where_it_stayed() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 6, SELECT);
    at(&mut s, handle, (middle(6), ROW + 60), SELECT);
    assert_eq!(
        clicks(&drain(&mut s)),
        [(SELECT, 6), (SELECT * 16, 6)],
        "moved past the drag distance"
    );
    over(&mut s, handle, 6, 0);
    assert_eq!(clicks(&drain(&mut s)), []);
    s.pass_time(200);
    over(&mut s, handle, 7, SELECT);
    assert_eq!(clicks(&drain(&mut s)), [], "a release type's press");
    s.pass_time(60);
    assert_eq!(
        clicks(&drain(&mut s)),
        [(SELECT * 16, 7)],
        "held past the drag delay"
    );
    over(&mut s, handle, 7, 0);
    assert_eq!(
        clicks(&drain(&mut s)),
        [(SELECT, 7)],
        "let go where it went down"
    );
    s.pass_time(200);
    over(&mut s, handle, 4, SELECT);
    drain(&mut s);
    over(&mut s, handle, 5, SELECT);
    drain(&mut s);
    over(&mut s, handle, 4, 0);
    assert_eq!(clicks(&drain(&mut s)), [], "a release type left while held");
}

#[test]
fn an_auto_repeat_icon_is_reported_again_while_held_over_it() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 2, SELECT);
    assert_eq!(clicks(&drain(&mut s)), [(SELECT, 2)]);
    s.pass_time(100);
    assert_eq!(
        clicks(&drain(&mut s)),
        [(SELECT, 2)],
        "past the keyboard's repeat delay"
    );
    over(&mut s, handle, 3, SELECT);
    s.pass_time(100);
    assert_eq!(
        clicks(&drain(&mut s)),
        [],
        "not while the pointer is off it"
    );
    over(&mut s, handle, 3, 0);
    s.pass_time(100);
    assert_eq!(clicks(&drain(&mut s)), [], "nor once let go");
}

#[test]
fn the_pointer_s_coming_and_going_is_told_and_read_back() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 3, 0);
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0]))
            .collect::<Vec<_>>(),
        [(POINTER_ENTERING, handle)]
    );
    swi(&mut s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
    let mut info = [0; 5];
    s.kernel.os().read_words(BLOCK, &mut info).expect("read");
    let [x, y] = <[i32; 2]>::from(on_screen(3)).map(i32::cast_unsigned);
    assert_eq!(info, [x, y, 0, handle, 3]);
    let other = window_of(&mut s, [200, 600, 1000, 900], 0, &[]);
    input(
        &mut s,
        InputEvent::Over {
            window: other,
            x: 10,
            y: 10,
            buttons: 0,
        },
    );
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0]))
            .collect::<Vec<_>>(),
        [(POINTER_LEAVING, handle), (POINTER_ENTERING, other)]
    );
}

/// `OS_Mouse`: where it is, and its buttons.
fn mouse(s: &mut Session) -> (i32, i32, u32) {
    let regs = swi(s, os::MOUSE, &[]).expect("read");
    (regs.r[0].cast_signed(), regs.r[1].cast_signed(), regs.r[2])
}

/// `Wimp_GetPointerInfo`'s buttons and icon.
fn info(s: &mut Session) -> (u32, u32) {
    swi(s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
    let mut words = [0; 5];
    s.kernel.os().read_words(BLOCK, &mut words).expect("read");
    (words[2], words[4])
}

/// Where the middle of icon `n` lies on the virtual screen, as the Wimp has
/// the pointer there: its pixel's bottom left.
const fn on_screen(n: i32) -> (i32, i32) {
    let (x, y) = (VISIBLE[0] + middle(n), VISIBLE[3] - 1 - ROW);
    (x & !1, y & !1)
}

/// As genuine RISC OS 5.30 shares its mouse: a program that reads it itself
/// takes each change of the buttons, which the Wimp then reports no click
/// for, unless the button is still held as it next polls.
#[test]
fn a_program_reading_the_mouse_itself_takes_the_clicks_it_reads() {
    let (mut s, handle) = windowed();
    click(&mut s, handle, 3, SELECT);
    click(&mut s, handle, 6, ADJUST);
    let ((x3, y), (x6, _)) = (on_screen(3), on_screen(6));
    assert_eq!(
        [0; 5].map(|_| mouse(&mut s)),
        [
            (x3, y, SELECT),
            (x3, y, 0),
            (x6, y, ADJUST),
            (x6, y, 0),
            (x6, y, 0)
        ]
    );
    assert_eq!(clicks(&drain(&mut s)), []);
    click(&mut s, handle, 3, SELECT);
    over(&mut s, handle, 6, SELECT);
    assert_eq!([0; 3].map(|_| mouse(&mut s).2), [SELECT, 0, SELECT]);
    assert_eq!(clicks(&drain(&mut s)), [(SELECT, 6)], "held as it polls");
}

/// The Wimp takes one change of the buttons and gives the click it makes
/// before it takes the next, so the program given the click reads the rest.
#[test]
fn a_click_is_given_before_what_came_after_it_is_taken() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 3, 0);
    drain(&mut s);
    click(&mut s, handle, 3, SELECT);
    s.pass_time(200);
    click(&mut s, handle, 9, ADJUST);
    let next = |s: &mut Session| poll(s, NULLS_MASKED).expect("a click");
    assert_eq!(clicks(&[next(&mut s)]), [(SELECT, 3)]);
    assert_eq!(info(&mut s), (SELECT, 3), "as it was pressed");
    assert_eq!(mouse(&mut s).2, 0, "let go since");
    assert_eq!(clicks(&[next(&mut s)]), [(ADJUST, 9)]);
    assert_eq!(clicks(&drain(&mut s)), []);
    assert_eq!(info(&mut s), (0, 9));
}

/// The Wimp knows the buttons by how they last stood when it took them, so
/// a press behind a release a program read is none to it.
#[test]
fn a_press_behind_a_release_a_program_read_is_no_click() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 3, SELECT);
    assert_eq!(clicks(&drain(&mut s)), [(SELECT, 3)]);
    over(&mut s, handle, 3, 0);
    assert_eq!(mouse(&mut s).2, 0);
    click(&mut s, handle, 3, SELECT);
    assert_eq!(clicks(&drain(&mut s)), []);
    s.pass_time(200);
    click(&mut s, handle, 3, SELECT);
    assert_eq!(clicks(&drain(&mut s)), [(SELECT, 3)], "the next one is");
}

#[test]
fn the_pointer_s_info_is_as_the_last_poll_left_it() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 3, 0);
    drain(&mut s);
    over(&mut s, handle, 9, SELECT);
    assert_eq!(info(&mut s), (0, 3));
    assert_eq!(mouse(&mut s), (on_screen(9).0, on_screen(9).1, SELECT));
    drain(&mut s);
    assert_eq!(info(&mut s), (SELECT, 9));
}

/// A task busy past the drag and repeat delays polls to find a click made
/// and let go meanwhile: it was a click.
#[test]
fn a_press_let_go_before_its_task_polls_is_neither_a_drag_nor_repeated() {
    for n in [2, 6] {
        let (mut s, handle) = windowed();
        over(&mut s, handle, n, SELECT);
        s.pass_time(8);
        over(&mut s, handle, n, 0);
        s.pass_time(300);
        assert_eq!(
            clicks(&drain(&mut s)),
            [(SELECT, n.cast_unsigned())],
            "button type {n}"
        );
    }
}

/// A window closed with a button held in it takes the button with it: its
/// release will never be told.
#[test]
fn a_window_closed_under_the_pointer_leaves_no_button_held() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 3, SELECT);
    drain(&mut s);
    assert_eq!(mouse(&mut s).2, SELECT);
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
    assert_eq!(mouse(&mut s).2, 0);
    drain(&mut s);
    assert_eq!(info(&mut s), (0, u32::MAX));
}

#[test]
fn a_task_reads_the_keys_held_at_the_desktop() {
    let (mut s, _) = windowed();
    let shift = |s: &mut Session| swi(s, os::BYTE, &[129, 0xFF, 0xFF]).expect("read").r[1];
    assert_eq!(shift(&mut s), 0);
    for (down, reads) in [(true, 0xFF), (false, 0)] {
        input(&mut s, InputEvent::Transition { key: 0x4C, down });
        assert_eq!(shift(&mut s), reads);
    }
    assert_eq!(drain(&mut s), [], "and is given nothing");
}

/// A key a task reads itself is no `Key_Pressed` of any window's.
#[test]
fn a_task_reads_a_key_typed_before_the_window_manager_gives_it() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 15);
    drain(&mut s);
    typed(&mut s, &[u32::from(b'7'), u32::from(b'8')]);
    let read = swi(&mut s, os::BYTE, &[129, 0, 0]).expect("read").r[1];
    assert_eq!(read, u32::from(b'7'));
    drain(&mut s);
    assert_eq!(text(&mut s, 15), b"abc8");
}

#[test]
fn a_click_gives_the_caret_before_it_is_reported() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 14);
    let given = drain(&mut s);
    assert_eq!(
        given.iter().map(|&(reason, _)| reason).collect::<Vec<_>>(),
        [POINTER_ENTERING, GAIN_CARET, MOUSE_CLICK],
    );
    assert_eq!([given[1].1[1], given[1].1[5]], [14, 3], "at the text's end");
    assert_eq!(clicks(&given), [(SELECT, 14)]);
    assert_eq!(caret(&mut s), [handle, 14, 3]);
}

#[test]
fn a_writable_icon_is_edited_and_its_task_given_the_keys_genuine_risc_os_gives() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 15);
    let gained = drain(&mut s);
    assert_eq!(
        clicks(&gained),
        [],
        "a writable icon's click is not reported"
    );
    assert_eq!(caret(&mut s), [handle, 15, 3]);
    let keys = |s: &mut Session, codes: &[u32]| {
        typed(s, codes);
        keys_given(&drain(s))
    };
    assert_eq!(keys(&mut s, &[u32::from(b'X'), 0x18C, u32::from(b'Y')]), []);
    assert_eq!(text(&mut s, 15), b"abcYX");
    assert_eq!(
        keys(&mut s, &[0x7F]),
        [(0x7F, 4)],
        "Delete takes the right, told with the caret before"
    );
    assert_eq!(text(&mut s, 15), b"abcY");
    assert_eq!(
        keys(&mut s, &[0x08]),
        [(0x08, 4)],
        "Backspace the left, likewise"
    );
    assert_eq!(text(&mut s, 15), b"abc");
    assert_eq!(
        keys(&mut s, &[0x18D, 0x7F]),
        [],
        "Delete at the end does nothing"
    );
    assert_eq!(
        keys(&mut s, &[13, 0x18E]),
        [(13, 3), (0x18E, 3)],
        "Return and Down are given on"
    );
    assert_eq!(
        keys(&mut s, &[0x15]),
        [(0x15, 3)],
        "Ctrl-U clears, told with the caret before"
    );
    assert_eq!(text(&mut s, 15), b"");
    assert_eq!(caret(&mut s), [handle, 15, 0]);
}

#[test]
fn keys_typed_before_a_click_s_caret_is_placed_go_where_it_puts_it() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 15);
    typed(&mut s, &[u32::from(b'1'), u32::from(b'2')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 15), b"abc12");
}

#[test]
fn keys_between_two_clicks_go_to_the_icon_the_first_put_the_caret_in() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 14);
    typed(&mut s, &[u32::from(b'1')]);
    click_after_text(&mut s, handle, 15);
    typed(&mut s, &[u32::from(b'2')]);
    drain(&mut s);
    assert_eq!(
        (text(&mut s, 14), text(&mut s, 15)),
        (b"abc1".to_vec(), b"abc2".to_vec())
    );
}

#[test]
fn with_no_caret_keys_go_to_the_windows_taking_hot_keys_each_passing_them_on() {
    let (mut s, _) = windowed();
    typed(&mut s, &[0x181]);
    assert_eq!(keys_given(&drain(&mut s)), [], "no window takes it");
    let back = window_of(&mut s, [200, 600, 1000, 900], HOT_KEYS, &[]);
    let front = window_of(&mut s, [300, 700, 1100, 1000], HOT_KEYS, &[]);
    typed(&mut s, &[0x181]);
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0], words[1], words[6]))
            .collect::<Vec<_>>(),
        [(KEY_PRESSED, front, u32::MAX, 0x181)],
        "the frontmost first, with no caret"
    );
    swi(&mut s, wimp::PROCESS_KEY, &[0x181]).expect("passed on");
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0]))
            .collect::<Vec<_>>(),
        [(KEY_PRESSED, back)]
    );
    swi(&mut s, wimp::PROCESS_KEY, &[0x181]).expect("passed on");
    assert_eq!(drain(&mut s), [], "the last passes it to no one");
}

#[test]
fn the_keyboard_coming_back_to_a_window_gives_it_the_caret_it_had() {
    let (mut s, handle) = windowed();
    click_after_text(&mut s, handle, 15);
    drain(&mut s);
    let other = window_of(&mut s, [200, 600, 1000, 900], 0, &[]);
    input(&mut s, InputEvent::Focus { window: other });
    assert_eq!(caret(&mut s), [handle, 15, 3], "not before its poll");
    drain(&mut s);
    assert_eq!(
        caret(&mut s),
        [other, u32::MAX, u32::MAX],
        "the focus, with no caret drawn"
    );
    input(&mut s, InputEvent::Focus { window: handle });
    typed(&mut s, &[u32::from(b'Z')]);
    drain(&mut s);
    assert_eq!(caret(&mut s), [handle, 15, 4]);
    assert_eq!(text(&mut s, 15), b"abcZ");
}

#[test]
fn a_radio_icon_is_selected_and_its_group_not_in_its_task_s_poll() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let group = 1 << 16;
    let icons = [
        icon(0, 11, group | SELECTED),
        icon(1, 11, group),
        icon(2, 11, 2 << 16 | SELECTED),
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &icons);
    let selected = |s: &mut Session| {
        (0..3)
            .map(|n| {
                s.kernel
                    .os()
                    .write_words(BLOCK, &[handle, n])
                    .expect("the block");
                swi(s, wimp::GET_ICON_STATE, &[0, BLOCK]).expect("read");
                s.kernel.os().read_word(BLOCK + 24).expect("its flags") & SELECTED != 0
            })
            .collect::<Vec<_>>()
    };
    click(&mut s, handle, 1, SELECT);
    assert_eq!(selected(&mut s), [true, false, true], "not before its poll");
    assert_eq!(clicks(&drain(&mut s)), [(SELECT, 1)]);
    assert_eq!(
        selected(&mut s),
        [false, true, true],
        "another group left alone"
    );
}

/// A task's window of writable icons, left-aligned, one per field, each
/// field its validation string, its text and its flags besides; icon `n`
/// across from x `400 * n`, from y -60 to -20.
fn fields_window(fields: &[(&[u8], &[u8], u32)]) -> (Session, u32) {
    fields_window_in(wimp_session(), fields)
}

/// [`fields_window`] in session `s`.
fn fields_window_in(mut s: Session, fields: &[(&[u8], &[u8], u32)]) -> (Session, u32) {
    initialise(&mut s, "Probe", Some(&[]));
    let mut icons = Vec::new();
    for (n, &(validation, text, flags)) in (0u32..).zip(fields) {
        let mut os = s.kernel.os();
        os.write_terminated(TEXT + 32 * n, text, 13, ROOM as usize)
            .expect("its text");
        let checks = if validation.is_empty() {
            u32::MAX
        } else {
            os.write_terminated(VALIDATIONS + 32 * n, validation, 13, ROOM as usize)
                .expect("its validation");
            VALIDATIONS + 32 * n
        };
        let x0 = 400 * n;
        icons.push([
            x0,
            (-60i32).cast_unsigned(),
            x0 + 400,
            (-20i32).cast_unsigned(),
            0x0700_F111 | flags,
            TEXT + 32 * n,
            checks,
            ROOM,
        ]);
    }
    let handle = window_of(&mut s, [200, 200, 1800, 500], 0, &icons);
    (s, handle)
}

/// The caret put in icon `icon` of window `handle` at `index` of its text.
fn caret_to(s: &mut Session, handle: u32, icon: u32, index: u32) {
    swi(
        s,
        wimp::SET_CARET_POSITION,
        &[handle, icon, 0, 0, u32::MAX, index],
    )
    .expect("placed");
}

/// Left-aligned system font text starts this far into an icon with no
/// border, as genuine RISC OS 5.30 sets it; its characters are 16 OS units
/// across.
const TEXT_LEFT: i32 = 6;
const CHARACTER: i32 = 16;

#[test]
fn a_k_command_moves_the_caret_between_writable_icons_as_genuine_risc_os_does() {
    let (mut s, handle) = fields_window(&[
        (b"Krat", b"first", 0),
        (b"Kr", b"R1", 0),
        (b"Kr", b"shaded", SHADED),
        (b"", b"plain", 0),
        (b"Krat", b"last", 0),
    ]);
    let step = |s: &mut Session, code: u32| {
        typed(s, &[code]);
        let given = keys_given(&drain(s));
        (caret(s), given)
    };
    caret_to(&mut s, handle, 0, 255);
    assert_eq!(
        step(&mut s, 13),
        ([handle, 1, 2], vec![]),
        "Return to the next, at its end"
    );
    assert_eq!(
        step(&mut s, 13),
        ([handle, 3, 5], vec![]),
        "past a shaded icon"
    );
    assert_eq!(
        step(&mut s, 13),
        ([handle, 3, 5], vec![(13, 5)]),
        "with no K, given on"
    );
    caret_to(&mut s, handle, 4, 255);
    assert_eq!(
        step(&mut s, 13),
        ([handle, 4, 4], vec![(13, 4)]),
        "from the last, given on"
    );
    assert_eq!(
        step(&mut s, 0x18E),
        ([handle, 0, 5], vec![]),
        "Down round to the first"
    );
    assert_eq!(
        step(&mut s, 0x18F),
        ([handle, 4, 4], vec![]),
        "Up round to the last"
    );
    assert_eq!(
        step(&mut s, 0x19A),
        ([handle, 3, 5], vec![]),
        "Shift-Tab to the one before"
    );
}

#[test]
fn an_a_command_refuses_characters_and_kn_gives_on_every_key() {
    let (mut s, handle) = fields_window(&[(b"A0-9;Kn", b"12", 0)]);
    caret_to(&mut s, handle, 0, 255);
    typed(&mut s, &[u32::from(b'q'), u32::from(b'3'), 0x18C]);
    assert_eq!(
        keys_given(&drain(&mut s)),
        [(0x71, 2), (0x33, 2), (0x18C, 3)]
    );
    assert_eq!(text(&mut s, 0), b"123");
}

/// Whether the caret is drawn in window `handle`, as the desktop is shown it.
fn caret_shown(s: &mut Session, handle: u32) -> bool {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut shown = None;
    (desktop.windows)(&mut os, &mut |view| {
        if view.handle == handle {
            shown = Some(view.caret.is_some());
        }
    });
    shown.expect("the window")
}

#[test]
fn a_selection_is_shown_as_genuine_risc_os_shows_it_in_place_of_the_caret() {
    let (mut s, handle) = fields_window(&[(b"", b"select all", 0)]);
    caret_to(&mut s, handle, 0, 2);
    drain(&mut s);
    // The box's lead, two OS units before the first character selected.
    let (x, y) = (
        u32::try_from((TEXT_LEFT + 2 * CHARACTER - 2) / 2).expect("a pixel"),
        20,
    );
    let ground = pixel(&mut s, x, y);
    assert!(caret_shown(&mut s, handle));
    typed(&mut s, &[0x1BD, 0x1BD]);
    drain(&mut s);
    assert_eq!(pixel(&mut s, x, y), 0, "a box in the text's colour");
    assert!(!caret_shown(&mut s, handle), "no caret while it shows");
    assert_eq!(caret(&mut s), [handle, 0, 2], "the caret's place kept");
    typed(&mut s, &[u32::from(b'X')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 0), b"seXct all");
    assert_eq!(pixel(&mut s, x, y), ground, "gone once replaced");
    assert!(caret_shown(&mut s, handle));
    typed(&mut s, &[0x01, 0x7F]);
    assert_eq!(
        keys_given(&drain(&mut s)),
        [],
        "a selection taken away is not given on"
    );
    assert_eq!(text(&mut s, 0), b"");
}

#[test]
fn a_drag_selects_from_the_press_and_a_double_click_selects_a_word() {
    let (mut s, handle) = fields_window(&[(b"", b"two select", 0), (b"", b"three four", 0)]);
    let place = |index: i32| TEXT_LEFT + CHARACTER * index;
    for _ in 0..2 {
        at(&mut s, handle, (place(6), ROW), SELECT);
        at(&mut s, handle, (place(6), ROW), 0);
    }
    typed(&mut s, &[u32::from(b'R')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 0), b"two R", "the word double-clicked");
    s.pass_time(200);
    at(&mut s, handle, (place(1), ROW), SELECT);
    at(&mut s, handle, (place(2) + 2, ROW), SELECT);
    at(&mut s, handle, (place(4) - 2, ROW), SELECT);
    at(&mut s, handle, (place(4) - 2, ROW), 0);
    typed(&mut s, &[u32::from(b'Q')]);
    drain(&mut s);
    assert_eq!(
        text(&mut s, 0),
        b"tQR",
        "from the press to where it was let go"
    );
    s.pass_time(200);
    let other = |index: i32| 400 + place(index);
    at(&mut s, handle, (other(1), ROW), SELECT);
    at(&mut s, handle, (other(1), ROW), 0);
    at(&mut s, handle, (other(4), ROW), ADJUST);
    at(&mut s, handle, (other(4), ROW), 0);
    typed(&mut s, &[u32::from(b'S')]);
    drain(&mut s);
    assert_eq!(
        text(&mut s, 1),
        b"tSe four",
        "Adjust carries it from the caret"
    );
    at(&mut s, handle, (other(2), ROW), SELECT);
    at(&mut s, handle, (other(1), ROW), SELECT);
    at(&mut s, handle, (-200, ROW), SELECT);
    at(&mut s, handle, (-200, ROW), 0);
    typed(&mut s, &[u32::from(b'T')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 1), b"Te four", "dragged out past its start");
}

#[test]
fn an_edit_writes_nothing_past_a_writable_icon_s_buffer_its_text_fills() {
    const SIZE: u32 = 5;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    // The text fills its buffer with no terminator; the byte after it is
    // the task's.
    s.kernel
        .os()
        .write_bytes(TEXT, b"ABC DQ")
        .expect("its text");
    let field = [
        0,
        (-60i32).cast_unsigned(),
        400,
        (-20i32).cast_unsigned(),
        0x0700_F111,
        TEXT,
        u32::MAX,
        SIZE,
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &[field]);
    caret_to(&mut s, handle, 0, SIZE);
    typed(&mut s, &[0x1BC, u32::from(b'z')]);
    drain(&mut s);
    let mut after = [0; SIZE as usize + 1];
    s.kernel.os().read_bytes(TEXT, &mut after).expect("read");
    assert_eq!(after[SIZE as usize], b'Q', "the byte past the buffer");
    assert!(after[..SIZE as usize].contains(&13), "{after:?}");
}

/// A writable icon's block, 400 across at `x0`, its text in a buffer of
/// `size` bytes at `buffer`.
const fn writable_field(x0: u32, buffer: u32, size: u32) -> [u32; 8] {
    [
        x0,
        (-60i32).cast_unsigned(),
        x0 + 400,
        (-20i32).cast_unsigned(),
        0x0700_F111,
        buffer,
        u32::MAX,
        size,
    ]
}

/// The text in the buffer at `at`, to its first control character.
fn held_text(s: &mut Session, at: u32, most: usize) -> Vec<u8> {
    s.kernel
        .os()
        .read_until(at, most, |b| b < b' ')
        .expect("its text")
        .0
}

#[test]
fn a_long_text_is_edited_whole_and_one_past_what_the_wimp_edits_left_alone() {
    const FAR: u32 = 0x2_0000;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let long = [b'a'; 300];
    let past = vec![b'x'; 5000];
    let mut os = s.kernel.os();
    os.write_terminated(TEXT, &long, 13, long.len() + 1)
        .expect("its text");
    os.write_terminated(FAR, &past, 13, past.len() + 1)
        .expect("the other's");
    let fields = [
        writable_field(0, TEXT, 1000),
        writable_field(400, FAR, 6000),
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &fields);
    // Probe 166.
    caret_to(&mut s, handle, 0, 300);
    assert_eq!(caret(&mut s), [handle, 0, 300]);
    typed(&mut s, &[u32::from(b'b')]);
    drain(&mut s);
    let mut typed_in = long.to_vec();
    typed_in.push(b'b');
    assert_eq!(held_text(&mut s, TEXT, 1000), typed_in);
    caret_to(&mut s, handle, 0, 10);
    typed(&mut s, &[0x7F]);
    drain(&mut s);
    typed_in.remove(9);
    assert_eq!(held_text(&mut s, TEXT, 1000), typed_in, "the rest kept");
    caret_to(&mut s, handle, 1, 10);
    typed(&mut s, &[u32::from(b'z')]);
    assert_eq!(
        keys_given(&drain(&mut s)),
        [(u32::from(b'z'), 10)],
        "given its task"
    );
    assert_eq!(held_text(&mut s, FAR, 6000), past, "and the text as it was");
}

#[test]
fn the_caret_is_placed_by_its_index_in_an_icon_whose_text_is_its_own() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let (bytes, _) = b"abcdef\0\0\0\0\0\0".as_chunks::<4>();
    let inline = [0, 1, 2].map(|n| u32::from_le_bytes(bytes[n]));
    let label = [
        0,
        (-60i32).cast_unsigned(),
        400,
        (-20i32).cast_unsigned(),
        0x0700_0011,
        inline[0],
        inline[1],
        inline[2],
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &[label]);
    swi(
        &mut s,
        wimp::SET_CARET_POSITION,
        &[handle, 0, 0, 0, u32::MAX, 4],
    )
    .expect("placed");
    assert_eq!(caret(&mut s), [handle, 0, 4]);
}

/// `Wimp_SetCaretPosition` with R2 to R5 in window `handle`'s icon 0: the
/// caret's x, height and place.
fn placed(s: &mut Session, handle: u32, [x, height, index]: [u32; 3]) -> [u32; 3] {
    swi(
        s,
        wimp::SET_CARET_POSITION,
        &[handle, 0, x, 0, height, index],
    )
    .expect("placed");
    swi(s, wimp::GET_CARET_POSITION, &[0, BLOCK]).expect("read");
    let mut words = [0; 6];
    s.kernel.os().read_words(BLOCK, &mut words).expect("read");
    [words[2], words[4], words[5]]
}

#[test]
fn the_caret_is_placed_by_its_index_or_found_from_its_x_as_genuine_risc_os_places_it() {
    let (mut s, handle) = fields_window(&[(b"", b"position test", 0), (b"", b"other", 0)]);
    let x_of = |index: i32| (TEXT_LEFT + CHARACTER * index).cast_unsigned();
    let worked_out = placed(&mut s, handle, [0, u32::MAX, 3])[1];
    assert_eq!(
        placed(&mut s, handle, [0, u32::MAX, 3]),
        [x_of(3), worked_out, 3],
        "from its place"
    );
    assert_eq!(
        placed(&mut s, handle, [0, u32::MAX, 99]),
        [x_of(13), worked_out, 13],
        "no further than the end"
    );
    let near_three = x_of(3) + 3;
    assert_eq!(
        placed(&mut s, handle, [near_three, u32::MAX, u32::MAX]),
        [x_of(3), worked_out, 3],
        "found from x"
    );
    assert_eq!(
        placed(&mut s, handle, [near_three, 36, u32::MAX]),
        [x_of(3), worked_out, 3],
        "R4 or not"
    );
    assert_eq!(
        placed(&mut s, handle, [1000, 36, 2]),
        [1000, 36, 2],
        "both given, as given"
    );
    caret_to(&mut s, handle, 0, 3);
    typed(&mut s, &[0x1BD, 0x1BD, 0x1BD]);
    drain(&mut s);
    caret_to(&mut s, handle, 0, 1);
    typed(&mut s, &[0x1BD, u32::from(b'X')]);
    drain(&mut s);
    assert_eq!(
        text(&mut s, 0),
        b"posiXon test",
        "kept, the edge nearer the caret moving"
    );
    typed(&mut s, &[0x01]);
    drain(&mut s);
    caret_to(&mut s, handle, 1, 0);
    typed(&mut s, &[u32::from(b'Y')]);
    drain(&mut s);
    assert_eq!(
        (text(&mut s, 0), text(&mut s, 1)),
        (b"posiXon test".to_vec(), b"Yother".to_vec()),
        "gone with the caret"
    );
}

#[test]
fn a_drag_s_samples_past_what_the_queue_holds_still_select_to_where_it_ends() {
    let (mut s, handle) = fields_window(&[(b"", b"long drag text", 0)]);
    let place = |index: i32| TEXT_LEFT + CHARACTER * index;
    at(&mut s, handle, (place(2), ROW), SELECT);
    for sample in 0..6000 {
        at(&mut s, handle, (place(3) + 2 * (sample % 4), ROW), SELECT);
    }
    at(&mut s, handle, (place(9), ROW), SELECT);
    at(&mut s, handle, (place(9), ROW), 0);
    typed(&mut s, &[u32::from(b'Z')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 0), b"loZ text");
}

#[test]
fn the_pointer_gone_to_the_desktop_is_told_and_a_press_it_held_completes_nothing() {
    let (mut s, handle) = windowed();
    over(&mut s, handle, 6, SELECT);
    input(&mut s, InputEvent::Left { window: handle });
    s.pass_time(100);
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0]))
            .collect::<Vec<_>>(),
        [
            (POINTER_ENTERING, handle),
            (MOUSE_CLICK, given[1].1[0]),
            (POINTER_LEAVING, handle)
        ],
        "the press reported, then no drag however long"
    );
    over(&mut s, handle, 4, 0);
    let given = drain(&mut s);
    assert_eq!(
        given.iter().map(|&(reason, _)| reason).collect::<Vec<_>>(),
        [POINTER_ENTERING],
        "back over it, no release reported"
    );
    swi(&mut s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
    let mut info = [0; 5];
    s.kernel.os().read_words(BLOCK, &mut info).expect("read");
    assert_eq!(info[3..], [handle, 4]);
    input(&mut s, InputEvent::Left { window: handle });
    drain(&mut s);
    swi(&mut s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
    s.kernel.os().read_words(BLOCK, &mut info).expect("read");
    assert_eq!(
        info[3..],
        [u32::MAX, u32::MAX],
        "over none of the session's"
    );
}

/// Which of window `handle`'s first `count` icons are selected.
fn selected(s: &mut Session, handle: u32, count: u32) -> Vec<bool> {
    (0..count)
        .map(|n| {
            s.kernel
                .os()
                .write_words(BLOCK, &[handle, n])
                .expect("the block");
            swi(s, wimp::GET_ICON_STATE, &[0, BLOCK]).expect("read");
            s.kernel.os().read_word(BLOCK + 24).expect("its flags") & SELECTED != 0
        })
        .collect()
}

#[test]
fn radio_icons_and_their_groups_answer_select_and_adjust_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let (group, keep) = (1 << 16, 1 << 10);
    let icons = [
        icon(0, 11, group),
        icon(1, 11, group),
        icon(2, 11, group | keep),
        icon(3, 11, 2 << 16),
        icon(4, 3, group),
        icon(5, 6, group),
        icon(6, 11, 0),
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &icons);
    // Probe 55's clicks, and the icons selected after each.
    let steps: [(i32, u32, [bool; 7]); 14] = [
        (0, SELECT, [true, false, false, false, false, false, false]),
        (1, SELECT, [false, true, false, false, false, false, false]),
        (1, ADJUST, [false, false, false, false, false, false, false]),
        (1, ADJUST, [false, true, false, false, false, false, false]),
        (0, ADJUST, [true, false, false, false, false, false, false]),
        (2, ADJUST, [true, false, true, false, false, false, false]),
        (2, ADJUST, [true, false, false, false, false, false, false]),
        (2, SELECT, [false, false, true, false, false, false, false]),
        (3, SELECT, [false, false, true, true, false, false, false]),
        (4, SELECT, [false, false, true, true, false, false, false]),
        (5, SELECT, [false, false, true, true, false, false, false]),
        (6, SELECT, [false, false, true, true, false, false, true]),
        (6, SELECT, [false, false, true, true, false, false, false]),
        (6, ADJUST, [false, false, true, true, false, false, true]),
    ];
    for (step, (n, button, after)) in steps.into_iter().enumerate() {
        click(&mut s, handle, n, button);
        s.pass_time(200);
        drain(&mut s);
        assert_eq!(selected(&mut s, handle, 7), after, "after step {step}");
    }
}

#[test]
fn a_menu_icon_is_selected_while_the_pointer_is_over_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let group = 1 << 16;
    let icons = [
        icon(0, 11, group | SELECTED),
        icon(1, 9, group),
        icon(2, 3, 0),
    ];
    let handle = window_of(&mut s, VISIBLE, 0, &icons);
    over(&mut s, handle, 1, 0);
    drain(&mut s);
    assert_eq!(
        selected(&mut s, handle, 3),
        [false, true, false],
        "its group's deselected"
    );
    over(&mut s, handle, 2, 0);
    drain(&mut s);
    assert_eq!(
        selected(&mut s, handle, 3),
        [false, false, false],
        "and not given back"
    );
    over(&mut s, handle, 1, 0);
    input(&mut s, InputEvent::Left { window: handle });
    drain(&mut s);
    assert_eq!(
        selected(&mut s, handle, 3),
        [false, false, false],
        "gone to the desktop"
    );
}

/// A window of the caller's task with `icons`, opened nested in window
/// `parent` at `visible`: its handle.
fn nested_in(s: &mut Session, parent: u32, visible: [i32; 4], icons: &[[u32; 8]]) -> u32 {
    let child = window_of(s, visible, 0, icons);
    let mut block = vec![child];
    block.extend(visible.map(i32::cast_unsigned));
    block.extend([0, 0, u32::MAX]);
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK, common::TASK, parent, 0]).expect("nested");
    drain(s);
    child
}

#[test]
fn a_click_over_a_nested_window_is_its_window_s() {
    let (mut s, parent) = windowed();
    let child = nested_in(&mut s, parent, [1000, 300, 1200, 400], &[]);
    for buttons in [SELECT, 0] {
        at(&mut s, parent, (900, 150), buttons);
    }
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .filter(|&&(reason, _)| reason == MOUSE_CLICK)
            .map(|&(_, words)| words[3])
            .collect::<Vec<_>>(),
        [child],
        "the nested window under the pointer, not its parent"
    );
    assert!(
        given
            .iter()
            .any(|&(reason, words)| reason == POINTER_ENTERING && words[0] == child),
        "the pointer told entering it"
    );
}

#[test]
fn the_pointer_gone_from_a_window_s_tree_leaves_the_nested_window_it_was_over() {
    let (mut s, parent) = windowed();
    let child = nested_in(&mut s, parent, [1000, 300, 1200, 400], &[icon(0, 6, 0)]);
    at(&mut s, parent, (840, 140), SELECT);
    input(&mut s, InputEvent::Left { window: parent });
    s.pass_time(100);
    let given = drain(&mut s);
    assert_eq!(
        given
            .iter()
            .map(|&(reason, words)| (reason, words[0]))
            .collect::<Vec<_>>(),
        [
            (POINTER_ENTERING, child),
            (MOUSE_CLICK, given[1].1[0]),
            (POINTER_LEAVING, child)
        ],
        "the press reported, then no drag however long"
    );
    swi(&mut s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
    let mut info = [0; 5];
    s.kernel.os().read_words(BLOCK, &mut info).expect("read");
    assert_eq!(
        info[3..],
        [u32::MAX, u32::MAX],
        "over none of the session's"
    );
}

/// The pointer as it shows: its width, height and active point.
type Shown = Option<(u32, u32, (u32, u32))>;

/// The pointer as it shows now.
fn pointer_shape(s: &mut Session) -> Shown {
    let mut pixels = Vec::new();
    tairix_riscos_vdu::display::pointer(&mut s.kernel.os(), &mut pixels)
        .expect("read")
        .map(|view| (view.width, view.height, view.active))
}

/// A sprite file of one sprite, `name`, of four colours 10 by 6 at the
/// standard resolution.
fn pointer_sprite_file(name: &[u8]) -> Vec<u8> {
    let mut named = [0u8; 12];
    named[..name.len()].copy_from_slice(name);
    let mut words = vec![1, 16, 16 + 68, 68];
    let (named, _) = named.as_chunks::<4>();
    words.extend(named.iter().map(|&chunk| u32::from_le_bytes(chunk)));
    words.extend([0, 5, 0, 19, 44, 44, 0x1016_80B5]);
    words.extend([0x5_5555; 6]);
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// How the pointer shows over a `Pptr_test,3,2` icon.
const SHAPED: Shown = Some((12, 6, (3, 2)));

/// A session whose pools hold `ptr_test`, its pointer the arrow, and a window
/// of `fields`: the window and how the arrow shows.
fn shaping_window(fields: &[(&[u8], &[u8], u32)]) -> (Session, u32, Shown) {
    let disc = Tree::new().dir(DISC).file(
        &format!("{DISC}/Ptr,ff9"),
        &pointer_sprite_file(b"ptr_test"),
    );
    let (mut s, handle) =
        fields_window_in(common::session_of(&common::MODULES, Some(&disc)), fields);
    command(&mut s.kernel.os(), "IconSprites HostFS:$.Ptr").expect("merged");
    command(&mut s.kernel.os(), "Pointer").expect("the arrow");
    let arrow = pointer_shape(&mut s);
    (s, handle, arrow)
}

#[test]
fn an_icon_s_p_command_shapes_the_pointer_over_it_as_genuine_risc_os_does() {
    let (mut s, handle, arrow) = shaping_window(&[
        (b"Pptr_test,3,2", b"one", 0),
        (b"Pnosuch", b"two", 0),
        (b"", b"three", 0),
    ]);
    let shaped = SHAPED;
    let to = |s: &mut Session, x: i32| {
        at(s, handle, (x, ROW), 0);
        drain(s);
    };
    to(&mut s, 200);
    assert_eq!(
        pointer_shape(&mut s),
        shaped,
        "the sprite, its active point"
    );
    to(&mut s, 600);
    assert_eq!(
        pointer_shape(&mut s),
        shaped,
        "one the pools lack leaves it"
    );
    to(&mut s, 1000);
    assert_eq!(
        pointer_shape(&mut s),
        arrow,
        "the arrow over an icon asking none"
    );
    to(&mut s, 200);
    input(&mut s, InputEvent::Left { window: handle });
    drain(&mut s);
    assert_eq!(
        pointer_shape(&mut s),
        arrow,
        "and as it leaves for the desktop"
    );
    at(&mut s, handle, (200, ROW), 0);
    input(&mut s, InputEvent::Left { window: handle });
    drain(&mut s);
    assert_eq!(
        pointer_shape(&mut s),
        arrow,
        "a shape its task had no poll to give before it left, not given after"
    );
}

#[test]
fn a_shaping_the_queue_had_no_room_for_is_asked_again_as_the_pointer_moves() {
    let (mut s, handle, _) = shaping_window(&[(b"Pptr_test,3,2", b"one", 0), (b"", b"two", 0)]);
    caret_to(&mut s, handle, 1, 0);
    // More keys than the queue holds, no poll taking them.
    typed(&mut s, &vec![u32::from(b'k'); common::SENDS_MOST]);
    at(&mut s, handle, (200, ROW), 0);
    drain(&mut s);
    at(&mut s, handle, (210, ROW), 0);
    drain(&mut s);
    assert_eq!(pointer_shape(&mut s), SHAPED);
}

#[test]
fn the_pointer_swept_across_icons_crowds_out_no_key() {
    let (mut s, handle) = windowed();
    caret_to(&mut s, handle, 14, 3);
    for _ in 0..common::SENDS_MOST / 2 {
        over(&mut s, handle, 0, 0);
        over(&mut s, handle, 1, 0);
    }
    typed(&mut s, &[u32::from(b'X')]);
    drain(&mut s);
    assert_eq!(text(&mut s, 14), b"abcX");
}

#[test]
fn the_window_under_a_shaped_pointer_gone_gives_the_arrow_back() {
    let (mut s, handle, arrow) = shaping_window(&[(b"Pptr_test,3,2", b"one", 0)]);
    at(&mut s, handle, (200, ROW), 0);
    drain(&mut s);
    assert_eq!(pointer_shape(&mut s), SHAPED);
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    swi(&mut s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("deleted");
    assert_eq!(pointer_shape(&mut s), arrow);
}

/// The buttons a Wimp makes of a drag of one, and of a single click where it
/// tells that from a double.
const DRAG: u32 = 16;
const SINGLE: u32 = 256;

/// The clicks taken of a work area of button type `kind`, where each was
/// reported and with which buttons: one, another at once, one held and moved
/// 80 units, and Adjust's one and another; and whether the caret came.
fn work_area_clicks(kind: u32) -> [Vec<((i32, i32), u32)>; 5] {
    use common::dragging::{Probe, Told, TITLED, WINDOW};
    let mut p = Probe::of(WINDOW, TITLED, kind);
    let clicked = |p: &mut Probe| {
        p.told()
            .into_iter()
            .filter_map(|told| match told {
                Told::Click(at, buttons) => Some((at, buttons)),
                Told::Caret => None,
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    let at = common::dragging::AT;
    let click = |p: &mut Probe, button: u32, by: i32| {
        p.over(at, button);
        let mut given = clicked(p);
        if by != 0 {
            p.over((at.0 + by, at.1), button);
            given.extend(clicked(p));
        }
        p.over((at.0 + by, at.1), 0);
        given.extend(clicked(p));
        given
    };
    let one = click(&mut p, SELECT, 0);
    let again = click(&mut p, SELECT, 0);
    p.s.pass_time(200);
    let moved = click(&mut p, SELECT, 80);
    p.s.pass_time(200);
    p.over(at, 0);
    let adjust = click(&mut p, ADJUST, 0);
    [one, again, moved, adjust, click(&mut p, ADJUST, 0)]
}

/// As genuine RISC OS 5.30 was probed reporting them: a release where the
/// button came up, a drag where it went down; and the two types that write in
/// an icon a click and drag, and a double click and drag, of a work area.
#[test]
fn a_work_area_s_clicks_are_reported_as_genuine_risc_os_reports_them() {
    let (here, there) = ((400, 400), (480, 400));
    let one = |button| vec![(here, button)];
    for (kind, clicks, moved) in [
        (0, [vec![], vec![], vec![], vec![]], vec![]),
        (2, [SELECT, SELECT, ADJUST, ADJUST].map(one), one(SELECT)),
        (3, [SELECT, SELECT, ADJUST, ADJUST].map(one), one(SELECT)),
        (
            4,
            [SELECT, SELECT, ADJUST, ADJUST].map(one),
            vec![(there, SELECT)],
        ),
        (5, [vec![], one(SELECT), vec![], one(ADJUST)], vec![]),
        (
            6,
            [SELECT, SELECT, ADJUST, ADJUST].map(one),
            vec![(here, SELECT), (here, SELECT * DRAG)],
        ),
        (
            7,
            [SELECT, SELECT, ADJUST, ADJUST].map(one),
            vec![(here, SELECT * DRAG), (there, SELECT)],
        ),
        (
            8,
            [vec![], one(SELECT), vec![], one(ADJUST)],
            one(SELECT * DRAG),
        ),
        (9, [SELECT, SELECT, ADJUST, ADJUST].map(one), one(SELECT)),
        (
            10,
            [SELECT * SINGLE, SELECT, ADJUST * SINGLE, ADJUST].map(one),
            vec![(here, SELECT * SINGLE), (here, SELECT * DRAG)],
        ),
        (
            11,
            [SELECT, SELECT, ADJUST, ADJUST].map(one),
            vec![(here, SELECT), (here, SELECT * DRAG)],
        ),
        (
            12,
            [vec![], one(SELECT), vec![], one(ADJUST)],
            one(SELECT * DRAG),
        ),
        (13, [SELECT, SELECT, ADJUST, ADJUST].map(one), one(SELECT)),
        (
            14,
            [SELECT, SELECT, ADJUST, ADJUST].map(one),
            vec![(here, SELECT), (here, SELECT * DRAG)],
        ),
        (
            15,
            [SELECT * SINGLE, SELECT, ADJUST * SINGLE, ADJUST].map(one),
            vec![(here, SELECT * SINGLE), (here, SELECT * DRAG)],
        ),
    ] {
        let [single, double, dragged, adjust, adjust_double] = work_area_clicks(kind);
        assert_eq!(
            [single, double, adjust, adjust_double],
            clicks,
            "type {kind}"
        );
        assert_eq!(dragged, moved, "type {kind}, moved");
    }
}

/// A press on a work area of type 14 takes the input focus where it is, the
/// caret unseen, before it is reported; one of type 15 takes none.
#[test]
fn a_work_area_of_type_14_takes_the_input_focus_where_it_is_pressed() {
    use common::dragging::{Probe, Told, AT, TITLED, WINDOW};
    const INVISIBLE: u32 = 1 << 25;
    let caret = |p: &mut Probe| {
        swi(&mut p.s, wimp::GET_CARET_POSITION, &[0, BLOCK]).expect("read");
        let mut words = [0; 6];
        let mut os = p.s.kernel.os();
        os.read_words(BLOCK, &mut words).expect("read");
        words
    };
    let unseen = |window: u32, x: i32, y: i32| {
        let [x, y] = [x, y].map(i32::cast_unsigned);
        [window, u32::MAX, x, y, INVISIBLE, u32::MAX]
    };
    for button in [SELECT, ADJUST] {
        let mut p = Probe::of(WINDOW, TITLED, 14);
        let window = p.window;
        p.over(AT, button);
        assert_eq!(p.told(), [Told::Caret, Told::Click(AT, button)]);
        assert_eq!(caret(&mut p), unseen(window, 200, -300));
        p.over(AT, 0);
        p.over((500, 440), 0);
        p.s.pass_time(200);
        p.over((500, 440), button);
        let again = [Told::Click((500, 440), button)];
        assert_eq!(p.told(), again, "it has it already");
        assert_eq!(caret(&mut p), unseen(window, 300, -260), "and it moves");
        p.over((540, 460), button);
        assert_eq!(p.told(), [Told::Click((500, 440), button * DRAG)]);
        assert_eq!(caret(&mut p), unseen(window, 300, -260), "but not dragged");
    }
    let mut p = Probe::of(WINDOW, TITLED, 15);
    p.press();
    assert_eq!(caret(&mut p)[0], u32::MAX);
}

/// An auto-repeating press is reported again where the pointer has gone.
#[test]
fn a_press_is_repeated_where_the_pointer_is() {
    use common::dragging::{Probe, Told, AT, TITLED, WINDOW};
    let mut p = Probe::of(WINDOW, TITLED, 2);
    p.over(AT, SELECT);
    p.over((440, 420), SELECT);
    assert_eq!(p.told(), [Told::Click(AT, SELECT)]);
    p.s.pass_time(35);
    assert_eq!(p.told(), [Told::Click((440, 420), SELECT)]);
}
