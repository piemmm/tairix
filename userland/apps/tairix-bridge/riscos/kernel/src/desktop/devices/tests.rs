//! The desktop's mouse and keyboard, read by the programs on it as genuine
//! RISC OS 5.30's are read by its desktop's tasks, and by the Window Manager
//! for what those leave.

use super::*;
use crate::context::ContextId;
use crate::input::buttons::{ADJUST, SELECT};
use crate::memory::layout::RISC_OS_5;
use crate::memory::Bits;
use crate::os::Regs;
use crate::swi::os::{BYTE, MOUSE, READ_C, WORD};
use crate::swi::X;
use crate::testkit::{with_application, Session, DATA, SLOT_BYTES};

const LEFT_SHIFT: u32 = 0x4C;
const RIGHT_CTRL: u32 = 0x61;

/// A session whose program shows the desktop.
fn on_desktop() -> Session {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    join(&mut s);
    s
}

/// The current context shows the desktop from now on.
fn join(s: &mut Session) {
    s.kernel
        .os()
        .hold_desktop_screen(0, |_| Ok(()))
        .expect("held");
}

fn ok(s: &mut Session, number: u32, low: &[u32]) -> Regs {
    let mut r = [0; 13];
    r[..low.len()].copy_from_slice(low);
    let (regs, _) = s.user_swi(X | number, r);
    assert!(
        !regs.flag(tairix_riscos_arm::psr::V),
        "SWI &{number:X} {low:X?}"
    );
    regs
}

/// What `OS_Mouse` reads: the position and the buttons.
fn mouse(s: &mut Session) -> (i32, i32, u32) {
    let regs = ok(s, MOUSE, &[]);
    (regs.r[0].cast_signed(), regs.r[1].cast_signed(), regs.r[2])
}

fn over(window: u32, at: (i32, i32), buttons: u32) -> Place {
    Place {
        under: Under::Window(window),
        at,
        buttons,
    }
}

fn point(s: &mut Session, place: Place) {
    s.kernel.os().move_desktop_pointer(place);
}

/// All the Window Manager is given, its presses with the rest.
fn given(s: &mut Session) -> alloc::vec::Vec<Given> {
    let mut os = s.kernel.os();
    core::iter::from_fn(|| os.take_desktop_input(true)).collect()
}

/// The places of the pointers `given` holds.
fn places(given: &[Given]) -> alloc::vec::Vec<Place> {
    given
        .iter()
        .filter_map(|given| match *given {
            Given::Pointer { place, .. } => Some(place),
            _ => None,
        })
        .collect()
}

fn launched(s: &mut Session) -> ContextId {
    let id = s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    id
}

/// Whether `INKEY` reads the key of negative number `key` as held.
fn held(s: &mut Session, key: i32) -> bool {
    ok(s, BYTE, &[129, key.cast_unsigned() & 0xFF, 0xFF]).r[1] == 0xFF
}

#[test]
fn a_program_reads_each_change_of_the_buttons_and_the_window_manager_what_it_leaves() {
    let mut s = on_desktop();
    point(&mut s, over(1, (400, 400), 0));
    assert_eq!(mouse(&mut s), (400, 400, 0));
    point(&mut s, over(1, (400, 400), SELECT));
    point(&mut s, over(1, (420, 410), SELECT));
    point(&mut s, over(1, (420, 410), 0));
    point(&mut s, over(2, (900, 30), 0));
    assert_eq!(mouse(&mut s), (400, 400, SELECT), "where it was pressed");
    assert_eq!(mouse(&mut s), (420, 410, 0), "where it was let go");
    assert_eq!(mouse(&mut s), (900, 30, 0), "where it is now");
    assert_eq!(
        places(&given(&mut s)),
        [over(2, (900, 30), 0)],
        "a click the program read is its alone"
    );
    assert_eq!(given(&mut s), [], "and nothing twice");
}

/// Genuine RISC OS 5.30's Window Manager reports a press a program read
/// where the button is still down as it next polls.
#[test]
fn a_press_a_program_read_shows_while_the_button_is_held() {
    let mut s = on_desktop();
    point(&mut s, over(1, (400, 400), SELECT));
    assert_eq!(mouse(&mut s), (400, 400, SELECT));
    assert_eq!(places(&given(&mut s)), [over(1, (400, 400), SELECT)]);
}

