//! What BASIC V reaches the VDU drivers for, in a session with them, each
//! held to what genuine RISC OS 5's BASIC was probed doing: `MOUSE ON` and
//! `OFF` as `OS_Byte` 106, `MOUSE COLOUR` as `VDU 19`, `MOUSE RECTANGLE` a
//! bounding box its width and height across from its corner, and `MODE` the
//! screen mode as `OS_Byte` 135 gives it.

use std::sync::LazyLock;

use tairix_riscos_filing::session::{command, modules_with, session, Session, Setup, SLOT_BYTES};
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Fail, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{BYTE, MOUSE, READ_PALETTE};
use tairix_riscos_kernel::swi::X;

/// FileSwitch's modules, the VDU drivers' and BASIC.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_vdu::MODULES, &tairix_riscos_basic::MODULES]));

/// `OS_Byte` 106 and `OS_ReadPalette`'s kind for the pointer's colours.
const SELECT_POINTER: u32 = tairix_riscos_kernel::byte::SELECT_POINTER as u32;
const POINTER_COLOUR: u32 = tairix_vdu::palette::kind::POINTER as u32;

/// The session BASIC V left after running `lines` to its end, and two words
/// of the RMA, each nought until written: the first `ERR` where the program
/// raised an error, the second whatever `{value}=` in `lines` assigns.
fn after(lines: &str) -> (Session, u32) {
    let mut s = session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: &MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: None,
    });
    let report = {
        let mut os = s.kernel.os();
        let report = os.rma_claim(8).expect("room");
        os.write_words(report, &[0, 0]).expect("written");
        let value = format!("!&{:X}", report + 4);
        let program = format!(
            "5 ON ERROR !&{report:X}=ERR:END\n{}",
            lines.replace("{value}", &value)
        );
        let length = u32::try_from(program.len()).expect("short");
        let at = os.rma_claim(length).expect("room");
        os.write_bytes(at, program.as_bytes()).expect("written");
        let line = format!("BASIC -quit @{at:08X},{:08X}", at + length);
        let entered = command(&mut os, &line);
        assert!(
            matches!(entered, Err(Fail::Unwind(Unwind::Transfer))),
            "BASIC entered, not {entered:?}"
        );
        report
    };
    let _ = s.kernel.run(1 << 32);
    (s, report)
}

fn swi(s: &mut Session, number: u32, low: &[u32]) -> Regs {
    let mut regs = Regs::default();
    regs.r[..low.len()].copy_from_slice(low);
    s.kernel
        .os()
        .perform(X | number, &mut regs)
        .unwrap_or_else(|e| panic!("SWI {number:#X}: {e:?}"));
    regs
}

/// `OS_Byte` 106's setting, read and put back.
fn selection(s: &mut Session) -> u32 {
    let old = swi(s, BYTE, &[SELECT_POINTER, 0]).r[1];
    swi(s, BYTE, &[SELECT_POINTER, old]);
    old
}

/// The pointer's colours 1 to 3, `&BBGGRR00`.
fn pointer_colours(s: &mut Session) -> [u32; 3] {
    [1, 2, 3].map(|colour| swi(s, READ_PALETTE, &[colour, POINTER_COLOUR]).r[2] & !0xFF)
}

fn mouse(s: &mut Session) -> (u32, u32) {
    let regs = swi(s, MOUSE, &[]);
    (regs.r[0], regs.r[1])
}

/// The number of the error `statement` raised, nought for none.
fn error_of(statement: &str) -> u32 {
    let (mut s, report) = after(&format!("10 {statement}\n"));
    s.kernel.os().read_word(report).expect("read")
}

/// `TINT` as a function reads a 256-colour point's tint as `TINT` the
/// statement sets it, and nought where the mode has none or the point is off
/// the screen, where `POINT(` answers -1.
#[test]
fn tint_reads_back_the_tint_a_point_was_plotted_in() {
    let read = |mode: u8, x: i32| {
        let (mut s, report) = after(&format!(
            "10 MODE {mode}:FOR T%=0 TO 3:GCOL 0,37 TINT T%*64:RECTANGLE FILL T%*100,0,99,99:NEXT\n\
             20 {{value}}=TINT({x},10)+1000*POINT({x},10)\n"
        ));
        assert_eq!(s.kernel.os().read_word(report), Ok(0), "MODE {mode}, {x}");
        s.kernel
            .os()
            .read_word(report + 4)
            .expect("read")
            .cast_signed()
    };
    let tints = [10, 110, 210, 310, 410].map(|x| read(13, x));
    assert_eq!(tints, [37_000, 37_064, 37_128, 37_192, 0]);
    assert_eq!(read(13, -10), -1000);
    assert_eq!(read(12, 210), 5000, "colour 37's in 16 colours, untinted");
}

