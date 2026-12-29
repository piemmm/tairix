//! Backdrop windows: where RISC OS 5.30 was probed stacking one, and one that
//! covers the screen shown the desktop as what is drawn on it alone, as
//! programs from before RISC OS 3 draw on the desktop.

mod common;

use common::{bar_session, drain, input, open, redraw, swi, Window, BLOCK};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::wimp::handle::{BACKMOST, BENEATH, NONE};
use tairix_riscos_kernel::desktop::wimp::reason::MOUSE_CLICK;
use tairix_riscos_kernel::desktop::wimp::window::{BACKDROP, NEW_FORMAT, TITLE};
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::input::buttons::MENU;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::swi::os::PLOT;
use tairix_riscos_kernel::swi::wimp;

/// The window `DeskDuck` opens, on a screen of 640 by 480 pixels: over all of
/// it above the icon bar, in the grey RISC OS's desktop was.
const DESK: [i32; 4] = [0, 136, 1280, 960];
const DESK_FLAGS: u32 = 0x8C0;
const GREY: u8 = 4;
const RED: u32 = 11;
/// Red as the desktop takes it.
const SHOWN_RED: u32 = 0xFFDD_0000;
/// `OS_Plot`'s codes that move, and fill a rectangle.
const MOVE_TO: u32 = 4;
const FILL: u32 = 101;
/// A button type told of each click.
const CLICK: u32 = 3;

fn desk(visible: [i32; 4], flags: u32, ground: u8) -> Window {
    Window {
        visible,
        extent: [0, -960, 1280, 0],
        flags,
        kind: CLICK,
        ground,
    }
}

/// `made` open at the back of a session's screen, drawn as far as it asks.
fn opened(made: &Window) -> (Session, u32) {
    let mut s = bar_session();
    let handle = made.create(&mut s);
    open(&mut s, handle, made.visible, BACKMOST);
    drain(&mut s);
    (s, handle)
}

/// `rect` of the screen filled with Wimp colour `colour` in window `handle`
/// as its task updates it, the window's origin the screen's.
fn fill(s: &mut Session, handle: u32, rect: [i32; 4], colour: u32) {
    let [x0, y0, x1, y1] = rect;
    let mut words = vec![handle];
    words.extend([x0, y0 - 960, x1, y1 - 960].map(i32::cast_unsigned));
    s.kernel.os().write_words(BLOCK, &words).expect("the box");
    let mut more = swi(s, wimp::UPDATE_WINDOW, &[0, BLOCK]).expect("begun").r[0];
    while more != 0 {
        swi(s, wimp::SET_COLOUR, &[colour]).expect("set");
        for (code, x, y) in [(MOVE_TO, x0, y0), (FILL, x1 - 2, y1 - 2)] {
            swi(s, PLOT, &[code, x.cast_unsigned(), y.cast_unsigned()]).expect("plotted");
        }
        more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("next").r[0];
    }
}

/// A window as the desktop is told it: its handle, where it shows, its
/// pixels, and whether it is a backdrop.
type Shown = (u32, [i32; 4], [u32; 2], bool);

/// What changes as the windows do, and each window open, frontmost first.
fn told(s: &mut Session) -> (u64, Vec<Shown>) {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let generation = (desktop.generation)(&mut os);
    let mut open = Vec::new();
    (desktop.windows)(&mut os, &mut |view| {
        let backdrop = view.furniture & BACKDROP != 0;
        open.push((view.handle, view.visible, view.pixels, backdrop));
    });
    (generation, open)
}

/// The rows of window `handle` told drawn on since this last asked.
fn damaged(s: &mut Session, handle: u32) -> Vec<(u32, u32)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut runs = Vec::new();
    (desktop.damage)(&mut os, &mut |window, first, last| {
        if window == handle {
            runs.push((first, last));
        }
    });
    runs
}

/// Row `row` of window `handle` as the desktop is given it: each run of one
/// colour, and its pixels.
fn row(s: &mut Session, handle: u32, row: u32) -> Vec<(u32, usize)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut pixels = Vec::new();
    (desktop.line)(&mut os, handle, row, &mut pixels).expect("read");
    pixels
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0], run.len()))
        .collect()
}

