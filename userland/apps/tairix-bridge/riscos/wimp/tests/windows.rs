//! The Window Manager's windows, icons and redraws, held to what genuine
//! RISC OS 5.30 was probed giving: odd window handles, the state flags an
//! opening and closing leave, the outline its furniture gives, a window's
//! block read back, icons numbered from nought, the redraws a poll asks for
//! in the Wimp's order, and what a task draws held in its window's surface.

mod common;

use common::sprites::{named, with_sprites, AREA, NAME_AT};
use common::{
    bar_session, block, drained_with, font_session, found, initialise, pixel, poll, surface, swi,
    swi_number, wimp_session, BLOCK,
};
use std::sync::LazyLock;

use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{command, modules_with, Session, DISC};
use tairix_riscos_kernel::desktop::{Depth, DesktopScreen};
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Outcome, Wait};
use tairix_riscos_kernel::swi::os::{
    BYTE, PLOT, READ_MODE_VARIABLE, READ_POINT, READ_VDU_VARIABLES, SCREEN_MODE, SPRITE_OP, WRITE_C,
};
use tairix_riscos_kernel::swi::{font, wimp};

/// Where a test writes what it asks of the drivers, the answers after it.
const ASKED: u32 = 0xA300;
/// Where a test writes a window's block.
const DEFINITION: u32 = 0xA000;
/// A window block's words before its icons.
const DEFINITION_WORDS: usize = 22;
/// Furniture of every kind, in the new format, and moveable.
const FURNISHED: u32 = 0xFF00_0002;
const AUTO_REDRAW: u32 = 1 << 4;
const NO_BOUNDS: u32 = 1 << 6;
const OPEN: u32 = 1 << 16;
const FULLY_VISIBLE: u32 = 1 << 17;
/// Black on grey titles, black on light grey work areas, cream focus.
const COLOURS: [u8; 8] = [7, 2, 7, 1, 3, 1, 12, 0];
const TOP: u32 = u32::MAX;
const VISIBLE: [i32; 4] = [200, 200, 600, 500];
const EXTENT: [i32; 4] = [0, -1000, 1000, 0];
const MORE: u32 = u32::MAX;
const REDRAW: u32 = 1;
const OPEN_REQUEST: u32 = 2;
const USER_MESSAGE: u32 = 17;
const POLL_WORD: u32 = 1 << 22;
const NULLS_MASKED: u32 = 1;
const DELETED: u32 = 1 << 23;
const FILLED: u32 = 1 << 5;
const NEEDS_HELP: u32 = 1 << 7;
/// Where an icon's background colour lies in its flags.
const ICON_BACKGROUND_SHIFT: u32 = 28;
/// Wimp colours 0 and 1 and 11 as a surface holds them, each gun's four
/// bits repeated.
const WHITE: u32 = 0x00FF_FFFF;
const GREY: u32 = 0x00DD_DDDD;
const RED: u32 = 0x0000_00DD;
const ICON_BAR: u32 = u32::MAX;
const ICON_BAR_LEFT: u32 = u32::MAX - 1;
/// A text icon's block, its box from `x0` across 100 and up 40.
const fn text_icon(x0: i32, y0: i32) -> [u32; 8] {
    [
        x0.cast_unsigned(),
        y0.cast_unsigned(),
        (x0 + 100).cast_unsigned(),
        (y0 + 40).cast_unsigned(),
        0x0700_0019,
        u32::from_le_bytes(*b"Icon"),
        0,
        0,
    ]
}

/// `Wimp_SetColour`'s R0 for Wimp colour `colour` as the background.
const fn behind(colour: u32) -> u32 {
    colour | 0x80
}

fn words_of(rect: [i32; 4]) -> [u32; 4] {
    rect.map(i32::cast_unsigned)
}

/// A window's block: shown at `visible`, scrolled to its extent's top left,
/// with `flags` and `icons`.
fn definition(visible: [i32; 4], flags: u32, icons: &[[u32; 8]]) -> Vec<u32> {
    let mut words = vec![0; DEFINITION_WORDS];
    words[..4].copy_from_slice(&words_of(visible));
    words[6] = TOP;
    words[7] = flags;
    words[8] = u32::from_le_bytes([COLOURS[0], COLOURS[1], COLOURS[2], COLOURS[3]]);
    words[9] = u32::from_le_bytes([COLOURS[4], COLOURS[5], COLOURS[6], COLOURS[7]]);
    words[10..14].copy_from_slice(&words_of(EXTENT));
    words[14] = 0x19;
    words[16] = 1;
    words[18] = u32::from_le_bytes(*b"Test");
    words[21] = u32::try_from(icons.len()).expect("a count");
    words.extend(icons.iter().flatten());
    words
}

/// A window of the caller's task made from [`definition`]: its handle.
fn create(s: &mut Session, flags: u32, icons: &[[u32; 8]]) -> u32 {
    let words = definition(VISIBLE, flags, icons);
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// Where the program reading a window's record puts what it read.
const READ_AT: u32 = 0x9800;
/// The bytes of a window's definition, which its record's block holds.
const RECORD_BYTES: usize = DEFINITION_WORDS * 4;

/// A window's handle is a byte past its record in the RMA, as RISC OS 5.30
/// gives one: "Wind" and its task's number there, and the bytes around it
/// a program's own reads may reach, as a menu's tell its windows from its
/// submenus by the word before them.
#[test]
fn a_window_s_handle_is_a_byte_past_a_record_a_program_may_read() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Records", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    assert_eq!(handle & 3, 1, "odd, never a task's");
    // A block after its record, so the record's room cannot grow in place.
    s.kernel.os().rma_claim(64).expect("a block after it");
    let program = format!(
        "H%=&{handle:X}:!&{READ_AT:X}=H%!-1:!&{:X}=H%!3:!&{:X}=H%!-4",
        READ_AT + 4,
        READ_AT + 8
    );
    assert_eq!(
        common::basic(&mut s, &program, 1 << 20),
        Outcome::Ended(tairix_riscos_kernel::os::Ended::Exit { code: 0 }),
        "read through it as the program's own"
    );
    let read = |s: &mut Session| {
        let mut read = [0; 2];
        s.kernel
            .os()
            .read_words(READ_AT, &mut read)
            .expect("what it read");
        read
    };
    assert_eq!(read(&mut s), [u32::from_le_bytes(*b"Wind"), task & 0xFFFF]);
    for n in 0..4 {
        let mut block = vec![handle];
        block.extend(text_icon(16 * n, -40));
        s.kernel
            .os()
            .write_words(DEFINITION, &block)
            .expect("the icon");
        swi(&mut s, wimp::CREATE_ICON, &[0, DEFINITION]).expect("an icon");
    }
    // Whatever block a moved record left is taken and cleared.
    for _ in 0..4 {
        let mut os = s.kernel.os();
        let bytes = u32::try_from(RECORD_BYTES).expect("small");
        let taken = os.rma_claim(bytes).expect("a block");
        os.write_bytes(taken, &[0; RECORD_BYTES]).expect("cleared");
    }
    s.kernel
        .os()
        .write_words(READ_AT, &[0, 0])
        .expect("cleared");
    let again = common::basic(&mut s, &program, 1 << 20);
    assert!(matches!(again, Outcome::Ended(_)), "{again:?}");
    assert_eq!(
        read(&mut s),
        [u32::from_le_bytes(*b"Wind"), task & 0xFFFF],
        "where it was as its icons' room grew"
    );
}

/// The numbers of the dynamic areas holding windows' surfaces.
fn surface_areas(s: &mut Session) -> Vec<u32> {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut areas = Vec::new();
    let mut at = u32::MAX;
    loop {
        at = swi(s, DYNAMIC_AREA, &[3, at]).expect("enumerated").r[1];
        if at == u32::MAX {
            return areas;
        }
        let name = swi(s, DYNAMIC_AREA, &[2, at]).expect("read").r[8];
        let (text, _) = s
            .kernel
            .os()
            .read_until(name, 64, |b| b == 0)
            .expect("its name");
        if text == b"Wimp window" {
            areas.push(at);
        }
    }
}

/// The number of the dynamic area holding a window's surface.
fn surface_area(s: &mut Session) -> u32 {
    surface_areas(s).first().copied().expect("a window's area")
}

#[test]
fn a_task_closes_down_though_a_window_of_its_cannot_be_given_back() {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    // Any program may remove an area, its surface's among them.
    let area = surface_area(&mut s);
    swi(&mut s, DYNAMIC_AREA, &[1, area]).expect("removed");
    assert!(
        swi_number(&mut s, wimp::CLOSE_DOWN, &[task, common::TASK]).is_err(),
        "what it could not give back is told"
    );
    assert_eq!(
        swi(&mut s, wimp::READ_SYS_INFO, &[0]).expect("read").r[0],
        0,
        "and the task is gone all the same, so none waits on it"
    );
}

#[test]
fn a_poll_that_fails_part_way_leaves_the_next_poll_its_own() {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED | AUTO_REDRAW, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    drained_with(&mut s, NULLS_MASKED);
    let mut everything = vec![handle];
    everything.extend([0, -300, 400, 0].map(i32::cast_unsigned));
    swi(&mut s, wimp::FORCE_REDRAW, &everything).expect("forced");
    // With nothing to draw it in, the Wimp's own drawing of it fails.
    let area = surface_area(&mut s);
    swi(&mut s, DYNAMIC_AREA, &[1, area]).expect("removed");
    let mut masked = tairix_riscos_kernel::os::Regs::default();
    masked.r[..2].copy_from_slice(&[NULLS_MASKED, BLOCK]);
    assert!(
        s.kernel
            .os()
            .perform(tairix_riscos_kernel::swi::X | wimp::POLL, &mut masked)
            .is_err(),
        "the drawing's failure"
    );
    let _ = with_block(&mut s, wimp::DELETE_WINDOW, &[handle]);
    let word = s.kernel.os().rma_claim(4).expect("a word in the RMA");
    s.kernel.os().write_word(word, 7).expect("set");
    assert_eq!(
        swi_number(
            &mut s,
            wimp::POLL,
            &[NULLS_MASKED | POLL_WORD, BLOCK, 0, word]
        )
        .map(|regs| regs.r[0]),
        Ok(13),
        "the word this poll's own mask asks it to watch"
    );
}

#[test]
fn a_window_and_its_icons_are_charged_to_the_rma_and_given_back_with_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let before = common::rma_used(&mut s);
    let icons = vec![text_icon(0, 0); 100];
    let handle = create(&mut s, FURNISHED, &icons);
    let charged = common::rma_used(&mut s) - before;
    assert!(
        charged >= 88 + 100 * 32,
        "{charged} bytes for a definition and its hundred icons"
    );
    let block = [handle, 0, 0, 16, 16, 0x1700_0000, 0, 0, 0];
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi(&mut s, wimp::CREATE_ICON, &[0, BLOCK]).expect("one more icon");
    assert!(
        common::rma_used(&mut s) - before >= charged + 32,
        "and one more"
    );
    s.kernel.os().write_word(BLOCK, handle).expect("handle");
    swi(&mut s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("deleted");
    assert_eq!(common::rma_used(&mut s), before, "all of it given back");
}

#[test]
fn the_caret_s_window_and_those_it_is_nested_in_have_the_input_focus_as_genuine_risc_os_gives_it() {
    const FOCUS: u32 = 1 << 20;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let [front, back, inner] = [(); 3].map(|()| create(&mut s, FURNISHED, &[]));
    open(&mut s, front, VISIBLE, [0, 0], TOP);
    open(&mut s, back, [700, 300, 1100, 700], [0, 0], TOP);
    open_in(&mut s, inner, [750, 350, 900, 500], [0, 0], back, 0).expect("nested");
    let focused = |s: &mut Session| {
        [front, back, inner].map(|window| state(s, window).expect("its state")[7] & FOCUS != 0)
    };
    let caret = |s: &mut Session, window: u32, height: u32| {
        swi(
            s,
            wimp::SET_CARET_POSITION,
            &[
                window,
                u32::MAX,
                0,
                (-40i32).cast_unsigned(),
                height,
                u32::MAX,
            ],
        )
        .expect("placed");
    };
    // Probes 160 and 161.
    assert_eq!(focused(&mut s), [false; 3]);
    caret(&mut s, front, 40);
    assert_eq!(focused(&mut s), [true, false, false]);
    caret(&mut s, back, 0x28 | 1 << 25);
    assert_eq!(
        focused(&mut s),
        [false, true, false],
        "an invisible caret too"
    );
    caret(&mut s, inner, 40);
    assert_eq!(focused(&mut s), [false, true, true], "and its parent");
    swi(&mut s, wimp::SET_CARET_POSITION, &[u32::MAX]).expect("gone");
    assert_eq!(focused(&mut s), [false; 3]);
}

#[test]
fn bit_21_is_a_new_window_s_alone_whatever_mode_changes_come_after_as_genuine_risc_os_keeps_it() {
    const FORCE_ONCE: u32 = 1 << 21;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let [shown, left] = [(); 2].map(|()| create(&mut s, FURNISHED, &[]));
    open(&mut s, shown, VISIBLE, [0, 0], TOP);
    let forced = |s: &mut Session| {
        [shown, left].map(|window| state(s, window).expect("its state")[7] & FORCE_ONCE != 0)
    };
    assert_eq!(forced(&mut s), [false, true], "cleared as it opens");
    let mode = swi(&mut s, tairix_riscos_kernel::swi::os::SCREEN_MODE, &[1])
        .expect("read")
        .r[1];
    swi(&mut s, wimp::SET_MODE, &[mode]).expect("the desktop's");
    // Probes 167 and 168.
    assert_eq!(
        forced(&mut s),
        [false, true],
        "and left so by a mode change"
    );
}

