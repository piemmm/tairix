//! `DragASprite` and `DragAnObject`, held to what genuine RISC OS 5.30 was
//! probed giving them on a desktop 640 pixels by 480: where a picture lies in
//! its box and where that keeps the pointer; where its box is let go; and what
//! of it the desktop is given to show.

mod common;

use common::dragging::{Look, Probe, Spot, Told, CLICK, NOTED, TITLED};
use common::{basic, logged, logger, swi, swi_number, TASK};
use tairix_riscos_kernel::desktop::drag::DRAG_PICTURE_MOST;
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::input::buttons::SELECT;
use tairix_riscos_kernel::memory::layout::STACK_LIMIT_ABOVE;
use tairix_riscos_kernel::os::{Ended, Fail, Outcome, Regs};
use tairix_riscos_kernel::swi::os::SPRITE_OP;
use tairix_riscos_kernel::swi::{drag_a_sprite, drag_an_object, sprite_op, wimp, X};

/// The probes' window, where their pointer was, the box they dragged and the
/// limits they gave.
const VISIBLE: [i32; 4] = [200, 200, 1000, 800];
const FROM: Spot = (420, 420);
const BOX: [i32; 4] = [400, 400, 480, 460];
const LIMITS: [i32; 4] = [300, 320, 600, 640];
/// Where each lies, and the sprite and its name.
const BOX_AT: u32 = 0x9200;
const LIMITS_AT: u32 = 0x9210;
const GIVEN_AT: u32 = 0x9220;
const NAME_AT: u32 = 0x9280;
const AREA: u32 = 0xC000;
const AREA_BYTES: u32 = 0x2000;
/// The sprite: its pixels across and down, and its two colours in mode 28,
/// its top left's and the rest's.
const SPRITE: [u32; 2] = [20, 12];
const CORNER: u8 = 0xD4;
const REST: u8 = 0x17;
/// R0's bits.
const SHADOW: u32 = 1 << 7;
const SOLID: u32 = 1 << 8;
const FUNCTION: u32 = 1 << 16;

/// The probes' task, its sprite made, Select pressed where they pressed it.
fn pressed() -> Probe {
    let mut p = Probe::of(VISIBLE, TITLED, CLICK);
    {
        let mut os = p.s.kernel.os();
        os.write_words(AREA, &[AREA_BYTES, 0, 16, 16])
            .expect("the area's header");
        os.write_terminated(NAME_AT, b"probe", 0, 12)
            .expect("its name");
        os.write_words(BOX_AT, &BOX.map(i32::cast_unsigned))
            .expect("the box");
        os.write_words(LIMITS_AT, &LIMITS.map(i32::cast_unsigned))
            .expect("the limits");
    }
    let [width, height] = SPRITE;
    let make = [sprite_op::BY_NAME | 15, AREA, NAME_AT, 0, width, height, 28];
    swi(&mut p.s, SPRITE_OP, &make).expect("made");
    let mut pixels = vec![REST; (width * height) as usize];
    pixels[0] = CORNER;
    let image = AREA + 16 + 44;
    p.s.kernel
        .os()
        .write_bytes(image, &pixels)
        .expect("its pixels");
    p.over(FROM, SELECT);
    assert_eq!(p.told(), [Told::Click(FROM, SELECT)]);
    p
}

/// `DragASprite_Start` of sprite `name` with `flags`, every register kept.
fn drags_sprite(p: &mut Probe, name: &[u8], flags: u32) {
    p.s.kernel
        .os()
        .write_terminated(NAME_AT, name, 0, 12)
        .expect("its name");
    let given = [flags, AREA, NAME_AT, BOX_AT, LIMITS_AT];
    let regs = swi(&mut p.s, drag_a_sprite::START, &given).expect("begun");
    assert_eq!(regs.r[..5], given);
}

/// `DragAnObject_Start` of what `renderer` draws given `words`.
fn drags_object(p: &mut Probe, flags: u32, renderer: u32, words: &[u32]) {
    p.s.kernel
        .os()
        .write_words(GIVEN_AT, words)
        .expect("what it is given");
    let given = [flags, renderer, GIVEN_AT, BOX_AT, LIMITS_AT];
    let regs = swi(&mut p.s, drag_an_object::START, &given).expect("begun");
    assert_eq!(regs.r[..5], given);
}

