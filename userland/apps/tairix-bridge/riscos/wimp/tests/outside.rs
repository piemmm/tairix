//! What a task draws on the screen between its redraws: put on the screen it
//! finds its windows on, seen in them as its turn ends, and in no window but
//! its own, whichever way it reaches the screen and however many colours it
//! sees the desktop in.

mod common;

use common::{basic, initialise, launched, poll, swi, wimp_session, BLOCK, NOT_HERE, TASK};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::memory::SCREEN;
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_kernel::swi::os::{PLOT, READ_POINT, WRITE_C};
use tairix_riscos_kernel::swi::wimp;

/// A window's block's words, and those `Wimp_OpenWindow` takes.
const DEFINITION_WORDS: usize = 22;
const FURNISHED: u32 = 0xFF00_0002;
const TOP: u32 = u32::MAX;
const MORE: u32 = u32::MAX;
const REDRAW: u32 = 1;
const NULLS_MASKED: u32 = 1;
/// The window most tests draw in: at two OS units a pixel, 200 by 150.
const VISIBLE: [i32; 4] = [200, 200, 600, 500];
/// `PLOT`'s move, and its point.
const MOVE: u32 = 4;
const POINT: u32 = 69;
/// `GCOL`'s actions: store, and exclusive-OR.
const STORE: u32 = 0;
const EOR: u32 = 3;

/// Window `handle` opened at `visible`, in front of every other of its
/// stack: nested in `parent`, where there is one.
fn open(s: &mut Session, handle: u32, visible: [i32; 4], parent: Option<u32>) {
    let mut block = vec![handle];
    block.extend(visible.map(i32::cast_unsigned));
    block.extend([0, 0, TOP]);
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    let nested = parent.map_or([0; 3], |parent| [TASK, parent, 0]);
    let [task, parent, linkage] = nested;
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK, task, parent, linkage]).expect("opened");
}

/// A window of the caller's task, its work area white, open at `visible` and
/// drawn: its handle.
fn window(s: &mut Session, visible: [i32; 4], parent: Option<u32>) -> u32 {
    let mut words = vec![0; DEFINITION_WORDS];
    words[..4].copy_from_slice(&visible.map(i32::cast_unsigned));
    words[6] = TOP;
    words[7] = FURNISHED;
    words[8] = u32::from_le_bytes([7, 2, 7, 0]);
    words[9] = u32::from_le_bytes([3, 1, 12, 0]);
    words[10..14].copy_from_slice(&[0, -1000, 1000, 0].map(i32::cast_unsigned));
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    let handle = swi(s, wimp::CREATE_WINDOW, &[0, BLOCK]).expect("made").r[0];
    open(s, handle, visible, parent);
    drawn(s);
    handle
}

/// Every redraw a poll asks for, each run to its end.
fn drawn(s: &mut Session) {
    loop {
        match poll(s, NULLS_MASKED) {
            Ok((REDRAW, block)) => redrawn(s, block[0]),
            Ok(_) => {}
            Err(NOT_HERE) => return,
            Err(other) => panic!("polled: {other:#X}"),
        }
    }
}

/// Window `handle` drawn again, nothing of the task's in it.
fn redrawn(s: &mut Session, handle: u32) {
    s.kernel
        .os()
        .write_words(BLOCK, &[handle])
        .expect("the block");
    let mut more = swi(s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun").r[0];
    while more == MORE {
        more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("next").r[0];
    }
}

/// The rows of each window drawn on since this was last asked, as the
/// session asks it at each turn's end.
fn told(s: &mut Session) -> Vec<(u32, u32, u32)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's");
    let mut rows = Vec::new();
    (desktop.damage)(&mut os, &mut |window, first, last| {
        rows.push((window, first, last));
    });
    rows
}

