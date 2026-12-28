use crate::input::buttons::{ADJUST, MENU, SELECT};
use crate::input::InputEvent;
use crate::memory::layout::RISC_OS_5;
use crate::memory::Bits;
use crate::msgtrans::tests::swi;
use crate::swi::os::{BYTE, MOUSE, WORD};
use crate::testkit::{with_application, Session, DATA};

/// `OS_Word` 21's reason `reason` with `rest` after it in the block.
fn word_21(s: &mut Session, reason: u8, rest: &[u8]) {
    let mut block = alloc::vec![reason];
    block.extend_from_slice(rest);
    s.write(DATA, &block);
    swi(s, WORD, [21, DATA, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).expect("OS_Word 21");
}

fn halves(values: &[i16]) -> alloc::vec::Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// What `OS_Mouse` reads: the position and the buttons.
fn mouse(s: &mut Session) -> (i32, i32, u32) {
    let regs = swi(s, MOUSE, [0; 13]).expect("OS_Mouse");
    (regs.r[0].cast_signed(), regs.r[1].cast_signed(), regs.r[2])
}

fn deliver(s: &mut Session, event: InputEvent) {
    s.arrive(0, event);
    s.kernel.os().take_input().expect("taken");
}

#[test]
fn a_position_past_the_box_is_kept_within_it() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    word_21(&mut s, 1, &halves(&[0, 0, 1279, 1023]));
    deliver(
        &mut s,
        InputEvent::Pointer {
            x: 2000,
            y: -40,
            buttons: 0,
        },
    );
    assert_eq!(mouse(&mut s), (1279, 0, 0));
    word_21(&mut s, 4, &[0; 4]);
    assert_eq!(s.read(DATA + 1, 4), halves(&[1279, 0]));
}

#[test]
fn a_new_box_homes_the_mouse_and_moves_what_is_buffered_into_it() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    deliver(
        &mut s,
        InputEvent::Pointer {
            x: 900,
            y: 700,
            buttons: 4,
        },
    );
    word_21(&mut s, 1, &halves(&[100, 100, 500, 400]));
    assert_eq!(s.kernel.os().mouse_position(), (500, 400));
    assert_eq!(
        mouse(&mut s),
        (500, 400, 4),
        "the packet, read inside the box"
    );
}

#[test]
fn a_box_turned_inside_out_is_ignored() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    word_21(&mut s, 1, &halves(&[500, 0, 100, 400]));
    deliver(
        &mut s,
        InputEvent::Pointer {
            x: 900,
            y: 700,
            buttons: 0,
        },
    );
    assert_eq!(mouse(&mut s), (900, 700, 0));
}

#[test]
fn a_position_set_outside_the_box_is_ignored() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    word_21(&mut s, 1, &halves(&[0, 0, 639, 511]));
    word_21(&mut s, 3, &halves(&[320, 256]));
    assert_eq!(s.kernel.os().mouse_position(), (320, 256));
    word_21(&mut s, 3, &halves(&[700, 256]));
    assert_eq!(s.kernel.os().mouse_position(), (320, 256));
}

#[test]
fn movement_is_multiplied_by_the_configured_step_until_set() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    deliver(
        &mut s,
        InputEvent::Motion {
            dx: 10,
            dy: -5,
            buttons: 0,
        },
    );
    assert_eq!(s.kernel.os().mouse_position(), (20, -10), "MouseStep 2");
    word_21(&mut s, 2, &[3, 0xFF]);
    deliver(
        &mut s,
        InputEvent::Motion {
            dx: 10,
            dy: 5,
            buttons: 1,
        },
    );
    assert_eq!(mouse(&mut s), (50, -15, 1));
}

fn pointed(s: &mut Session, x: i32, y: i32, buttons: u32) {
    deliver(s, InputEvent::Pointer { x, y, buttons });
}