#[test]
fn a_deleted_icon_keeps_its_block_until_no_icon_after_it_is_left_as_genuine_risc_os_keeps_it() {
    const SELECTED: u32 = 1 << 21;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let mut icons = vec![text_icon(0, 0); 5];
    for n in [0, 2, 3] {
        icons[n][4] |= SELECTED;
    }
    let handle = create(&mut s, FURNISHED, &icons);
    let deleted = |s: &mut Session, n: u32| {
        s.kernel
            .os()
            .write_words(BLOCK, &[handle, n])
            .expect("the icon");
        swi(s, wimp::DELETE_ICON, &[0, BLOCK]).expect("deleted");
    };
    let listed = |s: &mut Session, mask: u32, settings: u32| {
        let at = BLOCK + 0x100;
        swi(s, wimp::WHICH_ICON, &[handle, at, mask, settings]).expect("listed");
        let mut words = [0; 6];
        s.kernel.os().read_words(at, &mut words).expect("read");
        let end = words
            .iter()
            .position(|&word| word == u32::MAX)
            .expect("its end");
        words[..end].to_vec()
    };
    let flags = |s: &mut Session, n: u32| {
        s.kernel
            .os()
            .write_words(BLOCK, &[handle, n])
            .expect("the icon");
        swi(s, wimp::GET_ICON_STATE, &[0, BLOCK]).expect("read");
        s.kernel.os().read_word(BLOCK + 24).expect("its flags")
    };
    // Probes 158 and 159.
    deleted(&mut s, 2);
    assert_eq!(flags(&mut s, 2), 0x0720_0019 | DELETED, "its block, marked");
    assert_eq!(listed(&mut s, SELECTED, SELECTED), [0, 2, 3]);
    assert_eq!(listed(&mut s, SELECTED, 0), [1, 4]);
    assert_eq!(listed(&mut s, DELETED, DELETED), [2]);
    s.kernel
        .os()
        .write_words(BLOCK, &[handle, 2, 0, SELECTED])
        .expect("the change");
    swi(&mut s, wimp::SET_ICON_STATE, &[0, BLOCK]).expect("changed");
    assert_eq!(
        flags(&mut s, 2),
        0x0700_0019 | DELETED,
        "changed, still deleted"
    );
    assert_eq!(listed(&mut s, SELECTED, SELECTED), [0, 3]);
    deleted(&mut s, 4);
    assert_eq!(
        listed(&mut s, 0, 0),
        [0, 1, 2, 3],
        "the last one's place gone"
    );
    assert_eq!(flags(&mut s, 4), DELETED, "past the last");
    let block = [handle, 0, 0, 100, 40, 0x0700_0019, 0, 0, 0];
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    let made = swi(&mut s, wimp::CREATE_ICON, &[0, BLOCK]).expect("made").r[0];
    assert_eq!(made, 2, "the deleted one's place taken");
    assert_eq!(flags(&mut s, 2), 0x0700_0019);
}

#[test]
fn what_a_task_holds_is_given_back_as_the_window_manager_goes() {
    let mut s = wimp_session();
    let before = common::rma_used(&mut s);
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[text_icon(0, 0); 10]);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(surface_areas(&mut s).len(), 1);
    command(&mut s.kernel.os(), "RMReInit WindowManager").expect("re-initialised");
    assert_eq!(
        common::rma_used(&mut s),
        before,
        "the task's name and its window"
    );
    assert_eq!(surface_areas(&mut s), [], "the window's surface");
}

/// Window `handle` opened at `visible` and `scroll`, behind `behind`.
fn open(s: &mut Session, handle: u32, visible: [i32; 4], scroll: [i32; 2], behind: u32) {
    let [x0, y0, x1, y1] = words_of(visible);
    let block = [
        handle,
        x0,
        y0,
        x1,
        y1,
        scroll[0].cast_unsigned(),
        scroll[1].cast_unsigned(),
        behind,
    ];
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
}

/// SWI `number` with R1 a block holding `words`: the block's first words it
/// leaves, or its refusal's number.
fn with_block(s: &mut Session, number: u32, words: &[u32]) -> Result<[u32; 12], u32> {
    s.kernel.os().write_words(BLOCK, words).expect("the block");
    swi_number(s, number, &[0, BLOCK])?;
    let mut out = [0; 12];
    s.kernel.os().read_words(BLOCK, &mut out).expect("read");
    Ok(out)
}

/// `Wimp_GetWindowState`: the visible area, scroll offsets, the window in
/// front and the flags.
fn state(s: &mut Session, handle: u32) -> Result<[u32; 8], u32> {
    let out = with_block(s, wimp::GET_WINDOW_STATE, &[handle])?;
    Ok(out[1..9].try_into().expect("eight words"))
}

/// The rectangles of a redraw `number` begins with `words` in R1's block, in
/// screen units, the loop run to its end.
fn rectangles(s: &mut Session, number: u32, words: &[u32]) -> Vec<[i32; 4]> {
    s.kernel.os().write_words(BLOCK, words).expect("the block");
    let mut more = swi(s, number, &[0, BLOCK]).expect("begun").r[0];
    let mut rects = Vec::new();
    while more != 0 {
        assert_eq!(more, MORE);
        let mut rect = [0; 4];
        s.kernel
            .os()
            .read_words(BLOCK + 28, &mut rect)
            .expect("the rectangle");
        rects.push(rect.map(u32::cast_signed));
        more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("next").r[0];
    }
    rects
}

/// Window `handle`'s redraw, run to its end: its rectangles.
fn redrawn(s: &mut Session, handle: u32) -> Vec<[i32; 4]> {
    rectangles(s, wimp::REDRAW_WINDOW, &[handle])
}

#[test]
fn a_window_s_handle_is_odd_and_its_flags_follow_its_opening_and_closing() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    assert_eq!(handle & 1, 1, "never a task's");
    assert_eq!(
        state(&mut s, handle).map(|w| (w[6], w[7])),
        Ok((TOP, 0xFF20_0002))
    );
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    let open_state = state(&mut s, handle).expect("its state");
    assert_eq!(open_state[..4], words_of(VISIBLE));
    assert_eq!(
        (open_state[6], open_state[7]),
        (TOP, FURNISHED | OPEN | FULLY_VISIBLE)
    );
    with_block(&mut s, wimp::CLOSE_WINDOW, &[handle]).expect("closed");
    assert_eq!(
        state(&mut s, handle).map(|w| (w[6], w[7])),
        Ok((TOP, FURNISHED))
    );
    with_block(&mut s, wimp::DELETE_WINDOW, &[handle]).expect("deleted");
    assert_eq!(state(&mut s, handle), Err(0x288), "gone");
    assert_ne!(
        create(&mut s, FURNISHED, &[]),
        handle,
        "a handle names one window only"
    );
}

#[test]
fn the_window_behind_another_is_given_the_one_in_front_of_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let back = create(&mut s, FURNISHED, &[]);
    let front = create(&mut s, FURNISHED, &[]);
    open(&mut s, back, VISIBLE, [0, 0], TOP);
    open(&mut s, front, [300, 300, 700, 600], [0, 0], TOP);
    assert_eq!(state(&mut s, front).map(|w| w[6]), Ok(TOP));
    let behind = state(&mut s, back).expect("its state");
    assert_eq!(behind[6], front);
    assert_eq!(behind[7] & FULLY_VISIBLE, 0, "covered");
    open(&mut s, front, [300, 300, 700, 600], [0, 0], back);
    assert_eq!(state(&mut s, back).map(|w| w[6]), Ok(TOP), "sent behind");
}

#[test]
fn the_outline_is_the_visible_area_with_its_furniture_round_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    let outline = with_block(&mut s, wimp::GET_WINDOW_OUTLINE, &[handle]).expect("read");
    assert_eq!(outline[1..5], words_of([198, 160, 640, 540]));
}

/// Where a window whose furniture is looked at is shown.
const SQUARE: [i32; 4] = [300, 300, 500, 500];
const TITLED: u8 = 7;
/// The title colour of a window of no border.
const BORDERLESS: u8 = 0xFF;

/// A window shown at [`SQUARE`] made with `flags`, its title in colour
/// `title`: its handle.
fn create_titled(s: &mut Session, flags: u32, title: u8) -> u32 {
    let mut words = definition(SQUARE, flags, &[]);
    words[8] = u32::from_le_bytes([title, COLOURS[1], COLOURS[2], COLOURS[3]]);
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// Window `handle`'s outline.
fn outlined(s: &mut Session, handle: u32) -> [i32; 4] {
    let outline = with_block(s, wimp::GET_WINDOW_OUTLINE, &[handle]).expect("read");
    [outline[1], outline[2], outline[3], outline[4]].map(u32::cast_signed)
}

/// What RISC OS 5.30 was probed keeping of the flags a window was made with:
/// the flags given, those of a window with a border and its outline at
/// [`SQUARE`], and those of one with none.
const KEPT_FURNITURE: [(u32, u32, [i32; 4], u32); 15] = [
    (0x6713_006B, 0x6700_006B, [298, 260, 502, 540], 0x0000_0062),
    (0x0000_000F, 0x7F00_000F, [298, 260, 540, 540], 0x0000_0002),
    (0x0000_008F, 0x7C00_008F, [298, 260, 540, 540], 0x0000_0002),
    (0x0000_0001, 0x0700_0001, [298, 298, 502, 540], 0),
    (0x0000_000C, 0x7800_000C, [298, 260, 540, 502], 0),
    (0, 0, [298, 298, 502, 502], 0),
    (0xFF00_0002, 0xFF00_0002, [298, 260, 540, 540], 0x8000_0002),
    (0xFF00_0022, 0xFF00_0022, [298, 260, 540, 540], 0x8000_0022),
    (0x8400_0012, 0x8400_0012, [298, 298, 502, 540], 0x8000_0012),
    (0x8000_0002, 0x8000_0002, [298, 298, 502, 502], 0x8000_0002),
    (0x9F00_000F, 0x9F00_0002, [298, 298, 540, 540], 0x8000_0002),
    (0xFF00_000F, 0xFF00_0002, [298, 260, 540, 540], 0x8000_0002),
    (0xFF00_0000, 0xFF00_0000, [298, 260, 540, 540], 0x8000_0000),
    (0xFF00_2000, 0xFF00_2000, [298, 260, 540, 540], 0x8000_2000),
    (0xFF00_0040, 0xFF00_0040, [298, 260, 540, 540], 0x8000_0040),
];

/// The flags and outline each of `KEPT_FURNITURE`'s windows has, as its title
/// colour makes it: `(given, title, flags, outline)`.
fn kept_furniture() -> impl Iterator<Item = (u32, u8, u32, [i32; 4])> {
    KEPT_FURNITURE
        .into_iter()
        .flat_map(|(given, titled, outline, borderless)| {
            [
                (given, TITLED, titled, outline),
                (given, BORDERLESS, borderless, SQUARE),
            ]
        })
}

#[test]
fn a_window_is_made_with_the_furniture_genuine_risc_os_gives_its_flags_and_title_colour() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    for (given, title, flags, outline) in kept_furniture() {
        let case = format!("{given:08X}, title colour {title}");
        let handle = create_titled(&mut s, given, title);
        assert_eq!(
            state(&mut s, handle).map(|w| w[7]),
            Ok(flags | 1 << 21),
            "{case}"
        );
        open(&mut s, handle, SQUARE, [0, 0], TOP);
        assert_eq!(
            state(&mut s, handle).map(|w| w[7]),
            Ok(flags | OPEN | FULLY_VISIBLE),
            "{case}, open"
        );
        assert_eq!(outlined(&mut s, handle), outline, "{case}");
        with_block(&mut s, wimp::DELETE_WINDOW, &[handle]).expect("deleted");
    }
}

/// `Wimp_OpenWindow`'s R4 bit giving the window new flags, the word after
/// the block's others.
const NEW_FLAGS: u32 = 1;

/// Window `handle` opened at [`SQUARE`] with new flags `flags`.
fn open_flagged(s: &mut Session, handle: u32, flags: u32) {
    let [x0, y0, x1, y1] = words_of(SQUARE);
    let block = [handle, x0, y0, x1, y1, 0, 0, TOP, flags];
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    let top_level = [0, BLOCK, common::TASK, TOP, NEW_FLAGS];
    swi(s, wimp::OPEN_WINDOW, &top_level).expect("opened");
}

#[test]
fn a_window_opened_with_new_flags_has_the_furniture_one_made_with_them_has() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    for was in [NO_FURNITURE, 0x0000_000F, FURNISHED] {
        for (given, title, flags, outline) in kept_furniture() {
            let case = format!("{was:08X} given {given:08X}, title colour {title}");
            let handle = create_titled(&mut s, was, title);
            open_flagged(&mut s, handle, given);
            assert_eq!(
                state(&mut s, handle).map(|w| w[7]),
                Ok(flags | OPEN | FULLY_VISIBLE),
                "{case}"
            );
            assert_eq!(outlined(&mut s, handle), outline, "{case}");
            with_block(&mut s, wimp::DELETE_WINDOW, &[handle]).expect("deleted");
        }
    }
}

#[test]
fn window_info_gives_the_definition_and_its_icons_unless_asked_not_to() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let icons = [text_icon(10, -60), text_icon(120, -60)];
    let handle = create(&mut s, FURNISHED, &icons);
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    swi(&mut s, wimp::GET_WINDOW_INFO, &[0, BLOCK]).expect("read");
    let mut info = [0; 1 + DEFINITION_WORDS + 16];
    s.kernel
        .os()
        .read_words(BLOCK, &mut info)
        .expect("the block");
    let mut expected = definition(VISIBLE, FURNISHED | 1 << 21, &icons);
    expected.insert(0, handle);
    assert_eq!(
        info[..],
        expected[..],
        "the handle, 88 bytes of its definition, then its icons"
    );

    let marker = [0xDEAD_BEEF; 16];
    s.kernel
        .os()
        .write_words(BLOCK + 92, &marker)
        .expect("marked");
    swi(&mut s, wimp::GET_WINDOW_INFO, &[0, BLOCK | 1]).expect("read");
    let mut after = [0; 16];
    s.kernel
        .os()
        .read_words(BLOCK + 92, &mut after)
        .expect("read");
    assert_eq!(after, marker, "no icons");
}