#[test]
fn a_change_of_the_buttons_holds_back_all_behind_it_until_it_is_wanted() {
    let mut s = on_desktop();
    let focus = InputEvent::Focus { window: 7 };
    let mut os = s.kernel.os();
    os.type_at_desktop(u32::from(b'a'));
    os.move_desktop_pointer(over(1, (10, 10), SELECT));
    os.type_at_desktop(u32::from(b'b'));
    os.keep_for_desktop(focus);
    os.move_desktop_pointer(over(1, (20, 20), 0));
    assert_eq!(
        os.take_desktop_input(false),
        Some(Given::Typed {
            code: u32::from(b'a')
        })
    );
    assert_eq!(os.take_desktop_input(false), None);
    assert!(os.desktop_input_waits());
    let rest = given(&mut s);
    assert_eq!(
        rest,
        [
            Given::Pointer {
                place: over(1, (10, 10), SELECT),
                when: 0
            },
            Given::Typed {
                code: u32::from(b'b')
            },
            Given::Other(focus),
            Given::Pointer {
                place: over(1, (20, 20), 0),
                when: 0
            },
        ]
    );
    assert!(!s.kernel.os().desktop_input_waits());
}

/// A button a program read held, let go since: its release alone is no
/// change to hold back.
#[test]
fn a_held_button_waits_too_where_presses_are_not_wanted() {
    let mut s = on_desktop();
    point(&mut s, over(1, (5, 5), SELECT));
    mouse(&mut s);
    assert_eq!(s.kernel.os().take_desktop_input(false), None);
    point(&mut s, over(1, (6, 6), 0));
    mouse(&mut s);
    assert_eq!(
        s.kernel.os().take_desktop_input(false),
        Some(Given::Pointer {
            place: over(1, (6, 6), 0),
            when: 0
        }),
        "a move"
    );
}

#[test]
fn each_change_keeps_the_time_it_was_made() {
    let mut s = on_desktop();
    s.clock.set(100);
    point(&mut s, over(1, (1, 1), SELECT));
    s.clock.set(108);
    point(&mut s, over(1, (1, 1), 0));
    s.clock.set(300);
    assert_eq!(s.kernel.os().desktop_press_due(), Some(100));
    assert_eq!(ok(&mut s, MOUSE, &[]).r[3], 100);
    assert_eq!(s.kernel.os().desktop_press_due(), Some(108));
    assert_eq!(ok(&mut s, MOUSE, &[]).r[3], 108);
    assert_eq!(s.kernel.os().desktop_press_due(), None);
    assert_eq!(ok(&mut s, MOUSE, &[]).r[3], 300, "now");
}

#[test]
fn the_pointer_leaves_only_the_window_it_is_over() {
    let mut s = on_desktop();
    point(&mut s, over(2, (50, 60), SELECT));
    given(&mut s);
    s.kernel.os().desktop_pointer_left(1);
    assert_eq!(mouse(&mut s), (50, 60, SELECT));
    s.kernel.os().desktop_pointer_left(2);
    assert_eq!(mouse(&mut s), (50, 60, 0), "every button let go");
    point(&mut s, over(2, (50, 60), 0));
    given(&mut s);
    s.kernel.os().desktop_pointer_left(2);
    assert_eq!(
        places(&given(&mut s)),
        [Place {
            under: Under::Nothing,
            at: (50, 60),
            buttons: 0
        }]
    );
}

#[test]
fn a_flush_drops_the_clicks_waiting_and_a_count_counts_them() {
    let mut s = on_desktop();
    let count = |s: &mut Session| ok(s, BYTE, &[128, 0xFF ^ crate::input::MOUSE]).r[1];
    assert_eq!(count(&mut s), 0);
    point(&mut s, over(1, (5, 5), SELECT));
    point(&mut s, over(1, (5, 5), 0));
    assert_eq!(count(&mut s), 18, "nine bytes a change");
    ok(&mut s, BYTE, &[21, crate::input::MOUSE]);
    assert_eq!(count(&mut s), 0);
    assert_eq!(mouse(&mut s), (5, 5, 0));
    point(&mut s, over(1, (6, 6), SELECT));
    ok(&mut s, BYTE, &[15, 0]);
    assert_eq!(count(&mut s), 0, "with every buffer");
}

/// Where a program puts the desktop's pointer is where it reads it; the
/// user's own stays, and its next move is read again.
#[test]
fn a_program_reads_the_pointer_where_it_put_it_until_it_moves() {
    let mut s = on_desktop();
    point(&mut s, over(1, (100, 100), SELECT));
    given(&mut s);
    s.write(DATA, &[3, 0x2C, 1, 0x90, 1]);
    ok(&mut s, WORD, &[21, DATA]);
    assert_eq!(mouse(&mut s), (300, 400, SELECT));
    assert_eq!(given(&mut s), [], "the Window Manager is told nothing");
    point(&mut s, over(1, (101, 100), SELECT));
    assert_eq!(mouse(&mut s), (101, 100, SELECT));
}