/// `DeskDuck`'s duck walked along the foot of its window: rubbed out in the
/// desktop's grey behind it, and drawn on.
#[test]
fn a_backdrop_is_shown_as_what_is_drawn_on_it_and_follows_that() {
    let (mut s, desk) = opened(&desk(DESK, DESK_FLAGS, GREY));
    assert_eq!(told(&mut s).1, [], "nothing drawn, nothing shown");
    fill(&mut s, desk, [400, 136, 528, 212], RED);
    let shows = (desk, [384, 128, 576, 256], [96, 64], true);
    let (before, open) = told(&mut s);
    assert_eq!(open, [shows]);
    assert_eq!(damaged(&mut s, desk), [(0, 63)], "all of it at first");
    assert_eq!(row(&mut s, desk, 21), [(0, 96)]);
    let duck = [(0, 8), (SHOWN_RED, 64), (0, 24)];
    assert_eq!(row(&mut s, desk, 22), duck);
    assert_eq!(row(&mut s, desk, 59), duck);
    assert_eq!(row(&mut s, desk, 60), [(0, 96)], "past the window's foot");

    fill(&mut s, desk, [400, 136, 408, 212], GREY.into());
    fill(&mut s, desk, [408, 136, 536, 212], RED);
    assert_eq!(told(&mut s), (before, vec![shows]), "still where it was");
    assert_eq!(damaged(&mut s, desk), [(22, 59)], "the duck's own rows");
    assert_eq!(
        row(&mut s, desk, 30),
        [(0, 12), (SHOWN_RED, 64), (0, 20)],
        "and none of the grey it left"
    );

    fill(&mut s, desk, [408, 136, 536, 212], GREY.into());
    fill(&mut s, desk, [448, 136, 576, 212], RED);
    let (after, open) = told(&mut s);
    assert_ne!(after, before);
    assert_eq!(open, [(desk, [448, 128, 640, 256], [96, 64], true)]);
    assert_eq!(damaged(&mut s, desk), [(0, 63)]);

    fill(&mut s, desk, [448, 136, 576, 212], GREY.into());
    let (rubbed_out, open) = told(&mut s);
    assert_eq!((rubbed_out, open.len()), (after, 1), "left showing nothing");
    assert_eq!(row(&mut s, desk, 30), [(0, 96)]);
}

#[test]
fn a_click_on_what_is_drawn_is_where_it_shows_in_the_window() {
    let (mut s, desk) = opened(&desk(DESK, DESK_FLAGS, GREY));
    fill(&mut s, desk, [400, 136, 528, 212], RED);
    let _ = told(&mut s);
    let press = |buttons| InputEvent::Over {
        window: desk,
        x: 18,
        y: 27,
        buttons,
    };
    input(&mut s, press(0));
    input(&mut s, press(MENU));
    let given = drain(&mut s);
    let click = given.iter().find(|(reason, _)| *reason == MOUSE_CLICK);
    let (_, [x, y, buttons, window, ..]) = click.expect("a click");
    assert_eq!((*x, *y, *buttons, *window), (420, 200, MENU, desk));
}

/// Its ground is told from what is drawn at every depth its task may see the
/// desktop at, tiled or not, and in another palette.
#[test]
fn a_backdrops_own_ground_never_shows() {
    for depth in Depth::ALL {
        for ground in [GREY, 0, 1, 255] {
            let mut s = bar_session();
            s.kernel.os().set_desktop_depth(depth).expect("its depth");
            drain(&mut s);
            let desk = desk(DESK, DESK_FLAGS, ground).create(&mut s);
            open(&mut s, desk, DESK, BACKMOST);
            drain(&mut s);
            assert_eq!(told(&mut s).1, [], "{depth:?} on {ground}");
            fill(&mut s, desk, [400, 400, 500, 500], RED);
            assert_eq!(told(&mut s).1.len(), 1, "{depth:?} on {ground}");
            assert_eq!(row(&mut s, desk, 0).len(), 1);
            let mut words = vec![desk];
            words.extend([0, -960, 1280, 0].map(i32::cast_unsigned));
            swi(&mut s, wimp::FORCE_REDRAW, &words).expect("forced");
            redraw(&mut s, desk);
            for y in 0..told(&mut s).1[0].2[1] {
                assert_eq!(row(&mut s, desk, y), [(0, 64)], "{depth:?} on {ground}");
            }
        }
    }
}

#[test]
fn a_backdrops_ground_is_its_own_in_another_palette() {
    let (mut s, desk) = opened(&desk(DESK, DESK_FLAGS, GREY));
    fill(&mut s, desk, [400, 400, 500, 500], RED);
    let mut palette = [0; 20];
    swi(&mut s, wimp::READ_PALETTE, &[0, BLOCK]).expect("read");
    let mut os = s.kernel.os();
    os.read_words(BLOCK, &mut palette).expect("the palette");
    palette[usize::from(GREY)] = 0x3060_9000;
    os.write_words(BLOCK, &palette).expect("the palette");
    let shows = told(&mut s).1;
    swi(&mut s, wimp::SET_PALETTE, &[0, BLOCK]).expect("set");
    for drawn_again in [false, true] {
        if drawn_again {
            drain(&mut s);
        }
        assert_eq!(told(&mut s).1, shows, "drawn again: {drawn_again}");
        for y in 0..shows[0].2[1] {
            assert_eq!(row(&mut s, desk, y), [(0, 64)], "and showing nothing");
        }
    }
}