/// Window `handle`'s count of icons.
fn icon_count(s: &mut Session, handle: u32) -> u32 {
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    swi(s, wimp::GET_WINDOW_INFO, &[0, BLOCK | 1]).expect("read");
    s.kernel.os().read_word(BLOCK + 88).expect("the count")
}

/// An icon made in window `window`: its number.
fn create_icon(s: &mut Session, window: u32, priority: u32) -> u32 {
    let mut words = vec![window];
    words.extend(text_icon(10, -60));
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    swi(s, wimp::CREATE_ICON, &[priority, BLOCK])
        .expect("made")
        .r[0]
}

#[test]
fn icons_take_the_lowest_free_number_and_trailing_deleted_ones_go() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    let made: Vec<u32> = (0..3).map(|_| create_icon(&mut s, handle, 0)).collect();
    assert_eq!(made, [0, 1, 2]);
    with_block(&mut s, wimp::DELETE_ICON, &[handle, 1]).expect("deleted");
    assert_eq!(icon_count(&mut s, handle), 3, "a gap kept");
    assert_eq!(create_icon(&mut s, handle, 0), 1, "the lowest free");
    with_block(&mut s, wimp::DELETE_ICON, &[handle, 1]).expect("deleted");
    with_block(&mut s, wimp::DELETE_ICON, &[handle, 2]).expect("deleted");
    assert_eq!(
        icon_count(&mut s, handle),
        1,
        "the trailing deleted icons gone"
    );
}

/// The block of icon `icon` of window `window`, read through `Wimp_GetIconState`.
fn icon_block(s: &mut Session, window: u32, icon: u32) -> [u32; 8] {
    let read = with_block(s, wimp::GET_ICON_STATE, &[window, icon]).expect("read");
    read[2..10].try_into().expect("eight words")
}

#[test]
fn the_icon_bar_s_icons_share_one_list_either_side_names() {
    let mut s = bar_session();
    assert_eq!(create_icon(&mut s, ICON_BAR, 0), 0);
    assert_eq!(create_icon(&mut s, ICON_BAR_LEFT, 0), 1, "one list");
    let handle = with_block(&mut s, wimp::GET_WINDOW_STATE, &[ICON_BAR_LEFT]).expect("the bar")[0];
    let mut laid = text_icon(10, -60);
    laid[..4].copy_from_slice(&words_of([16, -60, 116, -20]));
    for window in [ICON_BAR, ICON_BAR_LEFT, handle] {
        assert_eq!(
            icon_block(&mut s, window, 1),
            laid,
            "laid out from the left end, its width and height kept: {window:#X}"
        );
    }
    let mut right = text_icon(10, -60);
    right[..4].copy_from_slice(&words_of([1160, -60, 1260, -20]));
    assert_eq!(
        icon_block(&mut s, ICON_BAR, 0),
        right,
        "up to the right end"
    );
}

#[test]
fn the_icon_bar_s_window_is_read_back_as_genuine_risc_os_5_30_gives_it() {
    let mut s = bar_session();
    let read = with_block(&mut s, wimp::GET_WINDOW_STATE, &[ICON_BAR_LEFT]).expect("the bar");
    let handle = read[0];
    assert!(
        handle & 1 == 1 && handle != ICON_BAR && handle != ICON_BAR_LEFT,
        "{handle:#X}"
    );
    let unscrolled = [2, 2, 1278, 132, 0, 108, u32::MAX, 0x3_0850];
    assert_eq!(
        read[1..9],
        unscrolled,
        "unscrolled, at the back, behind no window"
    );
    assert_eq!(state(&mut s, handle), Ok(unscrolled), "by its own handle");
    assert_eq!(state(&mut s, ICON_BAR), Err(0x288), "-1 names no window");
    let window = create(&mut s, FURNISHED, &[]);
    open(&mut s, window, VISIBLE, [0, 0], TOP);
    assert_eq!(
        state(&mut s, ICON_BAR_LEFT).map(|state| state[6]),
        Ok(window),
        "behind the backmost window"
    );
    create_icon(&mut s, ICON_BAR, 0);
    s.kernel
        .os()
        .write_word(BLOCK, ICON_BAR_LEFT)
        .expect("the handle");
    swi(&mut s, wimp::GET_WINDOW_INFO, &[0, BLOCK | 1]).expect("read");
    let mut info = [0; 23];
    s.kernel.os().read_words(BLOCK, &mut info).expect("read");
    assert_eq!(
        info,
        [
            handle,
            2,
            2,
            1278,
            132,
            0,
            108,
            window,
            0x3_0850,
            0x0107_0207,
            0x0002_0204,
            0,
            (-24i32).cast_unsigned(),
            1276,
            108,
            0x3D,
            0,
            1,
            0,
            0x746E_553C,
            0x656C_7469,
            0x000D_3E64,
            1
        ],
        "its whole definition, its title <Untitled>"
    );
    swi(&mut s, wimp::GET_WINDOW_INFO, &[0, BLOCK]).expect("read with its icons");
    let mut first = [0; 8];
    s.kernel
        .os()
        .read_words(BLOCK + 92, &mut first)
        .expect("read");
    assert_eq!(first, icon_block(&mut s, ICON_BAR, 0), "its icon after it");
    s.kernel
        .os()
        .write_word(BLOCK, ICON_BAR)
        .expect("the handle");
    assert_eq!(
        swi_number(&mut s, wimp::GET_WINDOW_INFO, &[0, BLOCK | 1]).map(drop),
        Err(0x288)
    );
    let outline = with_block(&mut s, wimp::GET_WINDOW_OUTLINE, &[ICON_BAR_LEFT]).expect("read");
    assert_eq!(outline[1..5], [0, 0, 1280, 134]);
    assert_eq!(
        with_block(&mut s, wimp::GET_WINDOW_OUTLINE, &[ICON_BAR]).map(drop),
        Err(0x288)
    );
}

#[test]
fn an_icon_beside_none_and_one_made_by_the_bar_s_handle_are_refused() {
    let mut s = bar_session();
    let mut words = vec![(-3i32).cast_unsigned()];
    words.extend(text_icon(0, 0));
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    assert_eq!(
        swi_number(&mut s, wimp::CREATE_ICON, &[999, BLOCK]).map(drop),
        Err(0x2A1)
    );
    let handle = with_block(&mut s, wimp::GET_WINDOW_STATE, &[ICON_BAR_LEFT]).expect("the bar")[0];
    words[0] = handle;
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    assert_eq!(
        swi_number(&mut s, wimp::CREATE_ICON, &[0, BLOCK]).map(drop),
        Err(0x29B)
    );
}

#[test]
fn which_icon_lists_the_caller_s_icons_on_the_bar() {
    let mut s = bar_session();
    for _ in 0..3 {
        create_icon(&mut s, ICON_BAR, 0);
    }
    with_block(&mut s, wimp::SET_ICON_STATE, &[ICON_BAR, 1, 1 << 21, 0]).expect("selected");
    let which = |s: &mut Session, mask: u32, settings: u32| {
        swi(s, wimp::WHICH_ICON, &[ICON_BAR_LEFT, BLOCK, mask, settings]).expect("listed");
        let mut words = [0; 4];
        s.kernel.os().read_words(BLOCK, &mut words).expect("read");
        words
    };
    assert_eq!(which(&mut s, 0, 0), [0, 1, 2, u32::MAX]);
    assert_eq!(
        which(&mut s, 1 << 21, 1 << 21)[..2],
        [1, u32::MAX],
        "the selected one"
    );
}

#[test]
fn the_icon_bar_is_laid_out_again_as_the_desktop_s_screen_changes() {
    let mut s = bar_session();
    create_icon(&mut s, ICON_BAR, 0);
    s.kernel.os().set_desktop_screen(DesktopScreen {
        width: 800,
        height: 480,
        ..DesktopScreen::REFERENCE
    });
    drained_with(&mut s, NULLS_MASKED);
    assert_eq!(
        icon_block(&mut s, ICON_BAR, 0)[..4],
        words_of([1480, -60, 1580, -20])
    );
}

#[test]
fn a_bad_window_is_refused_and_no_icon_number_is() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    assert_eq!(state(&mut s, 0x12345), Err(0x288));
    assert_eq!(
        state(&mut s, handle + 2),
        Err(0x288),
        "odd, but no window's"
    );
    let mut unreadable = tairix_riscos_kernel::os::Regs::default();
    // No memory is mapped there in a session.
    unreadable.r[1] = 0x8000_0000;
    assert!(
        matches!(
            s.kernel.os().perform(
                tairix_riscos_kernel::swi::X | wimp::GET_WINDOW_STATE,
                &mut unreadable
            ),
            Err(tairix_riscos_kernel::os::Fail::Unwind(
                tairix_riscos_kernel::os::Unwind::Abort(_)
            ))
        ),
        "a block that cannot be read aborts, as it does on RISC OS"
    );
    let read = with_block(&mut s, wimp::GET_ICON_STATE, &[handle, 99]).expect("answered");
    assert_eq!(read[6], DELETED, "read back as deleted");
    with_block(&mut s, wimp::SET_ICON_STATE, &[handle, 99, 1, 1]).expect("nothing to change");
    with_block(&mut s, wimp::DELETE_ICON, &[handle, 99]).expect("nothing to delete");
}

#[test]
fn an_opened_window_asks_for_its_redraw_and_redrawing_gives_its_visible_area() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(r, w)| (r, w[0])),
        Ok((REDRAW, handle))
    );
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    let first = swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun");
    assert_eq!(first.r[0], MORE);
    let mut given = [0; 11];
    s.kernel.os().read_words(BLOCK, &mut given).expect("read");
    assert_eq!(given[1..5], words_of(VISIBLE));
    assert_eq!(given[5..7], [0, 0], "its scroll offsets");
    assert_eq!(
        given[7..11],
        words_of(VISIBLE),
        "the one rectangle, on the screen"
    );
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    assert_eq!(drained_with(&mut s, NULLS_MASKED), [], "drawn");
}

#[test]
fn the_queue_goes_before_a_redraw_and_a_redraw_before_a_poll_word_and_a_null() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    s.kernel
        .os()
        .write_words(BLOCK, &[24, 0, 0, 0, 0x4A0F0, 0])
        .expect("a message");
    swi(&mut s, wimp::SEND_MESSAGE, &[USER_MESSAGE, BLOCK, task]).expect("sent");
    let word = s.kernel.os().rma_claim(4).expect("a word");
    s.kernel.os().write_word(word, 1).expect("set");
    let polled = |s: &mut Session| {
        swi(s, wimp::POLL, &[POLL_WORD, BLOCK, 0, word])
            .expect("polled")
            .r[0]
    };
    assert_eq!(polled(&mut s), USER_MESSAGE);
    assert_eq!(polled(&mut s), REDRAW);
    assert_eq!(block(&mut s)[0], handle);
    assert_eq!(redrawn(&mut s, handle), [VISIBLE]);
    assert_eq!(polled(&mut s), 13, "the poll word");
    s.kernel.os().write_word(word, 0).expect("cleared");
    assert_eq!(
        swi_number(&mut s, wimp::POLL, &[POLL_WORD, BLOCK, 0, word]).map(drop),
        Err(common::NOT_HERE),
        "then a null event, which a task that did nothing is given at the next frame"
    );
}

#[test]
fn an_update_and_a_forced_redraw_draw_the_box_where_it_shows() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let boxed = [100, -200, 500, -50].map(i32::cast_unsigned);
    let mut update = vec![handle];
    update.extend(boxed);
    assert_eq!(
        rectangles(&mut s, wimp::UPDATE_WINDOW, &update),
        [[300, 300, 600, 450]],
        "the box on the screen, clipped to the visible area"
    );
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "an update asks for nothing"
    );
    let mut forced = vec![handle];
    forced.extend(boxed);
    swi(&mut s, wimp::FORCE_REDRAW, &forced).expect("forced");
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(r, w)| (r, w[0])),
        Ok((REDRAW, handle))
    );
    assert_eq!(redrawn(&mut s, handle), [[300, 300, 600, 450]]);
}

/// `Wimp_UpdateWindow` of a box a task draws over where part of it already
/// waits to be drawn again: RISC OS 5.30 gives the rest of it alone, below
/// what waits, then above, left and right, and nothing where all of it does.
#[test]
fn an_update_leaves_out_what_already_waits_to_be_drawn_again() {
    const BOXED: [i32; 4] = [0, -300, 300, 0];
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let in_window = |rects: Vec<[i32; 4]>| -> Vec<[i32; 4]> {
        rects
            .into_iter()
            .map(|[x0, y0, x1, y1]| [x0 - 200, y0 - 500, x1 - 200, y1 - 500])
            .collect()
    };
    let named = |rect: [i32; 4]| {
        let mut words = vec![handle];
        words.extend(words_of(rect));
        words
    };
    for (waiting, given) in [
        (
            [100, -200, 200, -100],
            &[
                [0, -300, 300, -200],
                [0, -100, 300, 0],
                [0, -200, 100, -100],
                [200, -200, 300, -100],
            ][..],
        ),
        ([0, -300, 300, -150], &[[0, -150, 300, 0]]),
        (BOXED, &[]),
    ] {
        swi(&mut s, wimp::FORCE_REDRAW, &named(waiting)).expect("forced");
        let updated = rectangles(&mut s, wimp::UPDATE_WINDOW, &named(BOXED));
        assert_eq!(in_window(updated), given, "{waiting:?} waiting");
        let drawn = redrawn(&mut s, handle);
        assert_eq!(in_window(drawn), [waiting], "still to be drawn");
    }
}

/// The rows of the open windows' surfaces the desktop is told were drawn on
/// since it last asked, each run's first and last.
fn told(s: &mut Session) -> Vec<(u32, u32)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    let mut runs = Vec::new();
    (desktop.damage)(&mut os, &mut |_, first, last| runs.push((first, last)));
    runs
}