/// The pixel `x` across and `y` down window `handle` as the desktop shows
/// it, `&RRGGBB`.
fn shown(s: &mut Session, handle: u32, (x, y): (u32, u32)) -> u32 {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's");
    let mut line = Vec::new();
    (desktop.line)(&mut os, handle, y, &mut line).expect("the row");
    line[x as usize]
}

/// Where the pixel `x` across and `y` down the window open at `visible` is
/// on the screen, in OS units.
fn on_screen(visible: [i32; 4], (x, y): (u32, u32)) -> [u32; 2] {
    let (x, y) = (2 * x.cast_signed(), 2 * y.cast_signed());
    [visible[0] + x, visible[3] - y - 2].map(i32::cast_unsigned)
}

/// `GCOL action, colour`.
fn colour(s: &mut Session, action: u32, colour: u32) {
    for byte in [18, action, colour] {
        swi(s, WRITE_C, &[byte]).expect("the colour");
    }
}

/// The pixel at `at` in the window open at `visible` plotted.
fn plot(s: &mut Session, visible: [i32; 4], at: (u32, u32)) {
    let [x, y] = on_screen(visible, at);
    swi(s, PLOT, &[POINT, x, y]).expect("a point");
}

/// A session of a task whose desktop has `depth`.
fn task(depth: Depth) -> Session {
    let mut s = wimp_session();
    s.kernel.os().set_desktop_depth(depth).expect("its depth");
    initialise(&mut s, "Probe", Some(&[]));
    s
}

/// The number that draws black at `depth`, as the Wimp and `GCOL` have it.
const fn black(depth: Depth) -> u32 {
    match depth {
        Depth::Bits4 => 7,
        Depth::Bits8 | Depth::Bits32 => 0,
    }
}

/// The screen scribbled over as another task's drawing leaves it.
fn others_draw(s: &mut Session) {
    let mut os = s.kernel.os();
    let (start, size) = os.area_extent(SCREEN).expect("the screen");
    os.free_screen();
    os.fill(start, size, 0x55).expect("drawn over");
}

/// The screen given the task as a Wimp call leaves it: held back.
fn between_calls(s: &mut Session) {
    assert_eq!(poll(s, NULLS_MASKED), Err(NOT_HERE), "nothing waits");
    assert!(s.kernel.os().screen_held_back());
}

const WHITE: u32 = 0xFF_FFFF;

#[test]
fn what_a_task_draws_between_redraws_shows_in_its_window_as_its_turn_ends() {
    for depth in Depth::ALL {
        let mut s = task(depth);
        let handle = window(&mut s, VISIBLE, None);
        others_draw(&mut s);
        between_calls(&mut s);
        told(&mut s);
        colour(&mut s, STORE, black(depth));
        plot(&mut s, VISIBLE, (30, 40));
        // Past its window, where nothing is its own.
        plot(&mut s, VISIBLE, (250, 40));
        let rows = told(&mut s);
        assert!(
            !rows.is_empty(),
            "{depth:?}: told without a call of the Wimp"
        );
        assert!(
            rows.iter()
                .all(|&(window, first, last)| window == handle && last - first < 16),
            "{depth:?}: {rows:?}, about the row it drew on"
        );
        assert!(rows
            .iter()
            .any(|&(_, first, last)| (first..=last).contains(&40)));
        assert_ne!(shown(&mut s, handle, (30, 40)), WHITE, "{depth:?}");
        for beside in [(29, 40), (31, 40), (30, 39), (30, 41), (199, 40)] {
            assert_eq!(shown(&mut s, handle, beside), WHITE, "{depth:?} {beside:?}");
        }
        assert_eq!(told(&mut s), [], "{depth:?}: once");
    }
}