/// The drag taken 20 across and up and let go: the box its task is given.
fn let_go(p: &mut Probe) -> [i32; 4] {
    let window = p.window;
    assert_eq!(p.told(), [Told::Left(window)]);
    let to = (FROM.0 + 20, FROM.1 + 20);
    p.drags(to, SELECT);
    p.drags(to, 0);
    let told = p.told();
    let [Told::Dragged(rect), Told::Came(came)] = told[..] else {
        panic!("one box, then the pointer back: {told:?}");
    };
    assert_eq!(came, window);
    rect
}

#[test]
fn a_sprite_dragged_is_kept_and_let_go_as_genuine_risc_os_keeps_it() {
    let went = [420, 420, 500, 480];
    for (flags, bounds, rect) in [
        (0, [20, 20, 1261, 957], went),
        (0x5, [0, 2, 1241, 939], went),
        (0xA, [-20, -16, 1221, 921], went),
        (0x1, [0, 20, 1241, 957], went),
        (0x4, [20, 2, 1261, 939], went),
        (0x2, [-20, 20, 1221, 957], went),
        (0x8, [20, -16, 1261, 921], went),
        (0x3, [-20, 20, 1221, 957], went),
        (0xC, [20, -16, 1261, 921], went),
        (0xF, [-20, -16, 1221, 921], went),
        (0x85, [0, 2, 1241, 939], went),
        (0x15, [200, 202, 961, 779], went),
        (0x25, [300, 322, 561, 619], went),
        (0x45, [0, 0, 1279, 959], went),
        (0x55, [200, 200, 999, 799], went),
        (0x65, [300, 320, 599, 639], went),
        (0x35, [420, 420, 421, 421], BOX),
        (0x105, [0, 2, 1241, 939], went),
    ] {
        let mut p = pressed();
        drags_sprite(&mut p, b"probe", flags);
        let shown = p.shown().expect("told");
        assert_eq!(shown.bounds, Some(bounds), "flags {flags:#X}");
        let x = [400, 420, 440, 440][(flags & 3) as usize];
        let y = [400, 418, 436, 436][(flags >> 2 & 3) as usize];
        assert_eq!(
            shown.corners,
            [(x, y + 24), (x + 40, y)],
            "flags {flags:#X}: where the sprite lies"
        );
        assert_eq!(let_go(&mut p), rect, "flags {flags:#X}");
    }
}

/// A sprite's colours show half seen through or solid, clear where its mask
/// is, with room beside it for a shadow.
#[test]
fn a_sprite_dragged_shows_as_its_pixels() {
    let mut p = pressed();
    drags_sprite(&mut p, b"probe", SOLID);
    let (size, solid) = p.picture().expect("a picture");
    assert_eq!(size, SPRITE);
    assert!(solid.iter().all(|pixel| pixel >> 24 == 0xFF));
    assert!(solid[1..].iter().all(|&pixel| pixel == solid[1]));
    assert_eq!(solid[1], 0xFFFF_3333, "as mode 28 shows it");
    assert_ne!(solid[0], solid[1], "the top row first");
    drags_sprite(&mut p, b"probe", 0);
    let (_, half) = p.picture().expect("a picture");
    assert_eq!(half[1], 0x7F7F_1919);
    for (flags, margin) in [(SHADOW, 5), (SHADOW | SOLID, 4)] {
        drags_sprite(&mut p, b"probe", flags);
        let (size, pixels) = p.picture().expect("a picture");
        assert_eq!(size, SPRITE.map(|side| side + margin), "flags {flags:#X}");
        let last = pixels[pixels.len() - 1];
        assert_eq!((last & 0xFF_FFFF, last != 0), (0, true), "its shadow's end");
    }
    let mask = [sprite_op::BY_NAME | 0x1D, AREA, NAME_AT];
    swi(&mut p.s, SPRITE_OP, &mask).expect("a mask");
    let clear = [sprite_op::BY_NAME | 0x2C, AREA, NAME_AT, 3, 11, 0];
    swi(&mut p.s, SPRITE_OP, &clear).expect("a pixel of it");
    drags_sprite(&mut p, b"probe", SOLID);
    let (_, masked) = p.picture().expect("a picture");
    assert_eq!(masked[3], 0, "clear where its mask is");
    assert_eq!([masked[2], masked[4]], [solid[2], solid[4]]);
}