/// Whether `INKEY` reads the key of negative number `key` as held.
fn held(s: &mut Session, key: i32) -> bool {
    let key = key.cast_unsigned() & 0xFF;
    let regs = swi(s, BYTE, [129, key, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).expect("OS_Byte 129");
    regs.r[1] == 0xFF
}

/// As genuine RISC OS 5.30 has it: the clicks waiting when a program puts
/// the mouse somewhere are never read, and a place outside the box is no
/// such call.
#[test]
fn a_position_set_drops_the_clicks_waiting_unless_it_is_outside_the_box() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    word_21(&mut s, 1, &halves(&[300, 300, 600, 600]));
    pointed(&mut s, 400, 400, SELECT);
    pointed(&mut s, 400, 400, 0);
    word_21(&mut s, 3, &halves(&[900, 900]));
    assert_eq!(mouse(&mut s), (400, 400, SELECT), "kept");
    assert_eq!(mouse(&mut s), (400, 400, 0));
    pointed(&mut s, 400, 400, SELECT);
    pointed(&mut s, 400, 400, 0);
    word_21(&mut s, 3, &halves(&[500, 410]));
    assert_eq!(mouse(&mut s), (500, 410, 0), "dropped");
    pointed(&mut s, 500, 410, SELECT);
    word_21(&mut s, 3, &halves(&[510, 420]));
    assert_eq!(
        mouse(&mut s),
        (510, 420, SELECT),
        "the button is still held"
    );
}

#[test]
fn a_new_screen_has_the_mouse_at_its_middle_with_no_click_waiting() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    word_21(&mut s, 1, &halves(&[100, 100, 200, 200]));
    pointed(&mut s, 150, 150, SELECT);
    let screen = |right, top| super::Bounds {
        left: 0,
        bottom: 0,
        right,
        top,
    };
    let mut os = s.kernel.os();
    os.mouse_on_new_screen(screen(1279, 959)).expect("moved");
    assert_eq!(mouse(&mut s), (640, 480, SELECT), "held, not clicked");
    pointed(&mut s, 1279, 0, 0);
    assert_eq!(mouse(&mut s), (1279, 0, 0), "free of the box it had");
    let mut os = s.kernel.os();
    os.mouse_on_new_screen(screen(1279, 1023)).expect("moved");
    assert_eq!(mouse(&mut s), (640, 512, 0));
}

/// RISC OS 5's mouse drivers give the buttons as keys, so what reads keys
/// reads them too.
#[test]
fn a_button_the_host_holds_is_a_key_down() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    let keys = |s: &mut Session| [-10, -11, -12].map(|key| held(s, key));
    assert_eq!(keys(&mut s), [false; 3]);
    pointed(&mut s, 0, 0, SELECT | ADJUST);
    assert_eq!(keys(&mut s), [true, false, true]);
    assert_eq!(mouse(&mut s).2, SELECT, "each its own change");
    assert_eq!(mouse(&mut s).2, SELECT | ADJUST);
    pointed(&mut s, 0, 0, MENU);
    assert_eq!(keys(&mut s), [false, true, false]);
    pointed(&mut s, 9, 9, MENU);
    assert_eq!(
        [mouse(&mut s).2, mouse(&mut s).2, mouse(&mut s).2],
        [ADJUST, ADJUST | MENU, MENU],
        "let go and pressed in the buttons' order"
    );
    assert_eq!(mouse(&mut s), (9, 9, MENU), "none for a move");
}

#[test]
fn a_key_handler_started_afresh_leaves_no_button_held() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    pointed(&mut s, 5, 5, SELECT);
    s.kernel.os().enable_keyboard().expect("started");
    assert_eq!(mouse(&mut s), (5, 5, SELECT), "the click before it");
    assert_eq!(mouse(&mut s), (5, 5, 0));
    pointed(&mut s, 5, 5, SELECT);
    assert_eq!(mouse(&mut s), (5, 5, SELECT), "still down, a press again");
    pointed(&mut s, 5, 5, 0);
    assert_eq!(mouse(&mut s), (5, 5, 0));
    assert!(!held(&mut s, -10));
}