#[test]
fn inkey_reads_the_desktop_s_keys_and_buttons() {
    let mut s = on_desktop();
    let status = |s: &mut Session| ok(s, BYTE, &[202, 0, 0xFF]).r[1] & 0x48;
    assert_eq!(status(&mut s), 0);
    s.kernel.os().move_desktop_key(LEFT_SHIFT, true);
    assert!(held(&mut s, -1) && !held(&mut s, -2));
    assert_eq!(status(&mut s), 0x08);
    s.kernel.os().move_desktop_key(RIGHT_CTRL, true);
    s.kernel.os().move_desktop_key(LEFT_SHIFT, false);
    assert!(!held(&mut s, -1) && held(&mut s, -2));
    assert_eq!(status(&mut s), 0x40);
    s.kernel.os().move_desktop_key(RIGHT_CTRL, false);
    assert_eq!(status(&mut s), 0);
    point(&mut s, over(1, (1, 1), ADJUST));
    assert!(held(&mut s, -12) && !held(&mut s, -10));
    assert_eq!(given(&mut s).len(), 1, "a key held types nothing");
}

#[test]
fn a_key_typed_is_read_by_the_program_waiting_for_one() {
    let mut s = on_desktop();
    let mut os = s.kernel.os();
    for code in [u32::from(b'x'), 0xE9, 0x18C, u32::from(b'y')] {
        os.type_at_desktop(code);
    }
    let read = |s: &mut Session| ok(s, READ_C, &[]).r[0];
    assert_eq!([read(&mut s), read(&mut s)], [u32::from(b'x'), 0xE9]);
    assert_eq!(
        given(&mut s),
        [
            Given::Typed { code: 0x18C },
            Given::Typed {
                code: u32::from(b'y')
            }
        ],
        "what it left"
    );
}

/// A key a program read leaves no place in the order for one typed after a
/// later click.
#[test]
fn a_key_read_gives_its_turn_to_no_other() {
    let mut s = on_desktop();
    let mut os = s.kernel.os();
    os.type_at_desktop(u32::from(b'1'));
    os.move_desktop_pointer(over(1, (3, 3), SELECT));
    os.type_at_desktop(u32::from(b'2'));
    assert_eq!(ok(&mut s, READ_C, &[]).r[0], u32::from(b'1'));
    let given = given(&mut s);
    assert!(
        matches!(
            given[..],
            [Given::Pointer { .. }, Given::Typed { code: 0x32 }]
        ),
        "{given:?}"
    );
}

#[test]
fn a_key_a_program_buffers_is_typed_at_the_desktop() {
    let mut s = on_desktop();
    for byte in [u32::from(b'k'), 0x8D, 0, 0xE9, 0, 0] {
        ok(&mut s, BYTE, &[138, 0, byte]);
    }
    assert_eq!(
        given(&mut s),
        [0x6B, 0x18D, 0xE9, 0].map(|code| Given::Typed { code })
    );
}

#[test]
fn every_context_on_the_desktop_reads_one_mouse_and_keyboard_and_no_other_does() {
    let mut s = on_desktop();
    let first = s.kernel.os().context();
    let second = launched(&mut s);
    point(&mut s, over(1, (70, 80), SELECT));
    s.kernel.os().move_desktop_key(LEFT_SHIFT, true);
    s.kernel.os().type_at_desktop(u32::from(b'q'));
    assert_eq!(mouse(&mut s), (0, 0, 0), "its screen its own");
    assert!(!held(&mut s, -1));
    assert_eq!(
        ok(&mut s, BYTE, &[129, 0, 0]).r[1],
        0xFF,
        "no key typed at it"
    );
    join(&mut s);
    assert_eq!(mouse(&mut s), (70, 80, SELECT));
    assert!(held(&mut s, -1));
    s.kernel.os().switch_context(first).expect("switched");
    assert_eq!(mouse(&mut s), (70, 80, SELECT), "held");
    assert_eq!(ok(&mut s, BYTE, &[129, 0, 0]).r[1], u32::from(b'q'));
    s.kernel.os().switch_context(second).expect("switched");
    assert_eq!(ok(&mut s, BYTE, &[129, 0, 0]).r[1], 0xFF, "read already");
}

#[test]
fn what_a_program_that_never_polls_leaves_waiting_is_bounded_and_its_buttons_true() {
    let mut s = on_desktop();
    for n in 0..WAITING_MOST + 9 {
        let buttons = if n % 2 == 0 { SELECT } else { 0 };
        point(&mut s, over(1, (1, 1), buttons));
        s.kernel.os().type_at_desktop(u32::from(b'z'));
    }
    let devices = &s.kernel.os().world.desktop.devices;
    assert_eq!(devices.waiting.len(), WAITING_MOST);
    let kept = given(&mut s);
    let typed = |given: &&Given| matches!(given, Given::Typed { .. });
    assert_eq!(kept.iter().filter(typed).count(), KEYBOARD_SIZE - 1);
    assert_eq!(
        places(&kept).last().map(|place| place.buttons),
        Some(SELECT),
        "a press there was no room for shows held"
    );
}