/// The desktop takes the rows it is told of at the end of each turn, and a
/// task may draw for many: rows told of before what it drew is kept in them
/// would be taken as they were before it drew, and not again.
#[test]
fn rows_are_told_drawn_once_what_was_drawn_is_kept_in_them() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    told(&mut s);
    // A redraw begun and its rectangle cleared to Wimp colour `colour`.
    let begin = |s: &mut Session, colour: u32| {
        s.kernel.os().write_word(BLOCK, handle).expect("the handle");
        let begun = swi(s, wimp::REDRAW_WINDOW, &[0, BLOCK]);
        assert_eq!(begun.map(|r| r.r[0]), Ok(MORE));
        swi(s, wimp::SET_COLOUR, &[behind(colour)]).expect("set");
        swi(s, WRITE_C, &[16]).expect("cleared");
        assert_eq!(told(s), [], "none while its task draws");
    };
    begin(&mut s, 11);
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    assert_eq!(told(&mut s), [(0, 149)]);
    assert_eq!(at(&mut s, (0, 0)), RED);
    assert_eq!(told(&mut s), [], "once");

    let whole = {
        let mut words = vec![handle];
        words.extend(words_of(EXTENT));
        words
    };
    swi(&mut s, wimp::FORCE_REDRAW, &whole).expect("forced");
    begin(&mut s, 0);
    // A task that polls in the middle of its loop has left it.
    drained_with(&mut s, NULLS_MASKED);
    assert_eq!(told(&mut s), [(0, 149)], "a loop left kept too");
    assert_eq!(at(&mut s, (0, 0)), WHITE);
}

/// The graphics colours a task finds as it is given each rectangle, by either
/// loop, are its window's work area's own, whatever they were before: RISC OS
/// 5.30 was probed setting both, and a task that draws with neither set
/// relies on it.
#[test]
fn each_rectangle_is_given_with_the_work_area_s_own_colours() {
    const BLACK: u32 = 0;
    /// Two boxes that do not touch, and a pixel within each.
    const APART: [([i32; 4], (u32, u32)); 2] = [
        ([0, -40, 40, 0], (5, 5)),
        ([200, -140, 240, -100], (105, 55)),
    ];
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let named = |rect: [i32; 4]| {
        let mut words = vec![handle];
        words.extend(words_of(rect));
        words
    };
    let redden = |s: &mut Session| {
        swi(s, wimp::SET_COLOUR, &[11]).expect("red");
        swi(s, wimp::SET_COLOUR, &[behind(11)]).expect("red behind");
    };
    // What a point plotted in each colour leaves at `(x, y)`.
    let plotted = |s: &mut Session, (x, y): (u32, u32)| {
        let across = VISIBLE[0].cast_unsigned() + 2 * x;
        let up = VISIBLE[3].cast_unsigned() - 2 * (y + 1);
        [69, 71].map(|how| {
            swi(s, PLOT, &[how, across, up]).expect("plotted");
            seen(s, (x, y))
        })
    };
    for (boxed, _) in APART {
        swi(&mut s, wimp::FORCE_REDRAW, &named(boxed)).expect("forced");
    }
    redden(&mut s);
    let mut more = with_block(&mut s, wimp::REDRAW_WINDOW, &[handle]).map(drop);
    for (_, within) in APART {
        assert_eq!(more, Ok(()));
        assert_eq!(plotted(&mut s, within), [BLACK, GREY], "a redraw's");
        redden(&mut s);
        more = swi_number(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(drop);
    }
    let (boxed, within) = APART[0];
    with_block(&mut s, wimp::UPDATE_WINDOW, &named(boxed)).expect("begun");
    assert_eq!(plotted(&mut s, within), [BLACK, GREY], "an update's");
}

#[test]
fn setting_an_icon_s_state_draws_it_again_though_nothing_changed() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let text_icon = [100, -200, 500, -50].map(i32::cast_unsigned);
    let icon = [
        text_icon[0],
        text_icon[1],
        text_icon[2],
        text_icon[3],
        0x0700_0001,
        0,
        0,
        0,
    ];
    let handle = create(&mut s, FURNISHED, &[icon]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    with_block(&mut s, wimp::SET_ICON_STATE, &[handle, 0, 0, 0]).expect("set");
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(r, w)| (r, w[0])),
        Ok((REDRAW, handle)),
        "an indirected icon's new text shows so, as RISC OS 5.30 shows it"
    );
    assert_eq!(redrawn(&mut s, handle), [[300, 300, 600, 450]]);
}

#[test]
fn a_redraw_clears_to_the_work_area_s_colour_and_holds_what_the_task_draws() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let (_, width, height) = surface(&mut s);
    assert_eq!((width, height), (200, 150), "a pixel two OS units each way");
    assert_eq!(pixel(&mut s, 0, 0), GREY, "Wimp colour 1");
    assert_eq!(pixel(&mut s, 199, 149), GREY);

    let mut update = vec![handle];
    update.extend([0, -100, 400, 0].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    swi(&mut s, wimp::SET_COLOUR, &[behind(11)]).expect("red behind");
    swi(&mut s, WRITE_C, &[16]).expect("cleared");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    assert_eq!(pixel(&mut s, 0, 0), RED, "the top band, Wimp colour 11");
    assert_eq!(pixel(&mut s, 199, 49), RED);
    assert_eq!(pixel(&mut s, 0, 50), GREY, "and nothing below it");
}

/// A task draws at the screen's own coordinates whatever it draws with: a
/// paint, which no graphics origin moves, lands where its window shows; an
/// origin the task sets moves what it plots from the screen's corner; and
/// what it reads back is the screen's, as on RISC OS, where a redraw draws
/// on the screen itself.
#[test]
fn a_redraw_is_drawn_at_the_screen_s_coordinates_whatever_draws_it() {
    const TEXT: u32 = 0xA200;
    const BLACK: u32 = 0;
    let mut s = font_session(None);
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let homerton = found(&mut s, b"Homerton.Medium");
    let mut update = vec![handle];
    update.extend([0, -300, 400, 0].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    // The origin, then the graphics window in the screen's pixels.
    s.kernel
        .os()
        .write_words(ASKED, &[136, 137, 128, 129, 130, 131, u32::MAX])
        .expect("the list");
    swi(&mut s, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
    let mut read = [0u32; 6];
    s.kernel
        .os()
        .read_words(ASKED + 64, &mut read)
        .expect("the values");
    assert_eq!(read, [0, 0, 100, 100, 299, 249]);
    let width = s.kernel.os().desktop_screen().width;
    assert_eq!(
        swi(&mut s, READ_MODE_VARIABLE, &[u32::MAX, 11]).map(|r| r.r[2]),
        Ok(width - 1),
        "the screen's width, not the window's"
    );
    swi(&mut s, wimp::SET_FONT_COLOURS, &[homerton, 0, 7]).expect("black on white");
    s.kernel
        .os()
        .write_terminated(TEXT, b"W", 0, 4)
        .expect("the text");
    swi(
        &mut s,
        font::PAINT,
        &[homerton, TEXT, font::flag::OS_UNITS, 300, 400],
    )
    .expect("painted");
    swi(&mut s, wimp::SET_COLOUR, &[7]).expect("black");
    for byte in [29, 200, 0, 200, 0] {
        swi(&mut s, WRITE_C, &[byte]).expect("the origin moved");
    }
    swi(&mut s, PLOT, &[69, 10, 10]).expect("a point");
    swi(
        &mut s,
        font::CARET,
        &[0x00FF_FFFF, 40, font::flag::OS_UNITS, 500, 300],
    )
    .expect("a caret");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    assert_eq!(
        pixel(&mut s, 53, 45),
        BLACK,
        "the glyph painted at 300, 400"
    );
    assert_eq!(
        pixel(&mut s, 5, 144),
        BLACK,
        "the point at 10, 10 from 200, 200"
    );
    assert_eq!(pixel(&mut s, 5, 140), GREY, "and nothing else there");
    assert_ne!(
        pixel(&mut s, 150, 90),
        GREY,
        "the caret's bar up from 500, 300"
    );
    assert_eq!(pixel(&mut s, 152, 90), GREY, "a pixel wide");
}

/// A task writing straight into the screen's memory in a rectangle it was
/// given draws in its window: the memory holds its window's pixels as the
/// rectangle begins, whatever was drawn there before, the drivers read back
/// what it wrote, and the rectangle goes into the window as drawn, as on RISC
/// OS 5.30, which draws a redraw on the screen itself.
#[test]
fn a_task_writing_the_screen_s_memory_in_its_rectangle_draws_in_its_window() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    s.kernel
        .os()
        .write_words(ASKED, &[148, 6, u32::MAX])
        .expect("the list");
    swi(&mut s, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
    let mut read = [0u32; 2];
    s.kernel
        .os()
        .read_words(ASKED + 64, &mut read)
        .expect("the values");
    let [start, line] = read;
    let desktop = s.kernel.os().desktop_screen();
    assert_eq!(
        line,
        desktop.width * 4,
        "the screen's line, not the window's"
    );
    let (x, y) = (5, 50);
    let pixels = |units: i32| u32::try_from(units >> desktop.eig).unwrap();
    let at =
        start + (desktop.height - pixels(VISIBLE[3]) + y) * line + (pixels(VISIBLE[0]) + x) * 4;
    s.kernel.os().free_screen();
    s.kernel
        .os()
        .write_word(at, WHITE)
        .expect("another window's pixel there");
    let mut update = vec![handle];
    update.extend([0, -300, 400, 0].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    assert_eq!(
        s.kernel.os().read_word(at),
        Ok(GREY),
        "its window's pixel there"
    );
    s.kernel.os().write_word(at, RED).expect("written");
    assert_eq!(seen(&mut s, (x, y)), RED, "read back through the drivers");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    assert_eq!(pixel(&mut s, x, y), RED, "in its window");
    assert_eq!(pixel(&mut s, x + 1, y), GREY, "and nothing beside it");
}

/// Whether what the task writes goes at the graphics cursor, as `OS_Byte` 117
/// tells of the drivers.
fn text_at_graphics(s: &mut Session) -> bool {
    swi(s, BYTE, &[117]).expect("read").r[1] & 1 << 5 != 0
}

/// Text put at the text cursor again, as a task may at any time.
fn text_at_text(s: &mut Session) {
    swi(s, WRITE_C, &[4]).expect("VDU 4");
    assert!(!text_at_graphics(s));
}

/// Where genuine RISC OS 5.30's Wimp was probed putting a task's text at the
/// graphics cursor, and where it leaves it as the task had it.
#[test]
fn a_task_s_text_is_put_at_the_graphics_cursor_where_genuine_risc_os_puts_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    assert!(!text_at_graphics(&mut s), "not until it polls");
    let _ = poll(&mut s, 0);
    assert!(text_at_graphics(&mut s), "its first poll");
    text_at_text(&mut s);
    let _ = poll(&mut s, 0);
    assert!(!text_at_graphics(&mut s), "its next leaves it");
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert!(!text_at_graphics(&mut s), "an opening leaves it");
    s.kernel
        .os()
        .write_words(BLOCK, &[handle])
        .expect("the block");
    swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun");
    assert!(text_at_graphics(&mut s), "a rectangle");
    text_at_text(&mut s);
    swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("its last");
    assert!(text_at_graphics(&mut s), "after the last");
    text_at_text(&mut s);
    let mode = swi(&mut s, SCREEN_MODE, &[1]).expect("read").r[1];
    swi(&mut s, wimp::SET_MODE, &[mode]).expect("the desktop's own");
    assert!(text_at_graphics(&mut s), "a mode set");
    text_at_text(&mut s);
    let _ = poll(&mut s, 0);
    assert!(text_at_graphics(&mut s), "and its first poll after");
    swi(&mut s, wimp::COMMAND_WINDOW, &[ASKED]).expect("opened");
    assert!(!text_at_graphics(&mut s), "a command window is text's own");
    swi(&mut s, wimp::COMMAND_WINDOW, &[u32::MAX]).expect("closed");
    assert!(text_at_graphics(&mut s), "closed again");
}

/// A program that prints where it moved the graphics cursor to, as much old
/// software does, prints in its window.
#[test]
fn what_a_task_prints_in_its_rectangle_shows_in_its_window() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    s.kernel
        .os()
        .write_words(BLOCK, &[handle])
        .expect("the block");
    swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun");
    let [left, _, _, top] = words_of(VISIBLE);
    swi(&mut s, PLOT, &[4, left + 20, top - 20]).expect("moved to");
    swi(&mut s, WRITE_C, &[b'I'.into()]).expect("printed");
    swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("its last");
    let inked = (0..8 * 8)
        .filter(|n| pixel(&mut s, 10 + n % 8, 10 + n / 8) == 0)
        .count();
    assert!((8..40).contains(&inked), "{inked} pixels of a letter");
}

/// On a desktop of fewer colours a task plots by their numbers, and finds the
/// same numbers in its window whatever was drawn over the screen since: its
/// window keeps them beside the colours the desktop shows.
#[test]
fn a_task_reads_back_the_colour_numbers_it_plotted_on_a_desktop_of_fewer_colours() {
    // Colour 10 is green among the Wimp's sixteen; 9 of the 256 has two of
    // green and one of red.
    for (depth, number) in [(Depth::Bits4, 10), (Depth::Bits8, 9)] {
        let mut s = wimp_session();
        s.kernel.os().set_desktop_depth(depth).expect("its depth");
        initialise(&mut s, "Probe", Some(&[]));
        let handle = create(&mut s, FURNISHED, &[]);
        drained_with(&mut s, NULLS_MASKED);
        open(&mut s, handle, VISIBLE, [0, 0], TOP);
        redrawn(&mut s, handle);
        let mut update = vec![handle];
        update.extend([0, -300, 400, 0].map(i32::cast_unsigned));
        let begun = |s: &mut Session| {
            s.kernel
                .os()
                .write_words(BLOCK, &update)
                .expect("the block");
            let more = swi(s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]);
            assert_eq!(more, Ok(MORE), "{depth:?}");
        };
        let ended = |s: &mut Session| {
            let more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]);
            assert_eq!(more, Ok(0), "{depth:?}");
        };
        begun(&mut s);
        for byte in [18, 0, number] {
            swi(&mut s, WRITE_C, &[byte]).expect("the colour");
        }
        // Two pixels together, an odd one and an even one, across and down.
        let at = [(33, 40), (34, 40), (33, 41)];
        let point = |(x, y): (u32, u32)| [200 + 2 * x, 500 - 2 * (y + 1)];
        for pixel in at {
            let [x, y] = point(pixel);
            swi(&mut s, PLOT, &[69, x, y]).expect("a point");
        }
        ended(&mut s);
        let list = [148, 6, u32::MAX];
        s.kernel.os().write_words(ASKED, &list).expect("the list");
        swi(&mut s, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
        let start = s.kernel.os().read_word(ASKED + 64).expect("the screen");
        let line = s.kernel.os().read_word(ASKED + 68).expect("its lines");
        let height = s.kernel.os().desktop_screen().height;
        let over = vec![0x55; (line * height) as usize];
        s.kernel.os().free_screen();
        s.kernel
            .os()
            .write_bytes(start, &over)
            .expect("other windows drawn");
        begun(&mut s);
        for pixel in at {
            let read = swi(&mut s, READ_POINT, &point(pixel)).expect("read");
            assert_eq!(read.r[2], number, "{pixel:?} at {depth:?}");
        }
        let beside = seen(&mut s, (35, 40));
        assert_ne!(beside, number, "{depth:?}");
        ended(&mut s);
        let shown = at.map(|(x, y)| pixel(&mut s, x, y));
        let [red, green, blue, _] = shown[0].to_le_bytes();
        assert!(green > red && green > blue, "{shown:X?} at {depth:?}");
        assert_eq!(shown, [shown[0]; 3]);
        assert_eq!(pixel(&mut s, 32, 40), GREY, "{depth:?}");
    }
}