/// One is told whole that has anything of its own but its work area and a
/// border, that leaves some of the screen, or that is not at the back.
#[test]
fn only_a_bare_window_at_the_back_over_all_the_screen_is_told_as_what_is_drawn_on_it() {
    let bare = [
        (DESK, true),
        ([0, 0, 1280, 960], true),
        ([2, 168, 1278, 958], true),
        ([0, 170, 1280, 960], false),
        ([4, 136, 1280, 960], false),
        ([0, 136, 1276, 960], false),
        ([0, 136, 1280, 956], false),
    ];
    for (visible, stands) in bare {
        let (mut s, desk) = opened(&desk(visible, DESK_FLAGS, GREY));
        let whole = [(visible[2] - visible[0]) / 2, (visible[3] - visible[1]) / 2];
        let whole = whole.map(i32::cast_unsigned);
        let expected = if stands {
            vec![]
        } else {
            vec![(desk, visible, whole, false)]
        };
        assert_eq!(told(&mut s).1, expected, "{visible:?}");
    }
    let (mut s, kept) = opened(&desk(DESK, NEW_FORMAT | BACKDROP, GREY));
    fill(&mut s, kept, [400, 400, 500, 500], RED);
    assert!(
        told(&mut s).1[0].3,
        "kept on the screen, its border holds it a pixel short of the edges"
    );
    for flags in [
        DESK_FLAGS & !BACKDROP,
        NEW_FORMAT | TITLE | BACKDROP | 1 << 6,
    ] {
        let (mut s, desk) = opened(&desk(DESK, flags, GREY));
        assert_eq!(
            told(&mut s).1,
            [(desk, DESK, [640, 412], false)],
            "{flags:#X}"
        );
    }
}

/// One with a window nested in it is told whole while that is open there.
#[test]
fn a_backdrop_with_a_window_nested_in_it_is_told_whole() {
    let (mut s, desk) = opened(&desk(DESK, DESK_FLAGS, GREY));
    fill(&mut s, desk, [400, 400, 500, 500], RED);
    assert!(told(&mut s).1[0].3);
    let child = Window {
        visible: [200, 200, 400, 400],
        extent: [0, -200, 200, 0],
        flags: NEW_FORMAT,
        kind: CLICK,
        ground: 0,
    };
    let child = child.create(&mut s);
    let mut words = vec![child];
    words.extend([200, 200, 400, 400, 0, 0].map(i32::cast_unsigned));
    words.push(NONE);
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    swi(
        &mut s,
        wimp::OPEN_WINDOW,
        &[0, BLOCK, common::TASK, desk, 0],
    )
    .expect("nested");
    drain(&mut s);
    assert_eq!(told(&mut s).1, [(desk, DESK, [640, 412], false)]);
    s.kernel.os().write_word(BLOCK, child).expect("the handle");
    swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
    drain(&mut s);
    assert_eq!(
        told(&mut s).1,
        [(desk, [384, 384, 512, 512], [64, 64], true)],
        "what was drawn on it still there"
    );
}

/// Where `Wimp_OpenWindow` puts windows by turns, as RISC OS 5.30 was probed
/// stacking them: P and Q plain, K and L backdrops, each step what is opened
/// and behind what, then the stack from the front.
#[test]
fn windows_are_stacked_against_backdrops_as_risc_os_stacks_them() {
    let steps: [(char, &str, &str); 19] = [
        ('P', "front", "P"),
        ('K', "back", "PK"),
        ('Q', "back", "PQK"),
        ('L', "back", "PQLK"),
        ('P', "back", "QPLK"),
        ('P', "K", "QLKP"),
        ('P', "L", "QLPK"),
        ('P', "Q", "QPLK"),
        ('K', "front", "KQPL"),
        ('P', "back", "PKQL"),
        ('P', "K", "KPQL"),
        ('Q', "K", "KQPL"),
        ('L', "P", "KQPL"),
        ('P', "L", "KQLP"),
        ('K', "beneath", "QLPK"),
        ('P', "beneath", "QLKP"),
        ('K', "back", "QKLP"),
        ('L', "back", "QLKP"),
        ('P', "P", "QLKP"),
    ];
    let mut s = bar_session();
    let at = [300, 300, 500, 500];
    let handles = [('P', 0), ('Q', 0), ('K', BACKDROP), ('L', BACKDROP)].map(|(name, flags)| {
        let made = Window {
            visible: at,
            extent: [0, -200, 200, 0],
            flags: NEW_FORMAT | flags,
            kind: CLICK,
            ground: 0,
        };
        (name, made.create(&mut s))
    });
    let handle = |wanted: char| {
        let found = handles.iter().find(|(name, _)| *name == wanted);
        found.expect("one of them").1
    };
    for (n, (opened, behind, stack)) in steps.into_iter().enumerate() {
        let behind_what = match behind {
            "front" => NONE,
            "back" => BACKMOST,
            "beneath" => BENEATH,
            name => handle(name.chars().next().expect("a name")),
        };
        open(&mut s, handle(opened), at, behind_what);
        let names: String = told(&mut s)
            .1
            .iter()
            .filter_map(|(shown, ..)| handles.iter().find(|(_, open)| open == shown))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(names, stack, "step {n}: {opened} behind {behind}");
    }
}