#[test]
fn mouse_on_and_off_select_the_pointer_as_os_byte_106_does() {
    for (statements, setting) in [
        ("MOUSE ON 3", 3),
        ("MOUSE ON", 1),
        ("MOUSE ON 3:MOUSE OFF", 0),
        ("MOUSE ON 2:MOUSE ON 5", 2),
        ("MOUSE ON 129", 0x81),
        ("MOUSE ON 258", 2),
        ("MOUSE ON 1.99", 1),
        ("MOUSE ON 3:MOUSE ON -0.5", 0),
        ("MOUSE ON 129:MOUSE ON", 1),
    ] {
        let (mut s, report) = after(&format!("10 {statements}\n"));
        assert_eq!(s.kernel.os().read_word(report), Ok(0), "{statements}");
        assert_eq!(selection(&mut s), setting, "{statements}");
    }
}

#[test]
fn mouse_colour_sets_a_pointer_colour_through_vdu_19() {
    let (mut s, _) =
        after("10 MOUSE COLOUR 1,10,20,30:MOUSE COLOUR 2,300,-1,256:MOUSE COLOUR 3,1.9,2.9,3.9\n");
    assert_eq!(
        pointer_colours(&mut s),
        [0x1E14_0A00, 0x00FF_2C00, 0x0302_0100],
        "each component's low byte, a fraction dropped"
    );
    for colour in [5, 17] {
        let (mut s, _) = after(&format!("10 MOUSE COLOUR {colour},70,80,90\n"));
        assert_eq!(
            pointer_colours(&mut s)[0],
            0x5A50_4600,
            "colour {colour} is pointer colour 1"
        );
    }
}

#[test]
fn mouse_rectangle_bounds_the_mouse_its_width_and_height_from_its_corner() {
    for (statements, at) in [
        (
            "MOUSE RECTANGLE 100,200,300,400:MOUSE TO 400,600",
            (400, 600),
        ),
        (
            "MOUSE RECTANGLE 100,200,300,400:MOUSE TO 400,600:MOUSE TO 401,601",
            (400, 600),
        ),
        (
            "MOUSE RECTANGLE 100,200,300,400:MOUSE TO 250,350",
            (250, 350),
        ),
        (
            "MOUSE RECTANGLE 10.5,20.5,30.5,40.5:MOUSE TO 40,60",
            (40, 60),
        ),
        (
            "MOUSE RECTANGLE 10.5,20.5,30.5,40.5:MOUSE TO 40,60:MOUSE TO 41,61",
            (40, 60),
        ),
    ] {
        let (mut s, report) = after(&format!("10 {statements}\n"));
        assert_eq!(s.kernel.os().read_word(report), Ok(0), "{statements}");
        assert_eq!(mouse(&mut s), at, "{statements}");
    }
}

#[test]
fn mouse_step_takes_one_multiplier_or_two() {
    for statement in ["MOUSE STEP 2,3", "MOUSE STEP 2", "MOUSE STEP -1"] {
        assert_eq!(error_of(statement), 0, "{statement}");
    }
}

#[test]
fn a_mouse_form_given_too_much_is_a_syntax_error() {
    for statement in [
        "MOUSE ON 3,4",
        "MOUSE OFF 1",
        "MOUSE TO 1,2,3",
        "MOUSE STEP 1,2,3",
        "MOUSE RECTANGLE 1,2,3,4,5",
        "MOUSE COLOUR 1,2,3,4,5",
    ] {
        assert_eq!(error_of(statement), 16, "{statement}");
    }
}

#[test]
fn mode_reads_the_screen_mode_as_os_byte_135_gives_it() {
    for (statements, mode) in [
        ("MODE 12:{value}=MODE", 12),
        ("MODE 13:{value}=MODE", 13),
        ("MODE 140:{value}=MODE", 12),
        ("MODE 28:{value}=MODE", 28),
        ("MODE 13:{value}=MODE DIV 6", 2),
    ] {
        let (mut s, words) = after(&format!("10 {statements}\n"));
        let mut os = s.kernel.os();
        assert_eq!(os.read_word(words), Ok(0), "{statements}");
        assert_eq!(os.read_word(words + 4), Ok(mode), "{statements}");
    }
}