/// The graphics window and origin, in the screen's pixels and OS units.
fn windowed(s: &mut Session) -> [i32; 6] {
    s.kernel
        .os()
        .write_words(ASKED, &[128, 129, 130, 131, 136, 137, u32::MAX])
        .expect("the list");
    swi(s, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
    let mut read = [0u32; 6];
    s.kernel
        .os()
        .read_words(ASKED + 64, &mut read)
        .expect("the values");
    read.map(u32::cast_signed)
}

/// Each rectangle's graphics window counts from the task's origin, as
/// `VDU 24` does, so one after the task moved the origin stands moved with
/// it; a loop's end leaves the graphics window the whole screen and the
/// origin its corner, as RISC OS 5.30 was probed leaving them.
#[test]
fn a_loop_s_windows_follow_the_origin_and_its_end_puts_both_back() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    for forced in [[0, -100, 100, 0], [200, -300, 400, -200]] {
        let mut words = vec![handle];
        words.extend(forced.map(i32::cast_unsigned));
        swi(&mut s, wimp::FORCE_REDRAW, &words).expect("forced");
    }
    s.kernel
        .os()
        .write_words(BLOCK, &[handle])
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    assert_eq!(windowed(&mut s), [100, 200, 149, 249, 0, 0], "the first");
    for byte in [29, 100, 0, 100, 0] {
        swi(&mut s, WRITE_C, &[byte]).expect("the origin moved");
    }
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    assert_eq!(
        windowed(&mut s),
        [250, 150, 349, 199, 100, 100],
        "the second, moved with the origin"
    );
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    let desktop = s.kernel.os().desktop_screen();
    let [width, height] = [desktop.width, desktop.height].map(|n| i32::try_from(n).unwrap());
    assert_eq!(windowed(&mut s), [0, 0, width - 1, height - 1, 0, 0]);
}

/// A task that switched output to a sprite of its own before a loop draws
/// each rectangle there, as RISC OS draws wherever output goes, and its
/// window keeps what it showed.
#[test]
fn a_loop_with_output_switched_to_a_sprite_draws_there() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_sprites(&mut s);
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let sprite_pixel = |s: &mut Session| {
        named(s, b"eight");
        swi(s, SPRITE_OP, &[0x100 + 41, AREA, NAME_AT, 0, 0])
            .expect("read")
            .r[5]
    };
    let before = sprite_pixel(&mut s);
    named(&mut s, b"eight");
    let switched = swi(&mut s, SPRITE_OP, &[0x100 + 60, AREA, NAME_AT, 0]).expect("switched");
    let mut update = vec![handle];
    update.extend([0, -300, 400, 0].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    swi(&mut s, wimp::SET_COLOUR, &[behind(11)]).expect("red behind");
    swi(&mut s, WRITE_C, &[16]).expect("cleared");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    swi(&mut s, SPRITE_OP, &switched.r[..4]).expect("switched back");
    assert_ne!(sprite_pixel(&mut s), before, "drawn into the sprite");
    assert_eq!(pixel(&mut s, 5, 50), GREY, "the window as it was");
}

/// A task in a mode of its own whose output is switched to a sprite keeps
/// it there through a loop: the desktop's mode, which the loop gives a task
/// drawing on the screen, is no business of output going elsewhere.
#[test]
fn a_task_in_its_own_mode_drawing_into_a_sprite_keeps_its_output_there() {
    // `ScreenStart` and `Log2BPP`: where output goes and its depth.
    let output = |s: &mut Session| {
        s.kernel
            .os()
            .write_words(ASKED, &[148, 9, u32::MAX])
            .expect("the list");
        swi(s, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
        let mut read = [0u32; 2];
        s.kernel
            .os()
            .read_words(ASKED + 64, &mut read)
            .expect("the values");
        read
    };
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_sprites(&mut s);
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    for byte in [22, 12] {
        swi(&mut s, WRITE_C, &[byte]).expect("a mode of its own");
    }
    let own = output(&mut s);
    named(&mut s, b"eight");
    let switched = swi(&mut s, SPRITE_OP, &[0x100 + 60, AREA, NAME_AT, 0]).expect("switched");
    let sprite = output(&mut s);
    assert_ne!(sprite, own, "output in the sprite");
    let mut update = vec![handle];
    update.extend([0, -300, 400, 0].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    assert_eq!(
        swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    assert_eq!(output(&mut s), sprite, "still in the sprite");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    swi(&mut s, SPRITE_OP, &switched.r[..4]).expect("switched back");
    assert_eq!(output(&mut s), own, "the task's own mode as it left it");
}

/// What of a window lies off the screen is not drawn, as on RISC OS, nor
/// asked for while it stays there; it is once it comes onto the screen, and
/// what was drawn before is not asked for again.
#[test]
fn what_of_a_window_lies_off_the_screen_is_drawn_once_it_comes_onto_it() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED | NO_BOUNDS, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, [-200, 200, 200, 500], [0, 0], TOP);
    assert_eq!(
        redrawn(&mut s, handle),
        [[0, 200, 200, 500]],
        "its part on the screen"
    );
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "nothing is asked of what cannot be seen"
    );
    open(&mut s, handle, [-100, 200, 300, 500], [0, 0], TOP);
    let polled = poll(&mut s, NULLS_MASKED).expect("polled");
    assert_eq!((polled.0, polled.1[0]), (REDRAW, handle), "asked for");
    assert_eq!(
        redrawn(&mut s, handle),
        [[0, 200, 100, 500]],
        "what came onto the screen"
    );
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(poll(&mut s, NULLS_MASKED).map(|(r, _)| r), Ok(REDRAW));
    assert_eq!(redrawn(&mut s, handle), [[200, 200, 300, 500]], "the rest");
    assert_eq!(drained_with(&mut s, NULLS_MASKED), []);
}

/// Where window `handle` lies after it is opened at `at`, 400 by 300.
fn opened_at(s: &mut Session, handle: u32, at: [i32; 2]) -> [i32; 2] {
    let [x, y] = at;
    open(s, handle, [x, y, x + 400, y + 300], [0, 0], TOP);
    let [x, y, ..] = state(s, handle).expect("its state");
    [x, y].map(u32::cast_signed)
}

/// The places of an open window's bottom left that genuine RISC OS 5.30 was
/// probed giving, asked for beyond each edge of a screen of 1280 by 960 OS
/// units.
const BEYOND: [[i32; 2]; 6] = [
    [-2000, 300],
    [3000, 300],
    [300, -2000],
    [300, 3000],
    [-2000, -2000],
    [3000, 3000],
];

/// A session whose desktop is the screen [`BEYOND`] was probed on, with
/// RISC OS 5.30's own furniture.
fn probed_screen() -> Session {
    let mut s = wimp_session();
    s.kernel.os().set_desktop_screen(DesktopScreen {
        width: 640,
        height: 480,
        ..DesktopScreen::REFERENCE
    });
    initialise(&mut s, "Probe", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    s
}

/// `*Configure WimpFlags` says which edges of the screen an open window is
/// held within, each pair of them as genuine RISC OS 5.30 was probed holding
/// it; as it starts, none.
#[test]
fn an_open_window_goes_off_the_screen_by_the_edges_it_is_configured_to() {
    let bounded = [
        [2, 300],
        [840, 300],
        [300, 40],
        [300, 620],
        [2, 40],
        [840, 620],
    ];
    // Beyond the right and the bottom alone, then the left and the top.
    let right_and_bottom = [
        [2, 300],
        [3000, 300],
        [300, -2000],
        [300, 620],
        [2, -2000],
        [3000, 620],
    ];
    let left_and_top = [
        [-2000, 300],
        [840, 300],
        [300, 40],
        [300, 3000],
        [-2000, 40],
        [840, 3000],
    ];
    let mut s = probed_screen();
    let handle = create(&mut s, FURNISHED, &[]);
    opened_at(&mut s, handle, [300, 300]);
    for (flags, places) in [
        (None, BEYOND),
        (Some(0), bounded),
        (Some(32), right_and_bottom),
        (Some(64), left_and_top),
        (Some(96), BEYOND),
    ] {
        if let Some(flags) = flags {
            command(&mut s.kernel.os(), &format!("Configure WimpFlags {flags}"))
                .expect("configured");
        }
        for (asked, given) in BEYOND.into_iter().zip(places) {
            assert_eq!(
                opened_at(&mut s, handle, asked),
                given,
                "WimpFlags {flags:?}, asked {asked:?}"
            );
        }
    }
}

/// A window opening is put on the screen wherever it is asked for, and one
/// that stays there is however often it is opened; a window that may leave
/// the screen goes where it is asked to, first and last, even one that stays.
#[test]
fn a_window_opening_is_put_on_the_screen_unless_it_may_leave_it() {
    const STAYS: u32 = 1 << 13;
    let off = [-2000, 300];
    for (flags, first, then) in [
        (0, [2, 300], off),
        (STAYS, [2, 300], [2, 300]),
        (NO_BOUNDS, off, off),
        (NO_BOUNDS | STAYS, off, off),
    ] {
        let mut s = probed_screen();
        let handle = create(&mut s, FURNISHED | flags, &[]);
        for turn in ["made", "closed"] {
            assert_eq!(
                opened_at(&mut s, handle, off),
                first,
                "{flags:X}, opened once {turn}"
            );
            assert_eq!(opened_at(&mut s, handle, off), then, "{flags:X}, open");
            s.kernel
                .os()
                .write_words(BLOCK, &[handle])
                .expect("the block");
            swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
        }
    }
}

#[test]
fn scrolling_keeps_what_was_drawn_and_asks_only_for_what_comes_into_view() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let mut update = vec![handle];
    update.extend([0, -200, 400, -100].map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    swi(&mut s, wimp::UPDATE_WINDOW, &[0, BLOCK]).expect("begun");
    swi(&mut s, wimp::SET_COLOUR, &[behind(11)]).expect("red behind");
    swi(&mut s, WRITE_C, &[16]).expect("cleared");
    swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("ended");
    assert_eq!(
        pixel(&mut s, 0, 50),
        RED,
        "the band, a third of the way down"
    );

    open(&mut s, handle, VISIBLE, [0, -100], TOP);
    assert_eq!(poll(&mut s, NULLS_MASKED).map(|(r, _)| r), Ok(REDRAW));
    assert_eq!(
        redrawn(&mut s, handle),
        [[200, 200, 600, 300]],
        "the strip come into view"
    );
    assert_eq!(
        pixel(&mut s, 0, 0),
        RED,
        "the band moved up with its work area"
    );
    assert_eq!(pixel(&mut s, 0, 49), RED);
    assert_eq!(pixel(&mut s, 0, 50), GREY);
    assert_eq!(pixel(&mut s, 0, 149), GREY, "the strip drawn");

    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(poll(&mut s, NULLS_MASKED).map(|(r, _)| r), Ok(REDRAW));
    assert_eq!(
        redrawn(&mut s, handle),
        [[200, 400, 600, 500]],
        "scrolled back, the strip at the top come into view"
    );
    assert_eq!(pixel(&mut s, 0, 49), GREY, "the strip drawn");
    assert_eq!(
        pixel(&mut s, 0, 50),
        RED,
        "the band moved back down with its work area"
    );
    assert_eq!(pixel(&mut s, 0, 99), RED);
    assert_eq!(
        pixel(&mut s, 0, 100),
        GREY,
        "and nothing of it carried on past where it belongs"
    );
    assert_eq!(pixel(&mut s, 0, 149), GREY);
}

#[test]
fn a_window_that_redraws_itself_is_drawn_by_the_wimp_alone() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED | AUTO_REDRAW, &[text_icon(10, -60)]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "no request: the Wimp drew it"
    );
    assert_eq!(pixel(&mut s, 199, 149), GREY, "its work area's colour");
    // The icon's text, centred in its box: four system font characters, 64
    // by 32 OS units, from x 228 and y 444 on the screen.
    let inked = (12..28)
        .flat_map(|y| (14..46).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&mut s, x, y) == 0)
        .count();
    assert!(inked > 20, "the icon's text in black: {inked} pixels");
    assert_eq!(pixel(&mut s, 12, 20), GREY, "and nothing beside it");
}