#[test]
fn the_wimp_s_own_sprites_are_dragged_by_name() {
    let mut p = pressed();
    p.s.kernel
        .os()
        .write_terminated(NAME_AT, b"ptr_default", 0, 12)
        .expect("its name");
    let given = [SOLID, 1, NAME_AT, BOX_AT, LIMITS_AT];
    swi(&mut p.s, drag_a_sprite::START, &given).expect("begun");
    let (_, pixels) = p.picture().expect("the arrow");
    assert!(pixels.iter().any(|&pixel| pixel != pixels[0]), "drawn");
}

/// One it cannot show leaves its box to be dragged, marked out.
#[test]
fn a_sprite_that_cannot_be_shown_leaves_its_box_to_drag() {
    let mut p = pressed();
    drags_sprite(&mut p, b"absent", 5);
    let shown = p.shown().expect("told");
    assert_eq!(
        (shown.look, shown.bounds),
        (Look::Band, Some([20, 20, 1221, 921]))
    );
    assert_eq!(let_go(&mut p), [420, 420, 500, 480]);

    let mut p = pressed();
    let wide = DRAG_PICTURE_MOST + 1;
    p.s.kernel
        .os()
        .write_words(AREA, &[AREA_BYTES, 0, 16, 16])
        .expect("emptied");
    let make = [sprite_op::BY_NAME | 15, AREA, NAME_AT, 0, wide, 1, 28];
    swi(&mut p.s, SPRITE_OP, &make).expect("made");
    drags_sprite(&mut p, b"probe", 5);
    assert_eq!(p.shown().expect("told").look, Look::Band, "one too large");
}

#[test]
fn a_picture_s_drag_is_stopped_by_either_module_and_ends_by_itself() {
    for stop in [drag_a_sprite::STOP, drag_an_object::STOP] {
        let mut p = pressed();
        let window = p.window;
        drags_sprite(&mut p, b"probe", 5);
        assert_eq!(p.told(), [Told::Left(window)]);
        swi(&mut p.s, stop, &[]).expect("stopped");
        assert_eq!((p.shown(), p.told()), (None, vec![Told::Came(window)]));
        swi(&mut p.s, stop, &[]).expect("with none to stop");
        assert_eq!(p.told(), []);
        p.over(FROM, 0);
        assert_eq!(p.told(), []);
        drags_sprite(&mut p, b"probe", 5);
        assert_eq!(p.told(), [Told::Dragged(BOX)], "with no button to hold it");
    }
}

/// What a SWI draws an object with: the probes' sprite, at the origin.
fn sprite_words() -> [u32; 10] {
    [
        sprite_op::BY_NAME | 0x22,
        AREA,
        NAME_AT,
        0,
        0,
        8,
        0,
        0,
        0,
        0,
    ]
}

/// An object takes the whole of its box, both its far edges in it.
#[test]
fn an_object_dragged_is_kept_and_let_go_as_genuine_risc_os_keeps_it() {
    for (flags, bounds, corner) in [
        (0, [20, 20, 1219, 919], (400, 400)),
        (0x5, [21, 21, 1220, 920], (398, 398)),
        (0xA, [22, 22, 1221, 921], (398, 398)),
        (0x15, [221, 221, 940, 760], (398, 398)),
        (0x25, [321, 341, 540, 600], (398, 398)),
        (0x45, [0, 0, 1279, 959], (398, 398)),
        (0x55, [200, 200, 999, 799], (398, 398)),
        (0x65, [300, 320, 599, 639], (398, 398)),
    ] {
        let mut p = pressed();
        drags_object(&mut p, flags | SOLID, SPRITE_OP, &sprite_words());
        let shown = p.shown().expect("told");
        // A pixel is two units, so an odd edge is told as its pixel's.
        let whole = |edges: [i32; 4]| {
            let [x0, y0, x1, y1] = edges;
            [x0 & !1, y0 & !1, x1 | 1, y1 | 1]
        };
        assert_eq!(shown.bounds, Some(whole(bounds)), "flags {flags:#X}");
        let (x, y) = corner;
        assert_eq!(shown.corners[0], (x, y + 62), "flags {flags:#X}");
        assert_eq!(shown.look, Look::Picture([41, 31]), "flags {flags:#X}");
        assert_eq!(let_go(&mut p), [420, 420, 500, 480], "flags {flags:#X}");
    }
}