/// A line pulled out under the pointer is inverted onto the screen and off
/// again, so the screen has to hold its window's own pixels first, whatever
/// other tasks have drawn there since.
#[test]
fn a_point_inverted_twice_leaves_its_window_as_it_was() {
    for depth in Depth::ALL {
        let mut s = task(depth);
        let handle = window(&mut s, VISIBLE, None);
        others_draw(&mut s);
        between_calls(&mut s);
        // White is 0 or 255 by number, and every colour's by its bits.
        let inverting = if depth == Depth::Bits32 { 63 } else { 7 };
        colour(&mut s, EOR, inverting);
        plot(&mut s, VISIBLE, (100, 75));
        told(&mut s);
        assert_ne!(shown(&mut s, handle, (100, 75)), WHITE, "{depth:?}: on");
        // Its next turn: another task has drawn over the screen meanwhile.
        others_draw(&mut s);
        between_calls(&mut s);
        plot(&mut s, VISIBLE, (100, 75));
        told(&mut s);
        assert_eq!(shown(&mut s, handle, (100, 75)), WHITE, "{depth:?}: off");
    }
}

/// A task set aside part way through its drawing finds its windows on the
/// screen again, though a program that is no task has written over it since.
#[test]
fn a_task_set_aside_as_it_draws_finds_its_windows_on_the_screen_again() {
    let mut s = task(Depth::Bits32);
    let handle = window(&mut s, VISIBLE, None);
    between_calls(&mut s);
    colour(&mut s, EOR, 63);
    plot(&mut s, VISIBLE, (100, 75));
    told(&mut s);
    assert_ne!(shown(&mut s, handle, (100, 75)), WHITE, "on");
    let drawing = s.kernel.os().context();
    launched(&mut s);
    others_draw(&mut s);
    s.kernel
        .os()
        .switch_context(drawing)
        .expect("its next turn");
    plot(&mut s, VISIBLE, (100, 75));
    told(&mut s);
    assert_eq!(shown(&mut s, handle, (100, 75)), WHITE, "and off");
}

#[test]
fn a_task_reads_its_windows_own_pixels_between_redraws() {
    for (depth, white) in [
        (Depth::Bits4, 0),
        (Depth::Bits8, 63),
        (Depth::Bits32, WHITE),
    ] {
        let mut s = task(depth);
        window(&mut s, VISIBLE, None);
        told(&mut s);
        others_draw(&mut s);
        between_calls(&mut s);
        let at = on_screen(VISIBLE, (10, 10));
        let read = swi(&mut s, READ_POINT, &at).expect("read");
        assert_eq!(read.r[2], white, "{depth:?}");
        assert_eq!(told(&mut s), [], "{depth:?}: reading draws nothing");
    }
}

/// A program's own loads and stores of the screen's memory do as the
/// drivers' do.
#[test]
fn a_task_s_own_code_reaches_its_windows_on_the_screen() {
    let mut s = task(Depth::Bits32);
    let handle = window(&mut s, VISIBLE, None);
    others_draw(&mut s);
    between_calls(&mut s);
    let desktop = s.kernel.os().desktop_screen();
    let (start, _) = s.kernel.os().area_extent(SCREEN).expect("the screen");
    let [x, y] = on_screen(VISIBLE, (60, 20));
    let row = desktop.height - 1 - y / 2;
    let at = start + (row * desktop.width + x / 2) * 4;
    // Its window's pixel read, then a red one put there.
    let program = format!(
        "10DIM C% 64,R% 4:P%=C%:[OPT 0:LDR R2,[R0]:STR R2,[R3]:STR R1,[R0]:MOV PC,R14:]\n\
         20A%=&{at:X}:B%=&FF:D%=R%:CALL C%:!&9F00=!R%:END"
    );
    let outcome = basic(&mut s, &program, 1 << 22);
    assert!(
        matches!(outcome, Outcome::Ended(Ended::Exit { .. })),
        "{outcome:?}"
    );
    told(&mut s);
    assert_eq!(
        s.kernel.os().read_word(0x9F00).map(|word| word & 0xFF_FFFF),
        Ok(WHITE),
        "read"
    );
    assert_eq!(shown(&mut s, handle, (60, 20)), 0xFF_0000);
    assert_eq!(shown(&mut s, handle, (61, 20)), WHITE);
}