/// FileSwitch's modules, the VDU drivers', the Window Manager, the Font
/// Manager and BASIC.
static FONT_AND_BASIC: LazyLock<Vec<&'static Builtin>> = LazyLock::new(|| {
    modules_with(&[
        &tairix_riscos_vdu::MODULES,
        &tairix_riscos_wimp::MODULES,
        &tairix_riscos_font::MODULES,
        &tairix_riscos_basic::MODULES,
    ])
});

/// A session of [`FONT_AND_BASIC`] whose disc's `Fonts` and `More` each hold
/// the `Messages` file a scan of `Font$Path` reads through HostFS, the path
/// `Fonts` alone.
fn font_files_session() -> Session {
    let tree = Tree::new()
        .dir(DISC)
        .dir(&format!("{DISC}/Fonts"))
        .file(&format!("{DISC}/Fonts/Messages"), b"Font_Probe:Probe\n")
        .dir(&format!("{DISC}/More"))
        .file(&format!("{DISC}/More/Messages"), b"Font_Probe:Probe\n");
    let mut s = common::session_of(&FONT_AND_BASIC, Some(&tree));
    s.serve_fonts(Box::new(tairix_riscos_font::build::square_faces));
    command(
        &mut s.kernel.os(),
        "SetMacro Font$Path HostFS::Disc.$.Fonts.",
    )
    .expect("the path");
    s
}

/// The desktop's face is found as the Wimp first draws a window's text in
/// a poll, after the events queued before it, the Font Manager's scan
/// reading a font directory's file through HostFS: work the poll never does
/// again, so it still waits, as `!T1ToFont`'s did once its window opened.
#[test]
fn a_poll_whose_own_drawing_read_a_file_still_waits() {
    let mut s = font_files_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED | AUTO_REDRAW, &[text_icon(10, -60)]);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(
        common::basic(
            &mut s,
            "REPEAT:SYS \"Wimp_Poll\",1,&9000:UNTIL FALSE",
            1 << 24
        ),
        Outcome::Waiting(Wait::Wake { until: None })
    );
}

/// A change of the desktop's text, followed as a poll begins, finds the
/// face again through a scan of a new `Font$Path` that reads a file: the
/// poll, with nothing to give a task taking only `Message_Quit`, waits.
#[test]
fn a_poll_that_found_the_desktop_s_face_again_through_a_file_still_waits() {
    let mut s = font_files_session();
    initialise(&mut s, "Probe", None);
    drained_with(&mut s, NULLS_MASKED);
    command(
        &mut s.kernel.os(),
        "SetMacro Font$Path HostFS::Disc.$.More.",
    )
    .expect("the path");
    let shown = s.kernel.os().desktop_font();
    let larger = tairix_riscos_kernel::desktop::DesktopFont {
        size: Some(shown.size.unwrap_or(192) + 64),
        ..shown
    };
    s.kernel.os().set_desktop_font(larger);
    assert_eq!(
        common::basic(&mut s, "SYS \"Wimp_Poll\",1,&9000", 1 << 24),
        Outcome::Waiting(Wait::Wake { until: None })
    );
}

#[test]
fn a_task_s_closing_takes_its_windows_and_icons() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    create_icon(&mut s, ICON_BAR, 0);
    swi(&mut s, wimp::CLOSE_DOWN, &[task, common::TASK]).expect("closed");
    initialise(&mut s, "Again", Some(&[]));
    assert_eq!(state(&mut s, handle), Err(0x288));
    assert_eq!(
        create_icon(&mut s, ICON_BAR, 0),
        0,
        "the bar's first number free again"
    );
}

/// Window `handle`'s box `rect`, in work-area units, cleared to Wimp colour
/// `colour` in an update.
fn painted(s: &mut Session, handle: u32, rect: [i32; 4], colour: u32) {
    let mut update = vec![handle];
    update.extend(rect.map(i32::cast_unsigned));
    s.kernel
        .os()
        .write_words(BLOCK, &update)
        .expect("the block");
    swi(s, wimp::UPDATE_WINDOW, &[0, BLOCK]).expect("begun");
    swi(s, wimp::SET_COLOUR, &[behind(colour)]).expect("its colour behind");
    swi(s, WRITE_C, &[16]).expect("cleared");
    swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("ended");
}

/// What a change of size adds to a window shows its background until its task
/// draws there, and the rest is as it was; a window that leaves its background
/// undrawn shows the Wimp's grey.
#[test]
fn what_growing_adds_to_a_window_shows_its_background_until_it_is_drawn() {
    const SMALL: [i32; 4] = [200, 300, 500, 500];
    for (background, ground) in [(0, WHITE), (1, GREY), (255, GREY)] {
        for (from, to, kept, added) in [
            // Out to the right and down.
            (
                [0, 0],
                [0, 0],
                [(0, 0), (149, 99)],
                [(150, 0), (199, 99), (0, 100), (199, 149)],
            ),
            // Scrolled back as it grows, so out to the left and up too.
            (
                [40, -60],
                [0, 0],
                [(20, 30), (169, 129)],
                [(19, 30), (20, 29), (170, 129), (169, 130)],
            ),
        ] {
            let mut s = wimp_session();
            initialise(&mut s, "Probe", Some(&[]));
            let mut words = definition(SMALL, FURNISHED, &[]);
            words[8] = words[8] & 0x00FF_FFFF | background << 24;
            s.kernel
                .os()
                .write_words(DEFINITION, &words)
                .expect("the block");
            let made = swi(&mut s, wimp::CREATE_WINDOW, &[0, DEFINITION]).expect("made");
            let handle = made.r[0];
            drained_with(&mut s, NULLS_MASKED);
            open(&mut s, handle, SMALL, from, TOP);
            assert_eq!(at(&mut s, (75, 50)), ground, "{background}, as it opens");
            painted(&mut s, handle, EXTENT, 11);
            assert_eq!(at(&mut s, (75, 50)), RED, "{background}, once drawn");
            open(&mut s, handle, VISIBLE, to, TOP);
            for place in kept {
                assert_eq!(at(&mut s, place), RED, "{background}, kept at {place:?}");
            }
            for place in added {
                assert_eq!(
                    at(&mut s, place),
                    ground,
                    "{background}, added at {place:?}"
                );
            }
        }
    }
}

/// `Wimp_BlockCopy` of window `handle`'s box `source` to `to`, in work-area
/// units.
fn block_copy(s: &mut Session, handle: u32, source: [i32; 4], to: [i32; 2]) {
    let [x0, y0, x1, y1] = words_of(source);
    let [to_x, to_y] = to.map(i32::cast_unsigned);
    swi(s, wimp::BLOCK_COPY, &[handle, x0, y0, x1, y1, to_x, to_y]).expect("copied");
}

#[test]
fn a_block_copy_moves_what_shows_and_leaves_the_rest_to_be_drawn() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    painted(&mut s, handle, [0, -100, 100, 0], 11);

    block_copy(&mut s, handle, [0, -100, 100, 0], [200, -300]);
    assert_eq!(
        pixel(&mut s, 100, 100),
        RED,
        "landed at its new bottom left"
    );
    assert_eq!(pixel(&mut s, 149, 149), RED);
    assert_eq!(
        [pixel(&mut s, 99, 100), pixel(&mut s, 150, 149)],
        [GREY, GREY],
        "and nowhere else"
    );
    assert_eq!(pixel(&mut s, 0, 0), RED, "the box itself left as it was");
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "all of it shown, nothing to draw"
    );

    block_copy(&mut s, handle, [350, -100, 450, 0], [0, -300]);
    assert_eq!(
        redrawn(&mut s, handle),
        [[250, 200, 300, 300]],
        "where what did not show of it lands, in screen units"
    );

    swi(
        &mut s,
        wimp::FORCE_REDRAW,
        &[handle, 0, u32::MAX - 99, 50, u32::MAX - 49],
    )
    .expect("forced");
    block_copy(&mut s, handle, [0, -100, 100, 0], [200, -200]);
    let mut redrawn = redrawn(&mut s, handle);
    redrawn.sort_unstable();
    assert_eq!(
        redrawn,
        [[200, 400, 250, 450], [400, 300, 450, 350]],
        "what was still to draw, both where it was and where it went"
    );
}

#[test]
fn a_block_copy_overlapping_itself_reads_each_row_before_it_is_written() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    painted(&mut s, handle, [0, -50, 100, 0], 11);
    painted(&mut s, handle, [0, -100, 100, -50], 8);
    let (red, blue) = (pixel(&mut s, 0, 0), pixel(&mut s, 0, 25));
    assert_ne!(red, blue);
    block_copy(&mut s, handle, [0, -100, 100, 0], [0, -120]);
    let column: Vec<u32> = [0, 9, 10, 34, 35, 59]
        .into_iter()
        .map(|y| pixel(&mut s, 0, y))
        .collect();
    assert_eq!(column, [red, red, red, red, blue, blue], "down by ten rows");
    block_copy(&mut s, handle, [0, -120, 100, -20], [0, -100]);
    let column: Vec<u32> = [0, 24, 25, 49]
        .into_iter()
        .map(|y| pixel(&mut s, 0, y))
        .collect();
    assert_eq!(column, [red, red, blue, blue], "and back up");
}

#[test]
fn a_sprite_of_no_palette_is_drawn_in_the_wimp_s_colours() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_sprites(&mut s);
    named(&mut s, b"four");
    for (x, y) in (0..8).flat_map(|x| (0..8).map(move |y| (x, y))) {
        swi(&mut s, SPRITE_OP, &[0x12A, AREA, NAME_AT, x, y, 1, 0]).expect("a pixel");
    }
    let sprite = swi(&mut s, SPRITE_OP, &[0x118, AREA, NAME_AT])
        .expect("found")
        .r[2];
    // A centred sprite icon, given by its address.
    let icon = [
        0,
        (-48i32).cast_unsigned(),
        48,
        0,
        0x0700_011A,
        sprite,
        AREA,
        0,
    ];
    let handle = create(&mut s, FURNISHED, &[icon]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    assert_eq!(
        pixel(&mut s, 12, 12),
        0x00DD_DDDD,
        "Wimp colour 1, not the mode's red"
    );
}

/// A filled white icon at the work area's (20, -120), its text black: in
/// the surface from pixel (10, 40) to (60, 60), its text from x 19.
fn filled_icon() -> [u32; 8] {
    let mut icon = text_icon(20, -120);
    icon[4] |= FILLED;
    icon
}

/// A point of the filled icon its text does not reach, and one of the work
/// area beside it.
const IN_ICON: (u32, u32) = (11, 50);
const BESIDE_ICON: (u32, u32) = (5, 50);

fn at(s: &mut Session, (x, y): (u32, u32)) -> u32 {
    pixel(s, x, y)
}

/// What a task reads back of the screen at its window's pixel `(x, y)`,
/// the window shown at [`VISIBLE`].
fn seen(s: &mut Session, (x, y): (u32, u32)) -> u32 {
    let eig = s.kernel.os().desktop_screen().eig;
    let point = [
        VISIBLE[0] + i32::try_from(x << eig).unwrap(),
        VISIBLE[3] - i32::try_from((y + 1) << eig).unwrap(),
    ];
    swi(s, READ_POINT, &point.map(i32::cast_unsigned))
        .expect("read")
        .r[2]
}

/// A loop `number` begun on `words`, its one rectangle cleared to red as
/// the task's drawing, then ended: the icon's pixel as the task found it on
/// the screen, and as its window shows it after.
fn drawn_over(s: &mut Session, number: u32, words: &[u32]) -> (u32, u32) {
    s.kernel.os().write_words(BLOCK, words).expect("the block");
    assert_eq!(swi(s, number, &[0, BLOCK]).map(|r| r.r[0]), Ok(MORE));
    let before = seen(s, IN_ICON);
    swi(s, wimp::SET_COLOUR, &[behind(11)]).expect("red behind");
    swi(s, WRITE_C, &[16]).expect("cleared");
    assert_eq!(
        swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
    (before, at(s, IN_ICON))
}

#[test]
fn a_redraw_draws_its_icons_over_what_the_task_drew_once_it_asks_for_the_next() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[filled_icon()]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    assert_eq!(
        drawn_over(&mut s, wimp::REDRAW_WINDOW, &[handle]),
        (GREY, WHITE),
        "cleared for the task, the icon drawn once it asked for the next, as RISC OS 5.30 \
         draws it"
    );
    assert_eq!(
        at(&mut s, BESIDE_ICON),
        RED,
        "what it drew beside the icon kept"
    );
}

#[test]
fn an_update_draws_its_icons_over_what_the_task_drew_too() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[filled_icon()]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let mut update = vec![handle];
    update.extend([0, -400, 400, 0].map(i32::cast_unsigned));
    assert_eq!(
        drawn_over(&mut s, wimp::UPDATE_WINDOW, &update),
        (WHITE, WHITE),
        "left as it was for the task, then the icon drawn over what it drew"
    );
    assert_eq!(at(&mut s, BESIDE_ICON), RED);
}

/// `Wimp_SetIconState` of icon `icon` of window `handle`: its flags
/// toggled by `eor`.
fn set_state(s: &mut Session, handle: u32, icon: u32, eor: u32) {
    with_block(s, wimp::SET_ICON_STATE, &[handle, icon, eor, 0]).expect("set");
}

#[test]
fn setting_a_filled_icon_s_state_draws_it_at_once_and_asks_for_no_redraw() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[filled_icon()]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    painted(&mut s, handle, [0, -400, 400, 0], 11);
    assert_eq!((at(&mut s, IN_ICON), at(&mut s, BESIDE_ICON)), (WHITE, RED));
    set_state(&mut s, handle, 0, 11 << ICON_BACKGROUND_SHIFT);
    assert_eq!(at(&mut s, IN_ICON), RED, "drawn at once in its new colour");
    set_state(&mut s, handle, 0, 11 << ICON_BACKGROUND_SHIFT);
    assert_eq!(at(&mut s, IN_ICON), WHITE, "and back");
    assert_eq!(at(&mut s, BESIDE_ICON), RED, "nothing beyond its box drawn");
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "its task asked to draw nothing"
    );
}