/// What a SWI draws lies at the bottom left of the box, clear about it, and
/// shows as it would on the task's desktop, whatever that is.
#[test]
fn an_object_shows_as_it_is_drawn_on_its_task_s_desktop() {
    // Red as each shows it: its own, or the nearest there is.
    for (depth, red) in [
        (Depth::Bits4, 0xFFDD_0000),
        (Depth::Bits8, 0xFFCC_0000),
        (Depth::Bits32, 0xFFDD_0000),
    ] {
        let mut p = pressed();
        p.s.kernel.os().set_desktop_depth(depth).expect("its depth");
        p.told();
        // Wimp colour 11 filled from (8, 4) to (20, 10), as `OS_Plot`s would.
        let program = "\
SYS\"OS_Module\",6,,,256 TO ,,C%
FOR pass%=0 TO 2 STEP 2:P%=C%:[OPT pass%
.fill STMFD R13!,{R14}:MOV R0,#11:SWI \"XWimp_SetColour\"
MOV R0,#4:MOV R1,#8:MOV R2,#4:SWI \"XOS_Plot\"
MOV R0,#101:MOV R1,#20:MOV R2,#10:SWI \"XOS_Plot\"
LDMFD R13!,{PC}
]:NEXT
!&9F00=fill:END
";
        let outcome = basic(&mut p.s, program, 1 << 22);
        assert!(
            matches!(outcome, Outcome::Ended(Ended::Exit { .. })),
            "{outcome:?}"
        );
        let fill = p.s.kernel.os().read_word(NOTED).expect("noted");
        drags_object(&mut p, FUNCTION | SOLID, fill, &[0; 4]);
        let ([width, height], pixels) = p.picture().expect("a picture");
        assert_eq!([width, height], [41, 31]);
        for (at, &pixel) in (0..).zip(&pixels) {
            let (x, up) = (at % width, height - 1 - at / width);
            let filled = (4..=10).contains(&x) && (2..=5).contains(&up);
            let expected = if filled { red } else { 0 };
            assert_eq!(pixel, expected, "{depth:?}: {x} across and {up} up");
        }
    }
}

#[test]
fn an_object_s_code_is_entered_twice_as_c_code_is() {
    let mut p = pressed();
    let program = format!("{}!&{NOTED:X}=C%:!&{:X}=f1:END", logger(1), NOTED + 4);
    basic(&mut p.s, &program, 1 << 22);
    let mut noted = [0; 2];
    p.s.kernel
        .os()
        .read_words(NOTED, &mut noted)
        .expect("noted");
    let [log, code] = noted;
    // It is handed no workspace, so its log is found through R0 here.
    let entered = |p: &mut Probe| {
        let calls = logged(&mut p.s, log);
        calls.iter().map(|call| call[0]).collect::<Vec<_>>()
    };
    assert_eq!(entered(&mut p), []);
    let program = format!(
        "SYS\"OS_Module\",6,,,256 TO ,,C%:FOR pass%=0 TO 2 STEP 2:P%=C%:[OPT pass%\n\
         .via MOV R12,R0:B &{code:X}\n]:NEXT:!&{NOTED:X}=via:END"
    );
    basic(&mut p.s, &program, 1 << 22);
    let via = p.s.kernel.os().read_word(NOTED).expect("noted");
    for flags in [FUNCTION, FUNCTION | 1 << 17] {
        p.s.kernel.os().write_word(log, 0).expect("cleared");
        drags_object(&mut p, flags, via, &[log, 22, 33, 44]);
        let limit = p.s.kernel.os().layout().stacks.supervisor.start + STACK_LIMIT_ABOVE;
        let calls = logged(&mut p.s, log);
        assert_eq!(calls.len(), 2, "over one ground and the other");
        for call in calls {
            assert_eq!(call[1..5], [log, 22, 33, 44], "the words given it");
            assert_eq!(call[11], limit, "its stack's limit");
        }
        assert_eq!(p.shown().expect("told").look, Look::Band, "it drew nothing");
    }
}