#[test]
fn where_two_of_its_windows_overlap_the_one_in_front_is_drawn_in() {
    const FRONT: [i32; 4] = [400, 300, 800, 700];
    let mut s = task(Depth::Bits32);
    let back = window(&mut s, VISIBLE, None);
    let front = window(&mut s, FRONT, None);
    colour(&mut s, STORE, 0);
    // The same place in each, and one only the back window shows at.
    plot(&mut s, VISIBLE, (120, 20));
    plot(&mut s, VISIBLE, (20, 140));
    told(&mut s);
    let in_front = (120 - (400 - 200) / 2, 20 + (700 - 500) / 2);
    assert_ne!(shown(&mut s, front, in_front), WHITE);
    assert_eq!(shown(&mut s, back, (120, 20)), WHITE, "covered there");
    assert_ne!(shown(&mut s, back, (20, 140)), WHITE);
}

/// A nested window's content is its own, shown in its top-level window.
#[test]
fn what_is_drawn_over_a_nested_window_is_drawn_in_it() {
    const NESTED: [i32; 4] = [300, 300, 400, 400];
    let mut s = task(Depth::Bits32);
    let top = window(&mut s, VISIBLE, None);
    let nested = window(&mut s, NESTED, Some(top));
    told(&mut s);
    colour(&mut s, STORE, 0);
    plot(&mut s, NESTED, (10, 10));
    assert!(told(&mut s).iter().all(|&(window, ..)| window == top));
    let drawn = shown(&mut s, nested, (10, 10));
    assert_ne!(drawn, WHITE, "in its own surface");
    let within = (10 + (300 - 200) / 2, 10 + (500 - 400) / 2);
    assert_eq!(shown(&mut s, top, within), drawn, "and where it shows");
    // Drawn again, the top-level window holds nothing of it under the
    // nested one, which still shows it.
    redrawn(&mut s, top);
    told(&mut s);
    assert_eq!(shown(&mut s, top, within), drawn);
}

/// Only a call that moves or draws a window takes the screen back: one that
/// reads leaves a line half pulled out as it is.
#[test]
fn a_call_that_only_reads_leaves_the_task_the_screen() {
    let mut s = task(Depth::Bits32);
    let handle = window(&mut s, VISIBLE, None);
    colour(&mut s, STORE, 0);
    plot(&mut s, VISIBLE, (5, 5));
    assert!(s.kernel.os().screen_used());
    for reads in [
        wimp::GET_POINTER_INFO,
        wimp::GET_WINDOW_STATE,
        wimp::READ_SYS_INFO,
    ] {
        let mut os = s.kernel.os();
        os.write_words(BLOCK, &[handle]).expect("the block");
        swi(&mut s, reads, &[0, BLOCK]).expect("read");
        assert!(s.kernel.os().screen_used(), "SWI &{reads:X}");
    }
    open(&mut s, handle, VISIBLE.map(|edge| edge + 100), None);
    assert!(s.kernel.os().screen_held_back());
    told(&mut s);
    assert_ne!(
        shown(&mut s, handle, (5, 5)),
        WHITE,
        "taken before it moved"
    );
}

/// A program in a mode of its own has a screen of its own, and one that is
/// no task none of the Wimp's windows: neither is held back.
#[test]
fn only_a_task_on_the_desktop_has_the_screen_held_back() {
    let mut s = task(Depth::Bits32);
    window(&mut s, VISIBLE, None);
    between_calls(&mut s);
    for byte in [22, 12] {
        swi(&mut s, WRITE_C, &[byte]).expect("mode 12");
    }
    assert!(!s.kernel.os().screen_held_back() && !s.kernel.os().screen_used());
    swi(&mut s, PLOT, &[MOVE, 0, 0]).expect("moved");
    swi(&mut s, PLOT, &[POINT, 0, 0]).expect("drawn on its own");
    assert!(!s.kernel.os().screen_used());
}