#[test]
fn an_icon_s_new_flags_decide_whether_it_is_drawn_at_once_or_left_to_its_task() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[filled_icon()]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    redrawn(&mut s, handle);
    let icon_box = [[220, 380, 320, 420]];

    set_state(&mut s, handle, 0, FILLED);
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(r, w)| (r, w[0])),
        Ok((REDRAW, handle)),
        "made unfilled: its background is its task's to draw"
    );
    assert_eq!(redrawn(&mut s, handle), icon_box);

    set_state(&mut s, handle, 0, FILLED);
    assert_eq!(
        drained_with(&mut s, NULLS_MASKED),
        [],
        "made filled: drawn at once"
    );

    set_state(&mut s, handle, 0, NEEDS_HELP);
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(r, w)| (r, w[0])),
        Ok((REDRAW, handle)),
        "one that needs its task's help is left to it"
    );
    assert_eq!(redrawn(&mut s, handle), icon_box);
}

#[test]
fn closing_or_deleting_a_window_in_its_own_redraw_ends_the_loop() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[filled_icon()]);
    drained_with(&mut s, NULLS_MASKED);
    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    assert_eq!(
        swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0),
        "nothing left to draw into its surface, which went with it"
    );

    open(&mut s, handle, VISIBLE, [0, 0], TOP);
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    assert_eq!(
        swi(&mut s, wimp::REDRAW_WINDOW, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(MORE)
    );
    swi(&mut s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("deleted");
    assert_eq!(
        swi(&mut s, wimp::GET_RECTANGLE, &[0, BLOCK]).map(|r| r.r[0]),
        Ok(0)
    );
}

/// A window of the caller's task shown at `visible` over `extent`, with
/// `flags`, its work area in Wimp colour `ground`: its handle.
fn create_over(
    s: &mut Session,
    visible: [i32; 4],
    extent: [i32; 4],
    flags: u32,
    ground: u8,
) -> u32 {
    let mut words = definition(visible, flags, &[]);
    words[9] = u32::from_le_bytes([COLOURS[4], COLOURS[5], COLOURS[6], COLOURS[7]]);
    words[8] = u32::from_le_bytes([COLOURS[0], COLOURS[1], COLOURS[2], ground]);
    words[10..14].copy_from_slice(&words_of(extent));
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// Window `handle` opened at `visible` and `scroll`, behind `behind`, in
/// `parent` with `linkage`, as `Wimp_OpenWindow`'s nested form opens it:
/// the block as it then stands, or the refusal's number.
fn open_in(
    s: &mut Session,
    handle: u32,
    visible: [i32; 4],
    scroll: [i32; 2],
    parent: u32,
    linkage: u32,
) -> Result<[i32; 6], u32> {
    let [x0, y0, x1, y1] = words_of(visible);
    let block = [
        handle,
        x0,
        y0,
        x1,
        y1,
        scroll[0].cast_unsigned(),
        scroll[1].cast_unsigned(),
        TOP,
    ];
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi_number(
        s,
        wimp::OPEN_WINDOW,
        &[0, BLOCK, common::TASK, parent, linkage],
    )?;
    let mut opened = [0; 6];
    s.kernel
        .os()
        .read_words(BLOCK + 4, &mut opened)
        .expect("read");
    Ok(opened.map(u32::cast_signed))
}

/// `Wimp_GetWindowState`'s nested form: the visible area, the window it is
/// nested in and its linkage.
fn nested_state(s: &mut Session, handle: u32) -> ([i32; 4], u32, u32, u32) {
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    let regs = swi(s, wimp::GET_WINDOW_STATE, &[0, BLOCK, common::TASK]).expect("read");
    let mut words = [0; 8];
    s.kernel
        .os()
        .read_words(BLOCK + 4, &mut words)
        .expect("read");
    (
        [words[0], words[1], words[2], words[3]].map(u32::cast_signed),
        regs.r[3],
        regs.r[4],
        words[7],
    )
}

/// Each redraw the polls ask for, done as it is asked, until they give
/// nothing more: its window and rectangles.
fn redraws(s: &mut Session) -> Vec<(u32, Vec<[i32; 4]>)> {
    let mut done = Vec::new();
    for _ in 0..64 {
        match poll(s, NULLS_MASKED) {
            Ok((REDRAW, words)) => {
                let rects = redrawn(s, words[0]);
                done.push((words[0], rects));
            }
            Ok(_) => {}
            Err(_) => return done,
        }
    }
    panic!("redraws asked for again and again: {done:?}");
}

const PARENT_VISIBLE: [i32; 4] = [200, 200, 800, 700];
const PARENT_EXTENT: [i32; 4] = [0, -1000, 1000, 0];
/// A child's edges linked to its parent's right and top.
const RIGHT_AND_TOP: u32 = 0x00AA_0000;
const NO_FURNITURE: u32 = 0x8000_0000;

/// A parent and two windows nested in it as probe 124 of genuine RISC OS
/// opened them: one linked to its parent's work area, one to its top right.
fn family(s: &mut Session) -> (u32, u32, u32) {
    initialise(s, "Probe", Some(&[]));
    let parent = create_over(s, PARENT_VISIBLE, PARENT_EXTENT, FURNISHED, 1);
    let work = create_over(s, [300, 300, 500, 500], [0, -200, 200, 0], NO_FURNITURE, 11);
    let corner = create_over(s, [700, 600, 780, 680], [0, -80, 80, 0], NO_FURNITURE, 10);
    open(s, parent, PARENT_VISIBLE, [0, 0], TOP);
    open_in(s, work, [300, 300, 500, 500], [0, 0], parent, 0).expect("nested");
    open_in(
        s,
        corner,
        [700, 600, 780, 680],
        [0, 0],
        parent,
        RIGHT_AND_TOP,
    )
    .expect("nested");
    (parent, work, corner)
}

#[test]
fn a_nested_window_follows_its_parent_as_its_linkage_says() {
    let mut s = wimp_session();
    let (parent, work, corner) = family(&mut s);
    assert_eq!(
        nested_state(&mut s, work),
        ([300, 300, 500, 500], parent, 0, 0x8007_0000),
        "open, shown whole, at its full size, nested in its parent"
    );
    assert_eq!(nested_state(&mut s, corner).1, parent);
    assert_eq!(nested_state(&mut s, corner).2, RIGHT_AND_TOP);
    assert_eq!(nested_state(&mut s, parent).1, TOP, "the parent at the top");

    open(&mut s, parent, [250, 230, 850, 730], [0, 0], TOP);
    assert_eq!(
        nested_state(&mut s, work).0,
        [350, 330, 550, 530],
        "moved with it"
    );
    assert_eq!(nested_state(&mut s, corner).0, [750, 630, 830, 710]);

    open(&mut s, parent, [250, 230, 850, 730], [0, -100], TOP);
    assert_eq!(
        nested_state(&mut s, work).0,
        [350, 430, 550, 630],
        "scrolled up with the work area it is linked to"
    );
    assert_eq!(
        nested_state(&mut s, corner).0,
        [750, 630, 830, 710],
        "linked to the visible area, it stays"
    );

    open(&mut s, parent, [250, 230, 650, 630], [0, -100], TOP);
    assert_eq!(
        nested_state(&mut s, work).0,
        [350, 330, 550, 530],
        "down with the top edge, the work area's anchor"
    );
    assert_eq!(
        nested_state(&mut s, corner).0,
        [550, 530, 630, 610],
        "with the right and top edges"
    );
}

#[test]
fn a_nested_window_is_kept_within_its_parent_s_work_area_unless_it_may_leave_it() {
    let mut s = wimp_session();
    let (parent, work, _) = family(&mut s);
    open(&mut s, parent, [250, 230, 650, 630], [0, -100], TOP);
    assert_eq!(
        open_in(&mut s, work, [100, 100, 300, 300], [0, 0], parent, 0),
        Ok([250, 100, 450, 300, 0, 0]),
        "its left edge kept to the work area's, and the block told so"
    );
    let free = create_over(
        &mut s,
        [600, 300, 700, 400],
        [0, -100, 100, 0],
        NO_FURNITURE | 1 << 6,
        12,
    );
    assert_eq!(
        open_in(&mut s, free, [100, 100, 200, 200], [0, 0], parent, 0)
            .map(|block| block[..4].to_vec()),
        Ok(vec![100, 100, 200, 200])
    );
}

#[test]
fn a_parent_s_redraw_leaves_out_its_nested_windows_and_theirs_is_kept_within_it() {
    let mut s = wimp_session();
    let (parent, work, corner) = family(&mut s);
    let given = redraws(&mut s);
    assert_eq!(
        given.iter().map(|(handle, _)| *handle).collect::<Vec<_>>(),
        [corner, work, parent],
        "the frontmost first, each after those nested in it"
    );
    let rects = &given[2].1;
    let area = |rect: &[i32; 4]| (rect[2] - rect[0]) * (rect[3] - rect[1]);
    assert_eq!(
        rects.iter().map(area).sum::<i32>(),
        600 * 500 - 204 * 204 - 84 * 84,
        "less the children's outlines, their borders with them"
    );
    let outlines = [[298, 298, 502, 502], [698, 598, 782, 682]];
    assert!(rects.iter().all(|rect| outlines.iter().all(|outline| {
        rect[2] <= outline[0]
            || outline[2] <= rect[0]
            || rect[3] <= outline[1]
            || outline[3] <= rect[1]
    })));

    open(&mut s, parent, [250, 230, 650, 630], [0, -100], TOP);
    redraws(&mut s);
    open_in(&mut s, work, [100, 100, 300, 300], [0, 0], parent, 0).expect("moved");
    redraws(&mut s);
    swi(
        &mut s,
        wimp::FORCE_REDRAW,
        &[work, 0, u32::MAX - 199, 200, 0],
    )
    .expect("forced");
    assert_eq!(
        redrawn(&mut s, work),
        [[250, 230, 450, 300]],
        "clipped to its parent's visible area"
    );
}

#[test]
fn a_nested_window_s_pixels_show_in_its_top_level_window_s_surface() {
    let mut s = wimp_session();
    let (parent, work, corner) = family(&mut s);
    let order: Vec<u32> = redraws(&mut s).iter().map(|(handle, _)| *handle).collect();
    assert_eq!(order, [corner, work, parent]);
    let (base, width, _) = surface_of(&mut s, (300, 250));
    let at = |s: &mut Session, x: i32, y: i32| {
        let (column, row) = ((x - 200) / 2, (700 - y) / 2);
        s.kernel
            .os()
            .read_word(base + 16 + 44 + 4 * (row.cast_unsigned() * width + column.cast_unsigned()))
            .expect("a pixel")
    };
    assert_eq!(
        at(&mut s, 400, 400),
        RED,
        "the nested window's red work area"
    );
    assert_eq!(at(&mut s, 250, 250), GREY, "the parent's own");
    assert_eq!(
        at(&mut s, 740, 640),
        0x0000_CC00,
        "the corner window's, Wimp colour 10"
    );
    assert_eq!(
        at(&mut s, 298, 400),
        0,
        "its border, in its frame colour, Wimp colour 7"
    );
}

#[test]
fn a_nested_window_reaching_past_its_parent_s_edge_shows_what_of_it_is_inside() {
    let mut s = wimp_session();
    let (parent, work, _) = family(&mut s);
    redraws(&mut s);
    open(&mut s, parent, PARENT_VISIBLE, [150, 0], TOP);
    redraws(&mut s);
    assert_eq!(
        nested_state(&mut s, work).0,
        [150, 300, 350, 500],
        "scrolled past its parent's left edge"
    );
    let (base, width, _) = surface_of(&mut s, (300, 250));
    let (column, row) = ((250 - 200) / 2, (700 - 400) / 2);
    let pixel = s
        .kernel
        .os()
        .read_word(base + 16 + 44 + 4 * (row * width + column))
        .expect("a pixel");
    assert_eq!(pixel, RED, "what of it is inside its parent shows there");
}

/// A nested window's furniture is the desktop's to draw: its top-level
/// window's view names it, with where its outline lies and where of that its
/// border and furniture show.
#[test]
fn a_nested_window_s_furniture_is_told_the_desktop_with_where_it_shows() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let parent = create_over(&mut s, PARENT_VISIBLE, PARENT_EXTENT, FURNISHED, 1);
    let child = create_over(
        &mut s,
        [300, 300, 500, 500],
        [0, -400, 400, 0],
        FURNISHED,
        11,
    );
    open(&mut s, parent, PARENT_VISIBLE, [0, 0], TOP);
    open_in(&mut s, child, [300, 300, 500, 500], [0, 0], parent, 0).expect("nested");
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut told = Vec::new();
    (desktop.windows)(&mut os, &mut |view| {
        let nested: Vec<_> = view
            .nested
            .iter()
            .map(|nested| {
                (
                    nested.handle,
                    nested.furniture & FURNISHED,
                    nested.visible,
                    nested.outline,
                    nested.ring.len(),
                )
            })
            .collect();
        told.push((view.handle, nested));
    });
    let [(top, nested)] = told.as_slice() else {
        panic!("one top-level window: {told:?}");
    };
    assert_eq!(*top, parent);
    let [(handle, furniture, visible, outline, ring)] = nested.as_slice() else {
        panic!("one nested window: {nested:?}");
    };
    assert_eq!(
        (*handle, *furniture, *visible),
        (child, 0x7F00_0000, [300, 300, 500, 500]),
        "every piece of furniture, bits 24 to 30"
    );
    assert!(
        outline[0] < visible[0] && outline[1] < visible[1] && outline[3] > visible[3],
        "its border, bars and title bar about it: {outline:?}"
    );
    assert!(*ring > 0, "and they show");
}

#[test]
fn a_nested_window_holding_the_caret_is_told_the_desktop_as_focused() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let parent = create_over(&mut s, PARENT_VISIBLE, PARENT_EXTENT, FURNISHED, 1);
    let child = create_over(
        &mut s,
        [300, 300, 500, 500],
        [0, -400, 400, 0],
        FURNISHED,
        11,
    );
    open(&mut s, parent, PARENT_VISIBLE, [0, 0], TOP);
    open_in(&mut s, child, [300, 300, 500, 500], [0, 0], parent, 0).expect("nested");
    let focused = |s: &mut Session| {
        let mut os = s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        let mut focused = Vec::new();
        (desktop.windows)(&mut os, &mut |view| {
            focused.extend(view.nested.iter().map(|nested| nested.focused));
        });
        focused
    };
    assert_eq!(focused(&mut s), [false], "no caret");
    swi(
        &mut s,
        wimp::SET_CARET_POSITION,
        &[child, u32::MAX, 10, (-30i32).cast_unsigned(), 40, u32::MAX],
    )
    .expect("the caret set");
    assert_eq!(focused(&mut s), [true], "the caret in it");
    swi(
        &mut s,
        wimp::SET_CARET_POSITION,
        &[parent, u32::MAX, 10, (-30i32).cast_unsigned(), 40, u32::MAX],
    )
    .expect("the caret moved");
    assert_eq!(focused(&mut s), [false], "the caret in its parent");
}