/// A SWI there is not draws nothing, and the drag goes on, its box marked
/// out; so does one of an object larger than the desktop shows.
#[test]
fn an_object_that_cannot_be_shown_leaves_its_box_to_drag() {
    let mut p = pressed();
    drags_object(&mut p, 5, 0x3_FFFF, &[0; 10]);
    let shown = p.shown().expect("told");
    assert_eq!(
        (shown.look, shown.bounds),
        (Look::Band, Some([20, 20, 1221, 921]))
    );
    assert_eq!(let_go(&mut p), [420, 420, 500, 480]);
    let mut p = pressed();
    let wide = 2 * DRAG_PICTURE_MOST.cast_signed();
    let rect = [-400, 400, -400 + wide, 402].map(i32::cast_unsigned);
    p.s.kernel.os().write_words(BOX_AT, &rect).expect("the box");
    drags_object(&mut p, 0, SPRITE_OP, &sprite_words());
    let shown = p.shown().expect("told");
    assert_eq!(shown.look, Look::Band);
    assert_eq!(shown.corners[0], (-400, 404));
}

/// What a program's own memory refuses is its own abort, its output put back
/// where it was.
#[test]
fn an_abort_drawing_a_picture_is_its_program_s() {
    let mut p = pressed();
    let unmapped = 0x3F00_0000;
    for (number, given) in [
        (drag_a_sprite::START, [5, AREA, unmapped, BOX_AT, LIMITS_AT]),
        (
            drag_a_sprite::START,
            [5, AREA, NAME_AT, unmapped, LIMITS_AT],
        ),
        (
            drag_a_sprite::START,
            [0x25, AREA, NAME_AT, BOX_AT, unmapped],
        ),
        (
            drag_an_object::START,
            [5, SPRITE_OP, unmapped, BOX_AT, LIMITS_AT],
        ),
        (
            drag_an_object::START,
            [FUNCTION, unmapped, BOX_AT, BOX_AT, LIMITS_AT],
        ),
    ] {
        let mut regs = Regs::default();
        regs.r[..5].copy_from_slice(&given);
        let aborted = p.s.kernel.os().perform(X | number, &mut regs);
        assert!(
            matches!(aborted, Err(Fail::Unwind(_))),
            "{given:X?}: {aborted:?}"
        );
        assert_eq!(p.shown(), None, "{given:X?}: none begun");
    }
    // Output is the screen's again: what is drawn now shows in the window.
    drags_object(&mut p, SOLID, SPRITE_OP, &sprite_words());
    assert_eq!(p.shown().expect("told").look, Look::Picture([41, 31]));
}

/// Only a task drags, as only a task has windows.
#[test]
fn a_program_that_is_no_task_is_refused_a_picture() {
    let mut p = pressed();
    let task = swi(&mut p.s, wimp::READ_SYS_INFO, &[5]).expect("it").r[0];
    swi(&mut p.s, wimp::CLOSE_DOWN, &[task, TASK]).expect("closed");
    let given = [5, AREA, NAME_AT, BOX_AT, LIMITS_AT];
    for start in [drag_a_sprite::START, drag_an_object::START] {
        assert!(swi_number(&mut p.s, start, &given).is_err());
        let past = start + 2;
        let refused = swi_number(&mut p.s, past, &given).map(|regs| regs.r[0]);
        assert_eq!(refused, Err(0x110), "past its last");
    }
}