/// The surface `size` pixels across and down, among several.
fn surface_of(s: &mut Session, size: (u32, u32)) -> (u32, u32, u32) {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut area = u32::MAX;
    loop {
        area = swi(s, DYNAMIC_AREA, &[3, area]).expect("enumerated").r[1];
        assert_ne!(area, u32::MAX, "a surface of {size:?}");
        let info = swi(s, DYNAMIC_AREA, &[2, area]).expect("read");
        let (title, _) = s
            .kernel
            .os()
            .read_until(info.r[8], 32, |b| b == 0)
            .expect("its title");
        if title != b"Wimp window" {
            continue;
        }
        let mut sprite = [0; 7];
        s.kernel
            .os()
            .read_words(info.r[3] + 16, &mut sprite)
            .expect("its sprite");
        if (sprite[4] + 1, sprite[5] + 1) == size {
            return (info.r[3], size.0, size.1);
        }
    }
}

#[test]
fn the_window_tree_is_walked_as_wimp_extend_walks_it() {
    let mut s = wimp_session();
    let (parent, work, corner) = family(&mut s);
    let walk = |s: &mut Session, reason: u32, from: u32| {
        swi(s, wimp::EXTEND, &[reason, from]).expect("walked").r[1]
    };
    assert_eq!(walk(&mut s, 6, work), parent, "its parent");
    assert_eq!(walk(&mut s, 7, parent), corner, "the frontmost nested");
    assert_eq!(walk(&mut s, 8, parent), work, "the backmost");
    assert_eq!(walk(&mut s, 9, corner), work, "the one behind it");
    assert_eq!(walk(&mut s, 10, work), corner, "the one in front of it");
    assert_eq!(walk(&mut s, 6, parent), TOP, "none");
    assert_eq!(walk(&mut s, 9, work), TOP);
    assert_eq!(
        walk(&mut s, 7, TOP),
        parent,
        "the top-level stack's frontmost"
    );
    assert_eq!(walk(&mut s, 6, TOP), TOP);
    assert_eq!(
        swi(&mut s, wimp::EXTEND, &[12, 0x1111, 0x2222, 0x3333]).map(|regs| regs.r[..4].to_vec()),
        Ok(vec![12, 0x1111, 0x2222, 0x3333]),
        "a reason it does not take leaves every register"
    );
}

#[test]
fn a_window_cannot_be_nested_in_itself_or_in_one_nested_in_it() {
    let mut s = wimp_session();
    let (parent, work, _) = family(&mut s);
    assert_eq!(
        open_in(&mut s, parent, PARENT_VISIBLE, [0, 0], parent, 0),
        Err(0x2AA),
        "in itself"
    );
    assert_eq!(
        open_in(&mut s, parent, PARENT_VISIBLE, [0, 0], work, 0),
        Err(0x2AA)
    );
    assert_eq!(
        open_in(&mut s, work, [300, 300, 500, 500], [0, 0], 0x1234_5679, 0),
        Err(0x288),
        "in no window"
    );
}

#[test]
fn closing_a_parent_hides_its_nested_windows_and_deleting_it_leaves_them_closed_at_the_top() {
    let mut s = wimp_session();
    let (parent, work, corner) = family(&mut s);
    redraws(&mut s);
    s.kernel.os().write_word(BLOCK, parent).expect("handle");
    swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
    assert_eq!(
        nested_state(&mut s, work).3 & OPEN,
        OPEN,
        "still open, though nothing shows of it"
    );
    assert_eq!(redraws(&mut s), [], "nothing of them to draw");
    open(&mut s, parent, PARENT_VISIBLE, [0, 0], TOP);
    let given: Vec<u32> = redraws(&mut s).iter().map(|(handle, _)| *handle).collect();
    assert_eq!(
        given,
        [corner, work, parent],
        "all shown again, so drawn again"
    );

    s.kernel.os().write_word(BLOCK, parent).expect("handle");
    swi(&mut s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("deleted");
    let (_, nested_in, linkage, flags) = nested_state(&mut s, corner);
    assert_eq!(
        (nested_in, linkage, flags & OPEN),
        (TOP, RIGHT_AND_TOP, 0),
        "closed and made top-level, its linkage kept"
    );
}

/// Each open window holds its pixels in a dynamic area of its own, which
/// reserves no more address space than it holds: as many windows show as the
/// desktop shows, and one grown past its area's size is shown in a larger.
#[test]
fn as_many_windows_show_as_the_desktop_shows_and_each_may_grow() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let mut handles = Vec::new();
    for n in 0..200 {
        let at = 100 + (n % 20) * 20;
        let visible = [at, at, at + 400, at + 300];
        let handle = create_over(&mut s, visible, PARENT_EXTENT, FURNISHED, 1);
        let [x0, y0, x1, y1] = words_of(visible);
        let block = [handle, x0, y0, x1, y1, 0, 0, TOP];
        s.kernel.os().write_words(BLOCK, &block).expect("the block");
        swi(&mut s, wimp::OPEN_WINDOW, &[0, BLOCK]).unwrap_or_else(|e| panic!("window {n}: {e:?}"));
        handles.push(handle);
    }
    open(&mut s, handles[0], [100, 100, 900, 900], [0, 0], TOP);
    assert_eq!(
        nested_state(&mut s, handles[0]).0,
        [100, 100, 900, 900],
        "grown, and shown at its new size"
    );
}

#[test]
fn windows_nest_no_deeper_than_the_wimp_keeps_them() {
    const NESTING_MOST: usize = 64;
    const TOO_DEEP: u32 = 0x284;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let visible = [200, 200, 216, 216];
    let top = create_over(&mut s, visible, PARENT_EXTENT, NO_FURNITURE, 1);
    open(&mut s, top, visible, [0, 0], TOP);
    let mut parent = top;
    for _ in 1..NESTING_MOST {
        let nested = create_over(&mut s, visible, PARENT_EXTENT, NO_FURNITURE, 1);
        open_in(&mut s, nested, visible, [0, 0], parent, 0).expect("nested");
        parent = nested;
    }
    let deepest = create_over(&mut s, visible, PARENT_EXTENT, NO_FURNITURE, 1);
    assert_eq!(
        open_in(&mut s, deepest, visible, [0, 0], parent, 0),
        Err(TOO_DEEP),
        "one window deeper than the most is refused"
    );
    // Nor may a tree be brought under another to stand too deep as a whole.
    let pair = create_over(&mut s, visible, PARENT_EXTENT, NO_FURNITURE, 1);
    open(&mut s, pair, visible, [0, 0], TOP);
    let under = create_over(&mut s, visible, PARENT_EXTENT, NO_FURNITURE, 1);
    open_in(&mut s, under, visible, [0, 0], pair, 0).expect("nested");
    assert_eq!(
        open_in(&mut s, pair, visible, [0, 0], parent, 0),
        Err(TOO_DEEP),
        "a tree two deep under the deepest window is too deep"
    );
    let (_, above, ..) = nested_state(&mut s, parent);
    let (_, shallow, ..) = nested_state(&mut s, above);
    assert_eq!(
        open_in(&mut s, pair, visible, [0, 0], shallow, 0).map(|_| ()),
        Ok(()),
        "and fits two levels up, its own two deep reaching the most"
    );
}

#[test]
fn deleting_a_parent_makes_its_closed_nested_windows_top_level_too() {
    let mut s = wimp_session();
    let (parent, _, corner) = family(&mut s);
    s.kernel.os().write_word(BLOCK, corner).expect("handle");
    swi(&mut s, wimp::CLOSE_WINDOW, &[0, BLOCK]).expect("closed");
    assert_eq!(nested_state(&mut s, corner).1, parent, "closed, still its");
    s.kernel.os().write_word(BLOCK, parent).expect("handle");
    swi(&mut s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("deleted");
    let (_, nested_in, linkage, _) = nested_state(&mut s, corner);
    assert_eq!(
        (nested_in, linkage),
        (TOP, RIGHT_AND_TOP),
        "top-level, so no later window reusing the handle takes it in"
    );
}

/// Each event the polls give, redraws done as they are asked and left out,
/// until they give nothing more.
fn events_drawing(s: &mut Session) -> Vec<(u32, [u32; 8])> {
    let mut given = Vec::new();
    for _ in 0..64 {
        match poll(s, NULLS_MASKED) {
            Ok((REDRAW, words)) => {
                redrawn(s, words[0]);
            }
            Ok(event) => given.push(event),
            Err(_) => return given,
        }
    }
    panic!("events given again and again: {given:x?}");
}

/// The desktop's screen changing is a mode change to its tasks: told as one,
/// and each open window's task then asked to open it where it stands, which
/// puts it on the new screen once, unless it may leave it.
#[test]
fn a_change_of_the_desktop_s_screen_is_told_as_a_mode_change_and_brings_windows_onto_it() {
    use tairix_riscos_kernel::swi::os::READ_MODE_VARIABLE;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let handle = create(&mut s, FURNISHED, &[]);
    open(&mut s, handle, [1400, 600, 1800, 900], [0, 0], TOP);
    let free = create(&mut s, FURNISHED | NO_BOUNDS, &[]);
    open(&mut s, free, [1500, 700, 1900, 1000], [0, 0], TOP);
    events_drawing(&mut s);
    let smaller = DesktopScreen {
        width: 800,
        height: 600,
        ..DesktopScreen::REFERENCE
    };
    s.kernel.os().set_desktop_screen(smaller);
    let events = events_drawing(&mut s);
    let told: Vec<u32> = events
        .iter()
        .filter(|(reason, _)| *reason == USER_MESSAGE)
        .map(|(_, words)| words[4])
        .collect();
    assert_eq!(
        told,
        [9, 0x400CF, 0x400C1],
        "the palette, the font, then the mode, as RISC OS 5.30 tells of a mode change"
    );
    let asked: Vec<[u32; 8]> = events
        .into_iter()
        .filter(|(reason, _)| *reason == OPEN_REQUEST)
        .map(|(_, words)| words)
        .collect();
    let request = |handle: u32, visible: [i32; 4]| {
        let [x0, y0, x1, y1] = words_of(visible);
        [handle, x0, y0, x1, y1, 0, 0, handle]
    };
    assert_eq!(
        asked,
        [
            request(handle, [1400, 600, 1800, 900]),
            request(free, [1500, 700, 1900, 1000])
        ],
        "each asked to be opened where it stands, the backmost first"
    );
    for words in &asked {
        s.kernel.os().write_words(BLOCK, words).expect("the block");
        swi(&mut s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
    }
    let limit = |s: &mut Session, variable: u32| {
        swi(s, READ_MODE_VARIABLE, &[u32::MAX, variable])
            .expect("read")
            .r[2]
    };
    assert_eq!(
        (limit(&mut s, 11), limit(&mut s, 12)),
        (799, 599),
        "the task's screen made the desktop's new one"
    );
    let [x0, y0, x1, y1, ..] = state(&mut s, handle).expect("its state");
    let outline_right = x1.cast_signed() + 40;
    assert!(
        outline_right <= 1600 && y1.cast_signed() + 40 <= 1200,
        "brought onto the smaller screen: {:?}",
        [x0, y0, x1, y1]
    );
    let [x0, y0, ..] = state(&mut s, free).expect("its state");
    assert_eq!(
        [x0, y0],
        [1500, 700],
        "one that may leave it left where it is"
    );
    open(&mut s, handle, [1400, 600, 1800, 900], [0, 0], TOP);
    let [x0, y0, ..] = state(&mut s, handle).expect("its state");
    assert_eq!([x0, y0], [1400, 600], "once: then it goes where it is put");
}

/// A window whose indirected title its task's memory no longer holds keeps
/// the title last read: the desktop's own look of it takes no abort, so its
/// task's polls go on.
#[test]
fn a_title_its_task_no_longer_holds_fails_none_of_its_polls() {
    use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let made = swi(
        &mut s,
        DYNAMIC_AREA,
        &[0, u32::MAX, 4096, u32::MAX, 0, 4096, 0, 0, 0],
    )
    .expect("an area");
    let (area, base) = (made.r[1], made.r[3]);
    s.kernel
        .os()
        .write_terminated(base, b"Calc", 13, 16)
        .expect("its title");
    let mut words = definition(VISIBLE, FURNISHED, &[]);
    words[14] = 0x119;
    words[18..21].copy_from_slice(&[base, u32::MAX, 16]);
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    swi(&mut s, wimp::CREATE_WINDOW, &[0, DEFINITION]).expect("made");
    swi(&mut s, DYNAMIC_AREA, &[1, area]).expect("removed");
    for _ in 0..2 {
        let mut regs = tairix_riscos_kernel::os::Regs::default();
        regs.r[..2].copy_from_slice(&[NULLS_MASKED, BLOCK]);
        let polled = s
            .kernel
            .os()
            .perform(tairix_riscos_kernel::swi::X | wimp::POLL, &mut regs);
        assert!(
            !matches!(
                polled,
                Err(tairix_riscos_kernel::os::Fail::Unwind(
                    tairix_riscos_kernel::os::Unwind::Abort(_)
                ))
            ),
            "no abort"
        );
    }
}
