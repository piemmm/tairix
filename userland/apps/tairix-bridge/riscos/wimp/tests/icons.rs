//! Icons drawn as genuine RISC OS 5.30 was probed drawing them at eigen factor
//! 1, on a 32bpp desktop but where another depth is said: its colours' guns
//! repeated into eight bits, each border kind's rings and mitred corners,
//! selection and shading, the text's margins, place and clipping, sprites
//! against the box with the border over them, and `tile_1` across a colour 1
//! work area.

mod common;

use common::{drained_with, initialise, session_of, swi, wimp_session, BLOCK, MODULES};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{command, Session};
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::swi::os::{DYNAMIC_AREA, SPRITE_OP};
use tairix_riscos_kernel::swi::wimp;
use tairix_vdu::palette::{default_256, internal, WIMP};

const DEFINITION: u32 = 0xA000;
const ICON: u32 = 0xA400;
const TEXTS: u32 = 0xB000;
const AREA: u32 = 0xC000;
const NAME: u32 = 0xBF00;
/// The probes' window: a borderless auto-redraw window 540 by 400 pixels.
const VISIBLE: [u32; 4] = [100, 100, 1180, 900];
const NEW_AUTO_REDRAW: u32 = 0x8000_0010;
const INDIRECTED: u32 = 0x100;
const SELECTED: u32 = 0x20_0000;
const SHADED: u32 = 0x40_0000;
/// Text, border, centred both ways, filled: black on white, and black on
/// colour 1.
const ON_WHITE: u32 = 0x0700_003D;
const ON_GREY: u32 = 0x1700_003D;
const BORDERLESS: u32 = !4;

const WHITE: u32 = 0xFF_FFFF;
const GREY_1: u32 = 0xDD_DDDD;
const GREY_2: u32 = 0xBB_BBBB;
const GREY_3: u32 = 0x99_9999;
const GREY_4: u32 = 0x77_7777;
const BLACK: u32 = 0;
/// Colour 12 as the screen shows it, &BBGGRR.
const CREAM: u32 = 0xBB_EEEE;

/// A window of the probes' shape, work area colour `background` and sprites
/// in `area`.
fn window(s: &mut Session, background: u8, area: u32) -> u32 {
    let mut words = [0u32; 22];
    words[..4].copy_from_slice(&VISIBLE);
    words[6] = u32::MAX;
    words[7] = NEW_AUTO_REDRAW;
    {
        let mut os = s.kernel.os();
        os.write_words(DEFINITION, &words).expect("the block");
        os.write_bytes(DEFINITION + 32, &[255, 2, 7, background, 3, 1, 12, 0])
            .expect("its colours");
        let extent = [0, (-800i32).cast_unsigned(), 1080, 0];
        os.write_words(DEFINITION + 40, &extent)
            .expect("its extent");
        os.write_words(DEFINITION + 64, &[area])
            .expect("its sprites");
    }
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// The icon of the probes' grid at column `c` and row `r`: 240 by 80 OS
/// units, 20 in from the work area's top left, 260 across and 100 down.
const fn cell(c: i32, r: i32) -> [i32; 4] {
    [20 + 260 * c, -100 - 100 * r, 260 + 260 * c, -20 - 100 * r]
}

/// Icon `bbox` of `flags` in window `handle`: `text`, indirected with
/// `validation` where `flags` ask, the next free text space at `text_at`.
fn icon(
    s: &mut Session,
    handle: u32,
    bbox: [i32; 4],
    flags: u32,
    (text, validation): (&str, &str),
    text_at: &mut u32,
) {
    let mut os = s.kernel.os();
    let mut block = vec![handle];
    block.extend(bbox.map(i32::cast_unsigned));
    block.push(flags);
    os.write_words(ICON, &block).expect("the icon");
    if flags & INDIRECTED == 0 {
        let mut data = [0u8; 12];
        data[..text.len()].copy_from_slice(text.as_bytes());
        data[text.len()] = 13;
        os.write_bytes(ICON + 24, &data).expect("its data");
    } else {
        let mut put = |bytes: &str| {
            let at = *text_at;
            os.write_terminated(at, bytes.as_bytes(), 13, 256)
                .expect("the text");
            *text_at += u32::try_from(bytes.len()).expect("short") + 1;
            at
        };
        let text_ptr = put(text);
        let validation_ptr = if validation.is_empty() {
            u32::MAX
        } else {
            put(validation)
        };
        let length = u32::try_from(text.len()).expect("short") + 1;
        os.write_words(ICON + 24, &[text_ptr, validation_ptr, length])
            .expect("its data");
    }
    swi(s, wimp::CREATE_ICON, &[0, ICON]).expect("made");
}

/// Window `handle` opened at the front, scrolled to `scroll`.
fn open(s: &mut Session, handle: u32, scroll: (i32, i32)) {
    s.kernel.os().write_words(BLOCK, &[handle]).expect("named");
    swi(s, wimp::GET_WINDOW_STATE, &[0, BLOCK]).expect("read");
    let words = [scroll.0.cast_unsigned(), scroll.1.cast_unsigned(), u32::MAX];
    s.kernel.os().write_words(BLOCK + 20, &words).expect("set");
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
}

/// The surface of the window whose surface is `width` by `height` pixels.
struct Shown {
    base: u32,
    width: u32,
}

impl Shown {
    fn of(s: &mut Session, (width, height): (u32, u32)) -> Self {
        let mut area = u32::MAX;
        loop {
            area = swi(s, DYNAMIC_AREA, &[3, area]).expect("enumerated").r[1];
            assert_ne!(area, u32::MAX, "a surface of {width} by {height}");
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
            if (sprite[4] + 1, sprite[5] + 1) == (width, height) {
                return Self {
                    base: info.r[3],
                    width,
                };
            }
        }
    }

    /// The pixel `x` across and `y` down, &BBGGRR.
    fn at(&self, s: &mut Session, x: u32, y: u32) -> u32 {
        let pixel = s
            .kernel
            .os()
            .read_word(self.base + 16 + 44 + 4 * (y * self.width + x))
            .expect("a pixel");
        // Above its colour lies the number a paletted desktop knows it by.
        pixel & 0xFF_FFFF
    }

    /// The pixels down from icon `c, r`'s top edge, six in from its left.
    fn down(&self, s: &mut Session, (c, r): (u32, u32), count: u32) -> Vec<u32> {
        let (x, top) = (10 + 130 * c + 6, 10 + 50 * r);
        (top..top + count).map(|y| self.at(s, x, y)).collect()
    }

    /// The pixels up from icon `c, r`'s bottom edge.
    fn up(&self, s: &mut Session, (c, r): (u32, u32), count: u32) -> Vec<u32> {
        let (x, bottom) = (10 + 130 * c + 6, 50 + 50 * r - 1);
        (0..count).map(|n| self.at(s, x, bottom - n)).collect()
    }
}

/// A session whose window, of work area colour `background`, holds `icons`
/// at the probes' grid places: its surface.
fn drawn(background: u8, icons: &[((i32, i32), u32, &str, &str)]) -> (Session, Shown) {
    let placed: Vec<_> = icons
        .iter()
        .map(|&((c, r), flags, text, validation)| (cell(c, r), flags, text, validation))
        .collect();
    drawn_at(background, &placed)
}

/// A session whose window, of work area colour `background`, holds `icons`
/// at their boxes: its surface.
fn drawn_at(background: u8, icons: &[([i32; 4], u32, &str, &str)]) -> (Session, Shown) {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, background, 1);
    let mut text_at = TEXTS;
    for &(bbox, flags, text, validation) in icons {
        icon(
            &mut s,
            handle,
            bbox,
            flags,
            (text, validation),
            &mut text_at,
        );
    }
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    (s, shown)
}

#[test]
fn the_wimp_s_colours_are_drawn_with_each_gun_s_four_bits_repeated() {
    let (mut s, shown) = drawn(
        1,
        &[
            ((0, 0), ON_WHITE & BORDERLESS, "", ""),
            ((1, 0), 0xC700_0039, "", ""),
        ],
    );
    assert_eq!(shown.at(&mut s, 20, 20), WHITE, "F0F0F0 drawn as FFFFFF");
    assert_eq!(shown.at(&mut s, 150, 20), CREAM, "B0E0E0 drawn as BBEEEE");
    assert_eq!(shown.at(&mut s, 5, 5), GREY_1, "the work area, D0D0D0");
}

#[test]
fn the_palette_keeps_four_bits_a_gun_and_its_gcols_as_they_started() {
    let mut s = wimp_session();
    let at = 0x9800;
    swi(&mut s, wimp::READ_PALETTE, &[0, at]).expect("read");
    s.kernel
        .os()
        .write_word(at + 36, 0x1234_5600)
        .expect("colour 9");
    swi(&mut s, wimp::SET_PALETTE, &[0, at]).expect("set");
    swi(&mut s, wimp::READ_PALETTE, &[0, at]).expect("read again");
    assert_eq!(
        s.kernel.os().read_word(at + 36).expect("colour 9"),
        0x1030_503E,
        "the top four bits of each, the GCOL of the colour it started as"
    );
}

/// An icon at a place of the probes' grid, of flags, text and validation,
/// and the six pixels into its top and bottom edges genuine RISC OS 5.30
/// drew, from the outside in.
type Edges<'a> = ((i32, i32), u32, &'a str, &'a str, [u32; 6], [u32; 6]);

/// The edges of the icons of `icons` as genuine RISC OS 5.30 drew them.
fn assert_edges(background: u8, icons: &[Edges<'_>]) {
    let shown: Vec<_> = icons
        .iter()
        .map(|&(at, flags, text, validation, ..)| (at, flags, text, validation))
        .collect();
    let (mut s, surface) = drawn(background, &shown);
    for &((c, r), _, text, validation, top, bottom) in icons {
        let at = (c.cast_unsigned(), r.cast_unsigned());
        assert_eq!(surface.down(&mut s, at, 6), top, "{text} {validation}: top");
        assert_eq!(
            surface.up(&mut s, at, 6),
            bottom,
            "{text} {validation}: bottom"
        );
    }
}

#[test]
fn each_border_kind_is_drawn_in_the_rings_genuine_risc_os_draws() {
    const R: u32 = ON_GREY | INDIRECTED | 0x1000_0000;
    let (w, g1, g2, g4, k, c) = (WHITE, GREY_1, GREY_2, GREY_4, BLACK, CREAM);
    assert_edges(
        1,
        &[
            (
                (0, 0),
                ON_WHITE,
                "Plain",
                "",
                [k, w, w, w, w, w],
                [k, w, w, w, w, w],
            ),
            (
                (1, 0),
                R,
                "Slab out",
                "R1",
                [w, w, g1, g1, g1, g1],
                [g4, g4, g1, g1, g1, g1],
            ),
            (
                (2, 0),
                R,
                "Slab in",
                "R2",
                [g4, g4, g1, g1, g1, g1],
                [w, w, g1, g1, g1, g1],
            ),
            (
                (3, 0),
                R,
                "Ridge",
                "R3",
                [w, w, g2, g2, g1, g1],
                [g2, g2, w, w, g1, g1],
            ),
            (
                (0, 1),
                R,
                "Channel",
                "R4",
                [g2, g2, w, w, g1, g1],
                [w, w, g2, g2, g1, g1],
            ),
            (
                (1, 1),
                R,
                "Action",
                "R5",
                [w, w, g1, g1, g1, g1],
                [g4, g4, g1, g1, g1, g1],
            ),
            (
                (2, 1),
                R,
                "Default",
                "R6",
                [g4, g4, c, c, w, w],
                [w, w, c, c, g4, g4],
            ),
            (
                (3, 1),
                ON_WHITE | INDIRECTED,
                "Writable",
                "R7",
                [g4, g4, g1, g1, k, w],
                [w, w, g1, g1, k, w],
            ),
            (
                (0, 2),
                R,
                "Plain",
                "R0",
                [k, g1, g1, g1, g1, g1],
                [k, g1, g1, g1, g1, g1],
            ),
            (
                (1, 2),
                R,
                "Unknown",
                "R9",
                [k, g1, g1, g1, g1, g1],
                [k, g1, g1, g1, g1, g1],
            ),
        ],
    );
}

#[test]
fn a_ring_s_corners_are_mitred_its_top_right_the_right_s_and_bottom_left_the_left_s() {
    let (mut s, shown) = drawn(1, &[((0, 0), ON_GREY | INDIRECTED, "R", "R1")]);
    let (x0, x1, top, bottom) = (10, 129, 10, 49);
    let corner = |s: &mut Session, x: u32, y: u32| shown.at(s, x, y);
    assert_eq!(
        [corner(&mut s, x1, top), corner(&mut s, x1 - 1, top)],
        [GREY_4, WHITE],
        "the outer frame's top right is the right's"
    );
    assert_eq!(
        [
            corner(&mut s, x1 - 1, top + 1),
            corner(&mut s, x1 - 2, top + 1)
        ],
        [GREY_4, WHITE],
        "and the inner frame's"
    );
    assert_eq!(
        [corner(&mut s, x0, bottom), corner(&mut s, x0 + 1, bottom)],
        [WHITE, GREY_4],
        "the outer frame's bottom left is the left's"
    );
}

#[test]
fn selection_exchanges_colours_but_presses_an_action_button_in_its_own() {
    const R: u32 = ON_GREY | INDIRECTED | SELECTED;
    let (w, g1, g3, g4, k) = (WHITE, GREY_1, GREY_3, GREY_4, BLACK);
    let red = 0x00_00DD;
    assert_edges(
        1,
        &[
            (
                (0, 0),
                ON_WHITE | SELECTED,
                "Plain",
                "",
                [w, k, k, k, k, k],
                [w, k, k, k, k, k],
            ),
            (
                (1, 0),
                R,
                "Slab out",
                "R1",
                [w, w, k, k, k, k],
                [g4, g4, k, k, k, k],
            ),
            (
                (2, 0),
                R,
                "Action",
                "R5",
                [g4, g4, g3, g3, g3, g3],
                [w, w, g3, g3, g3, g3],
            ),
            (
                (3, 0),
                R,
                "Action",
                "R5,11",
                [g4, g4, red, red, red, red],
                [w, w, red, red, red, red],
            ),
            (
                (0, 1),
                R,
                "Action",
                "R5,16",
                [g4, g4, w, w, w, w],
                [w, w, w, w, w, w],
            ),
            (
                (1, 1),
                R,
                "Slab out",
                "R1,11",
                [w, w, k, k, k, k],
                [g4, g4, k, k, k, k],
            ),
            (
                (2, 1),
                ON_WHITE | INDIRECTED | SELECTED,
                "Writable",
                "R7",
                [g4, g4, g1, g1, w, k],
                [w, w, g1, g1, w, k],
            ),
            (
                (3, 1),
                R,
                "Default",
                "R6",
                [g4, g4, CREAM, CREAM, g4, g4],
                [w, w, CREAM, CREAM, w, w],
            ),
        ],
    );
}

#[test]
fn shading_greys_a_plain_icon_s_foreground_and_a_shaped_one_s_every_colour() {
    let (half, g1, w) = (0x80_8080, GREY_1, WHITE);
    let (shaded_g1, shaded_g3, shaded_g4) = (0xEE_EEEE, 0xCC_CCCC, 0xBB_BBBB);
    let red_shaded = 0xA1_A1A1;
    assert_edges(
        1,
        &[
            (
                (0, 0),
                ON_GREY | SHADED,
                "Grey",
                "",
                [half, g1, g1, g1, g1, g1],
                [half, g1, g1, g1, g1, g1],
            ),
            (
                (1, 0),
                0x0B40_003D,
                "Red",
                "",
                [red_shaded, w, w, w, w, w],
                [red_shaded, w, w, w, w, w],
            ),
            (
                (2, 0),
                ON_WHITE | SHADED | SELECTED,
                "Both",
                "",
                [w, half, half, half, half, half],
                [w, half, half, half, half, half],
            ),
            (
                (3, 0),
                ON_GREY | INDIRECTED | SHADED,
                "Action",
                "R5",
                [w, w, shaded_g1, shaded_g1, shaded_g1, shaded_g1],
                [
                    shaded_g4, shaded_g4, shaded_g1, shaded_g1, shaded_g1, shaded_g1,
                ],
            ),
            (
                (0, 1),
                ON_GREY | INDIRECTED | SHADED | SELECTED,
                "Action",
                "R5",
                [
                    shaded_g4, shaded_g4, shaded_g3, shaded_g3, shaded_g3, shaded_g3,
                ],
                [w, w, shaded_g3, shaded_g3, shaded_g3, shaded_g3],
            ),
            (
                (1, 1),
                ON_GREY | INDIRECTED | SHADED,
                "Plain",
                "R0",
                [half, g1, g1, g1, g1, g1],
                [half, g1, g1, g1, g1, g1],
            ),
        ],
    );
}

/// Where the caret stands at index `index` in icon `icon` of window
/// `handle`: its x, y and height.
fn caret(s: &mut Session, handle: u32, icon: u32, index: u32) -> [i32; 3] {
    swi(
        s,
        wimp::SET_CARET_POSITION,
        &[handle, icon, u32::MAX, u32::MAX, u32::MAX, index],
    )
    .expect("set");
    swi(s, wimp::GET_CARET_POSITION, &[0, BLOCK]).expect("read");
    let mut words = [0; 5];
    s.kernel
        .os()
        .read_words(BLOCK, &mut words)
        .expect("its block");
    [
        words[2].cast_signed(),
        words[3].cast_signed(),
        words[4].cast_signed(),
    ]
}

#[test]
fn system_font_text_stands_its_margin_and_its_border_s_width_from_each_side() {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    let mut text_at = TEXTS;
    // Writable, left-aligned, then right-aligned, in each border.
    let borders = [
        ("", false),
        ("", true),
        ("R1", true),
        ("R3", true),
        ("R6", true),
        ("R7", true),
    ];
    for (n, &(validation, border)) in (0..).zip(&borders) {
        let flags = 0x0700_F131 | (u32::from(border) * 4);
        icon(
            &mut s,
            handle,
            cell(n % 4, n / 4),
            flags,
            ("Mmm", validation),
            &mut text_at,
        );
        icon(
            &mut s,
            handle,
            cell(n % 4, 2 + n / 4),
            flags | 0x200,
            ("Mmm", validation),
            &mut text_at,
        );
    }
    open(&mut s, handle, (0, 0));
    for (n, margin) in (0u32..).zip([6, 8, 10, 14, 18, 16]) {
        let [x0, ..] = cell((n % 4).cast_signed(), (n / 4).cast_signed());
        assert_eq!(
            caret(&mut s, handle, 2 * n, 0)[0] - x0,
            margin,
            "left, border {n}"
        );
        let [_, _, rx1, _] = cell((n % 4).cast_signed(), (2 + n / 4).cast_signed());
        assert_eq!(
            rx1 - caret(&mut s, handle, 2 * n + 1, 3)[0],
            margin,
            "right, border {n}"
        );
    }
}

#[test]
fn the_system_font_s_caret_is_a_vdu_5_caret_reaching_below_and_above_its_text() {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    let mut text_at = TEXTS;
    icon(
        &mut s,
        handle,
        cell(0, 0),
        0x0700_F131,
        ("Mmm", ""),
        &mut text_at,
    );
    open(&mut s, handle, (0, 0));
    let [_, y, height] = caret(&mut s, handle, 0, 0);
    assert_eq!(
        (y, height),
        (-78, 0x0100_0028),
        "as genuine RISC OS 5.30 reports it"
    );
}

#[test]
fn text_too_wide_for_its_icon_is_set_at_its_right_and_cut_to_inside_its_border() {
    let long = "MMMMMMMMMMMMMMMMMMMM";
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    let mut text_at = TEXTS;
    let slab = ON_GREY | INDIRECTED;
    icon(&mut s, handle, cell(0, 0), slab, (long, "R1"), &mut text_at);
    icon(
        &mut s,
        handle,
        cell(1, 0),
        slab & !8,
        (long, "R1"),
        &mut text_at,
    );
    // 24 OS units down: room for 8 of the text's 16 pixels.
    icon(
        &mut s,
        handle,
        [540, -200, 780, -176],
        slab,
        ("Text", "R1"),
        &mut text_at,
    );
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let row = 10 + 20;
    let inked = |s: &mut Session, xs: core::ops::Range<u32>, y: u32| {
        xs.into_iter().any(|x| shown.at(s, x, y) == BLACK)
    };
    assert_eq!(
        [shown.at(&mut s, 10, row), shown.at(&mut s, 11, row)],
        [WHITE, WHITE],
        "the border stands where the text runs past it"
    );
    assert!(
        inked(&mut s, 12..16, row),
        "its start shown up to the border"
    );
    assert!(
        !inked(&mut s, 125..128, row),
        "the margin before the right of its room"
    );
    assert!(
        !inked(&mut s, 142..145, row),
        "left-aligned text keeps its margin at the left"
    );
    let top = 88;
    assert_eq!(
        [shown.at(&mut s, 300, top), shown.at(&mut s, 300, top + 1)],
        [WHITE, WHITE],
        "the bevel above the text stands"
    );
    assert!(
        (0..240).all(|x| shown.at(&mut s, x + 270, top - 1) == WHITE),
        "and nothing is drawn above the icon"
    );
}

#[test]
fn text_taller_than_its_room_is_centred_to_the_whole_pixel_below() {
    // 30 OS units down: 13 pixels of room inside the border for 16 of text,
    // a pixel and a half over, put a whole two below, as genuine RISC OS
    // 5.30 puts it, so the T's bar shows on the room's top row.
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    let mut text_at = TEXTS;
    icon(
        &mut s,
        handle,
        [20, -200, 260, -170],
        ON_WHITE,
        ("T", ""),
        &mut text_at,
    );
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let room_top = 86;
    let inked = (11..129)
        .filter(|&x| shown.at(&mut s, x, room_top) == BLACK)
        .count();
    assert_eq!(inked, 6, "the bar, not the stem");
}

/// The tests' sprite area, made empty.
fn sprite_area(s: &mut Session) {
    s.kernel
        .os()
        .write_words(AREA, &[8192, 0, 16, 16])
        .expect("an area");
}

/// Sprite `name` of `mode`, `width` by `height` pixels, made in the tests'
/// area with `image` its image's words.
fn sprite(s: &mut Session, name: &[u8], mode: u32, (width, height): (u32, u32), image: &[u32]) {
    s.kernel
        .os()
        .write_terminated(NAME, name, 0, 13)
        .expect("its name");
    swi(s, SPRITE_OP, &[0x10F, AREA, NAME, 0, width, height, mode]).expect("made");
    let at = swi(s, SPRITE_OP, &[0x118, AREA, NAME]).expect("found").r[2];
    let offset = s.kernel.os().read_word(at + 32).expect("its image");
    s.kernel
        .os()
        .write_words(at + offset, image)
        .expect("its pixels");
}

#[test]
fn a_sprite_lies_against_its_icon_s_box_and_a_shaped_border_is_drawn_over_it() {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    sprite_area(&mut s);
    // Colour number &30 throughout, 884400.
    sprite(&mut s, b"box", 28, (20, 12), &[0x3030_3030; 60]);
    let sprite = 0x00_4488;
    let handle = window(&mut s, 7, AREA);
    let mut text_at = TEXTS;
    // Unfilled, so the work area shows round them.
    let rows: [(u32, &str, &str); 6] = [
        (0x0000_0012, "box", ""),
        (0x0000_0212, "box", ""),
        (0x0000_0002, "box", ""),
        (0x0000_010B, "Text", "Sbox"),
        (0x0000_0117, "", "Sbox;R1"),
        (0x0000_0113, "", "Sbox"),
    ];
    for (n, &(flags, text, validation)) in (0..).zip(&rows) {
        icon(
            &mut s,
            handle,
            cell(0, n),
            flags,
            (text, validation),
            &mut text_at,
        );
    }
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let (x0, top) = (10, 10);
    let at = |s: &mut Session, row: u32, x: u32, y: u32| shown.at(s, x0 + x, top + 50 * row + y);
    assert_eq!(
        [at(&mut s, 0, 0, 14), at(&mut s, 0, 0, 13)],
        [sprite, BLACK],
        "centred down, against the box's left"
    );
    assert_eq!(
        [at(&mut s, 1, 119, 14), at(&mut s, 1, 99, 14)],
        [sprite, BLACK],
        "right-aligned: against its right"
    );
    assert_eq!(
        [at(&mut s, 2, 0, 39), at(&mut s, 2, 0, 27)],
        [sprite, BLACK],
        "neither centred: at its bottom left"
    );
    assert_eq!(
        [at(&mut s, 3, 50, 0), at(&mut s, 3, 50, 12)],
        [sprite, BLACK],
        "beside text: at its top"
    );
    assert_eq!(
        [
            at(&mut s, 4, 0, 20),
            at(&mut s, 4, 1, 20),
            at(&mut s, 4, 2, 20)
        ],
        [WHITE, WHITE, sprite],
        "an R1 border drawn over it"
    );
    assert_eq!(
        at(&mut s, 5, 0, 20),
        sprite,
        "with no border, the sprite there"
    );
}

/// An indirected sprite icon says whether it names its sprite or points at
/// it; how long it says the name is counts for nothing, and programs were
/// written that say it wrongly and were never seen to.
#[test]
fn an_indirected_sprite_s_name_is_read_to_its_end_whatever_length_the_icon_gives() {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    sprite_area(&mut s);
    sprite(&mut s, b"abcdefghijkl", 28, (20, 12), &[0x3030_3030; 60]);
    let at = swi(&mut s, SPRITE_OP, &[0x118, AREA, NAME])
        .expect("found")
        .r[2];
    let handle = window(&mut s, 7, AREA);
    let cases = [
        ("abcdefghijkl", 12, true),
        ("abcdefghijkl", 13, true),
        ("abcdefghijkl", 1, true),
        ("abcdefghijkl", u32::MAX, true),
        ("abcdefghijklmnop", 16, true),
        ("abcdefghijk", 12, false),
    ];
    for (n, &(name, length, _)) in (0..).zip(&cases) {
        let name_at = TEXTS + 32 * n;
        s.kernel
            .os()
            .write_terminated(name_at, name.as_bytes(), 13, 32)
            .expect("its name");
        sprite_icon(&mut s, handle, n.cast_signed(), [name_at, AREA, length]);
    }
    let pointed = i32::try_from(cases.len()).expect("few");
    sprite_icon(&mut s, handle, pointed, [at, AREA, 0]);
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let mut sprite_at = |row: u32| shown.at(&mut s, 10 + 60, 10 + 50 * row + 20) == 0x00_4488;
    for (row, &(name, length, drawn)) in (0..).zip(&cases) {
        assert_eq!(sprite_at(row), drawn, "{name} said to be {length} long");
    }
    assert!(sprite_at(pointed.cast_unsigned()), "pointed at");
}

/// The tests' area's one sprite given a palette of `entries` colours, each
/// [`entry`]'s, its image moved up for it.
fn give_palette(s: &mut Session, entries: u32) {
    let at = swi(s, SPRITE_OP, &[0x118, AREA, NAME]).expect("found").r[2];
    let mut os = s.kernel.os();
    let mut header = [0; 10];
    os.read_words(at, &mut header).expect("its header");
    let (image, grown) = (at + header[8], 8 * entries);
    let pixels = os
        .read_vec(image, (header[0] - header[8]) as usize)
        .expect("its image");
    os.write_bytes(image + grown, &pixels).expect("moved");
    let palette: Vec<u32> = (0..entries).flat_map(|n| [entry(n) << 8 | 16; 2]).collect();
    os.write_words(at + 44, &palette).expect("its palette");
    for part in [0, 8, 9] {
        header[part] += grown;
    }
    os.write_words(at, &header).expect("its header");
    let used = os.read_word(AREA + 12).expect("the area's");
    os.write_word(AREA + 12, used + grown).expect("its end");
}

/// Entry `n` of the palette [`give_palette`] gives, `&BBGGRR`.
const fn entry(n: u32) -> u32 {
    ((n * 37 + 11) & 0xFF) | ((n * 91 + 60) & 0xFF) << 8 | ((n * 53 + 99) & 0xFF) << 16
}

/// Wimp colour `number` as a desktop of sixteen colours shows it, `&BBGGRR`.
fn of_16(number: u8) -> u32 {
    let [red, green, blue] = WIMP[usize::from(number)];
    u32::from_le_bytes([red, green, blue, 0])
}

/// The colour and tint `OS_ReadPoint` gave of a pixel on a desktop of 256
/// colours, as it shows, `&BBGGRR`.
fn of_256((colour, tint): (u32, u32)) -> u32 {
    let [red, green, blue] = default_256(internal(colour, tint << 6));
    u32::from_le_bytes([red, green, blue, 0])
}

/// The first four pixels an icon shows of `made`, a sprite put in the tests'
/// area, on a desktop at `depth`.
fn first_four(depth: Depth, made: impl FnOnce(&mut Session)) -> [u32; 4] {
    let mut s = wimp_session();
    s.kernel.os().set_desktop_depth(depth).expect("its depth");
    let _ = initialise(&mut s, "Icons", Some(&[]));
    sprite_area(&mut s);
    made(&mut s);
    let at = swi(&mut s, SPRITE_OP, &[0x118, AREA, NAME])
        .expect("found")
        .r[2];
    let handle = window(&mut s, 7, AREA);
    sprite_icon(&mut s, handle, 0, [at, AREA, 0]);
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let left = 10 + (120 - 16) / 2;
    [0, 1, 2, 3].map(|x| shown.at(&mut s, left + x, 10 + 20))
}

/// A sprite's mode and its image's row, the entries of its palette, and what
/// its first four pixels show on a desktop of all colours, of sixteen and of
/// 256.
type Case<'a> = (u32, &'a [u32], u32, [u32; 4], [u8; 4], [(u32, u32); 4]);

/// As genuine RISC OS 5.30 drew them on a desktop of each depth. On a 32bpp
/// one a palette giving every pixel value its colour is shown in exactly
/// those, and any other in the nearest of the 256; on a lesser one every
/// sprite is in the nearest the desktop has.
#[test]
fn a_sprite_is_shown_in_the_colours_genuine_risc_os_gives_it_at_every_depth() {
    let columns: Vec<u8> = (0..16).map(|n| n * 17).collect();
    let by_17s: Vec<u32> = columns
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| u32::from_le_bytes(bytes))
        .collect();
    let by_ones = [0x7654_3210, 0xFEDC_BA98];
    let exact = [0, 1, 2, 3].map(entry);
    let wimp = |numbers: [u8; 4]| numbers.map(of_16);
    let cases: [Case<'_>; 7] = [
        (
            26,
            &[0xE4E4_E4E4],
            4,
            exact,
            [8, 4, 15, 5],
            [(0x14, 0), (0x28, 1), (0x3D, 2), (0x06, 0)],
        ),
        (
            27,
            &by_ones,
            16,
            exact,
            [8, 4, 15, 5],
            [(0x14, 0), (0x28, 1), (0x3D, 2), (0x06, 0)],
        ),
        (
            28,
            &by_17s,
            256,
            [0, 17, 34, 51].map(entry),
            [8, 4, 4, 4],
            [(0x14, 0), (0x36, 0), (0x17, 2), (0x35, 2)],
        ),
        (
            28,
            &by_17s,
            64,
            [0x88_4400, 0x22_22AA, 0x44_8844, 0x33_33FF],
            [8, 11, 4, 11],
            [(0x24, 0), (0x02, 2), (0x19, 0), (0x03, 3)],
        ),
        (
            26,
            &[0xE4E4_E4E4],
            0,
            wimp([0, 2, 5, 7]),
            [0, 2, 5, 7],
            [(0x3F, 3), (0x2A, 3), (0x15, 1), (0x00, 0)],
        ),
        (
            27,
            &by_ones,
            0,
            wimp([0, 1, 2, 3]),
            [0, 1, 2, 3],
            [(0x3F, 3), (0x3F, 1), (0x2A, 3), (0x2A, 1)],
        ),
        (
            28,
            &by_17s,
            0,
            [(0x00, 0), (0x02, 1), (0x04, 2), (0x06, 3)].map(of_256),
            [7, 11, 5, 4],
            [(0x00, 0), (0x02, 1), (0x04, 2), (0x06, 3)],
        ),
    ];
    for (mode, row, entries, deep, sixteen, most) in cases {
        for (depth, drawn) in [
            (Depth::Bits32, deep),
            (Depth::Bits4, wimp(sixteen)),
            (Depth::Bits8, most.map(of_256)),
        ] {
            let shown = first_four(depth, |s| {
                sprite(s, b"own", mode, (16, 8), &row.repeat(8));
                if entries != 0 {
                    give_palette(s, entries);
                }
            });
            assert_eq!(
                shown, drawn,
                "mode {mode}, a palette of {entries}, {depth:?}"
            );
        }
    }
}

/// A sprite of 32 bits a pixel, as genuine RISC OS 5.30 drew it.
#[test]
fn a_deep_sprite_is_shown_in_the_nearest_a_lesser_desktop_has() {
    /// A mode of 32 bits a pixel at the standard resolution.
    const DEEP: u32 = 6 << 27 | 90 << 14 | 90 << 1 | 1;
    let row: Vec<u32> = (0..16).map(entry).collect();
    for (depth, drawn) in [
        (Depth::Bits32, [0, 1, 2, 3].map(entry)),
        (Depth::Bits4, [8, 4, 15, 5].map(of_16)),
        (
            Depth::Bits8,
            [(0x14, 0), (0x29, 0), (0x3D, 2), (0x06, 0)].map(of_256),
        ),
    ] {
        let shown = first_four(depth, |s| {
            sprite(s, b"own", DEEP, (16, 8), &row.repeat(8));
        });
        assert_eq!(shown, drawn, "{depth:?}");
    }
}

/// An indirected icon of the sprite `data` gives alone, centred both ways, in
/// row `row` of window `handle`.
fn sprite_icon(s: &mut Session, handle: u32, row: i32, data: [u32; 3]) {
    let mut block = vec![handle];
    block.extend(cell(0, row).map(i32::cast_unsigned));
    block.push(0x0000_011A);
    block.extend(data);
    s.kernel.os().write_words(ICON, &block).expect("the icon");
    swi(s, wimp::CREATE_ICON, &[0, ICON]).expect("made");
}

#[test]
fn a_colour_1_work_area_is_tiled_with_tile_1_from_its_origin() {
    // One 8 by 4 sprite of mode 28, pixel (x, y) colour number (x + 8y) * 7 + 3.
    let mut file = Vec::new();
    for word in [1u32, 16, 16 + 76, 76] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend_from_slice(b"tile_1\0\0\0\0\0\0");
    for word in [1u32, 3, 0, 31, 44, 44, 28] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend((0..32u8).map(|n| n * 7 + 3));
    let tree = Tree::new().dir("/disc").file("/disc/Tile,ff9", &file);
    let mut s = session_of(&MODULES, Some(&tree));
    let _ = initialise(&mut s, "Icons", Some(&[]));
    command(&mut s.kernel.os(), "IconSprites HostFS:$.Tile").expect("merged");
    let handle = window(&mut s, 1, 1);
    let extent = [0, (-1000i32).cast_unsigned(), 1100, 0];
    s.kernel
        .os()
        .write_words(BLOCK, &extent)
        .expect("an extent");
    swi(&mut s, wimp::SET_EXTENT, &[handle, BLOCK]).expect("set");
    open(&mut s, handle, (14, -10));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    // Colour number v in the 256-colour palette, &BBGGRR.
    let colour = |v: u32| {
        let t = v & 3;
        let gun = |high: u32, low: u32| ((v >> high & 1) << 3 | (v >> low & 1) << 2 | t) * 17;
        gun(7, 3) << 16 | gun(6, 5) << 8 | gun(4, 2)
    };
    // Scrolled 7 pixels in and 5 down: the work area's origin 7 left of the
    // visible area and 5 above it.
    for (x, y) in [(0, 0), (1, 0), (0, 3), (13, 9), (539, 399)] {
        let (tx, ty) = ((x + 7) % 8, (y + 5) % 4);
        assert_eq!(
            shown.at(&mut s, x, y),
            colour((tx + 8 * ty) * 7 + 3),
            "pixel ({x}, {y}): the tile's ({tx}, {ty})"
        );
    }
}

/// Colour `rgb`, `&RRGGBB` as the probes recorded it, as a surface's pixel,
/// `&BBGGRR`.
const fn bgr(rgb: u32) -> u32 {
    (rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16 & 0xFF)
}

/// The modes of a 32bpp and a 16bpp sprite of 90 dots an inch each way.
const DEEP: u32 = 0x3016_80B5;
const SIXTEEN_BITS: u32 = 0x2816_80B5;
/// A sprite-only icon centred both ways and filled, black on white.
const SPRITE_ICON: u32 = 0x0700_003A;
/// A text and sprite icon, indirected, centred both ways and filled.
const TEXT_AND_SPRITE: u32 = 0x0700_013B;

/// The sixteen pixels across row `y` of a 16 by 16 sprite centred in icon
/// `c, r` of the probes' grid.
fn sprite_row(shown: &Shown, s: &mut Session, (c, r): (u32, u32), y: u32) -> Vec<u32> {
    let (x0, top) = (10 + 130 * c + 52, 10 + 50 * r + 12);
    (0..16).map(|x| shown.at(s, x0 + x, top + y)).collect()
}

/// A session showing sprites in the tests' area, made by `make`, in a window
/// of white work area holding `icons` at the probes' grid places.
fn sprites_drawn(
    make: impl FnOnce(&mut Session),
    icons: &[((i32, i32), u32, &str, &str)],
) -> (Session, Shown) {
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    sprite_area(&mut s);
    make(&mut s);
    let handle = window(&mut s, 0, AREA);
    let mut text_at = TEXTS;
    for &((c, r), flags, text, validation) in icons {
        icon(
            &mut s,
            handle,
            cell(c, r),
            flags,
            (text, validation),
            &mut text_at,
        );
    }
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    (s, shown)
}

#[test]
fn a_selected_or_shaded_deep_sprite_is_highlighted_as_genuine_risc_os_shows_it() {
    // Four colours, four columns each, and what probe 142 saw each shown as
    // selected, shaded, and both, &RRGGBB.
    const SEEN: [[u32; 4]; 4] = [
        [0x00_0000, 0xBF_BFBF, 0xB0_B0B0, 0xEA_EAEA],
        [0xFF_FFFF, 0x00_0000, 0xFE_FEFE, 0xB0_B0B0],
        [0xFF_0000, 0x7F_0000, 0xC7_C7C7, 0xBB_BBBB],
        [0x00_FF00, 0x00_7F00, 0xDE_DEDE, 0xC7_C7C7],
    ];
    let image: Vec<u32> = (0..256).map(|n| bgr(SEEN[n % 16 / 4][0])).collect();
    let states = [0, SELECTED, SHADED, SELECTED | SHADED];
    let icons: Vec<_> = (0..)
        .zip(states)
        .map(|(n, state)| ((n, 0), SPRITE_ICON | state, "deep", ""))
        .collect();
    let (mut s, shown) = sprites_drawn(|s| sprite(s, b"deep", DEEP, (16, 16), &image), &icons);
    for state in 0..4u32 {
        let seen: Vec<u32> = (0..16).map(|x| bgr(SEEN[x / 4][state as usize])).collect();
        assert_eq!(
            sprite_row(&shown, &mut s, (state, 0), 8),
            seen,
            "state {state}"
        );
    }
}

#[test]
fn a_deep_sprite_s_colours_are_cut_to_four_bits_a_channel_before_they_are_highlighted() {
    // 16bpp pixels and what probe 143 saw each shown as selected, &RRGGBB.
    const SEEN: [(u32, u32); 7] = [
        (0x14A5, 0xA6_A6A6),
        (0x0008, 0xDD_0101),
        (0x00C0, 0x02_E502),
        (0x1000, 0x03_03ED),
        (0x4BA4, 0x11_764C),
        (0x05D5, 0xAA_7700),
        (0x2E4B, 0x44_7A44),
    ];
    let mut row = [0u32; 16];
    for (pixel, &(value, _)) in row.iter_mut().zip(&SEEN) {
        *pixel = value;
    }
    let words: Vec<u32> = row.chunks(2).map(|pair| pair[0] | pair[1] << 16).collect();
    let image: Vec<u32> = words.iter().copied().cycle().take(128).collect();
    let (mut s, shown) = sprites_drawn(
        |s| sprite(s, b"d16", SIXTEEN_BITS, (16, 16), &image),
        &[((0, 0), SPRITE_ICON | SELECTED, "d16", "")],
    );
    let drawn = sprite_row(&shown, &mut s, (0, 0), 8);
    let seen: Vec<u32> = SEEN.iter().map(|&(_, shown)| bgr(shown)).collect();
    assert_eq!(drawn[..SEEN.len()], seen);
}

#[test]
fn a_highlighted_256_colour_sprite_takes_colourtrans_s_nearest_colours() {
    // Colour numbers of a sprite of no palette, and what probe 139 saw each
    // shown as selected and shaded, &RRGGBB.
    const SEEN: [(u32, u32, u32); 9] = [
        (0, 0xBB_BBBB, 0xAA_AAAA),
        (4, 0xCC_0000, 0xBB_BBBB),
        (17, 0x99_1111, 0xBB_BBBB),
        (21, 0x88_0000, 0xCC_CCCC),
        (46, 0x77_7777, 0xCC_CCCC),
        (87, 0x55_5511, 0xEE_EEEE),
        (133, 0x55_1199, 0xBB_BBBB),
        (200, 0x11_5599, 0xCC_CCCC),
        (255, 0x00_0000, 0xFF_FFFF),
    ];
    let image: Vec<u32> = (0..64u32)
        .map(|n| u32::from_le_bytes([0, 1, 2, 3].map(|b| u8::try_from(4 * n + b).expect("a byte"))))
        .collect();
    let (mut s, shown) = sprites_drawn(
        |s| sprite(s, b"e8", 28, (16, 16), &image),
        &[
            ((0, 0), SPRITE_ICON | SELECTED, "e8", ""),
            ((1, 0), SPRITE_ICON | SHADED, "e8", ""),
        ],
    );
    for (number, selected, shaded) in SEEN {
        let at = |s: &mut Session, c: u32| {
            shown.at(s, 10 + 130 * c + 52 + number % 16, 22 + number / 16)
        };
        assert_eq!(at(&mut s, 0), bgr(selected), "colour {number} selected");
        assert_eq!(at(&mut s, 1), bgr(shaded), "colour {number} shaded");
    }
}

#[test]
fn a_highlighted_sprite_of_no_palette_starts_from_the_wimp_s_colours() {
    // A 4bpp sprite of pixels 0 to 15 across, and what probe 139 saw each
    // shown as selected, &RRGGBB.
    const SEEN: [u32; 16] = [
        0x00_0000, 0x11_1111, 0x33_3333, 0x44_4444, 0x66_6666, 0x77_7777, 0x99_9999, 0xBB_BBBB,
        0x00_44CC, 0x88_8800, 0x11_9911, 0x88_0000, 0x22_2222, 0x88_CC00, 0x99_5511, 0x11_5599,
    ];
    let image: Vec<u32> = [0x7654_3210, 0xFEDC_BA98]
        .into_iter()
        .cycle()
        .take(32)
        .collect();
    let (mut s, shown) = sprites_drawn(
        |s| sprite(s, b"f4", 27, (16, 16), &image),
        &[((0, 0), SPRITE_ICON | SELECTED, "f4", "")],
    );
    let seen: Vec<u32> = SEEN.iter().map(|&rgb| bgr(rgb)).collect();
    assert_eq!(sprite_row(&shown, &mut s, (0, 0), 8), seen);
}

#[test]
fn a_pressed_sprite_stands_for_the_selection_its_colours_unexchanged_and_unhighlighted() {
    // As probes 143 and 144 saw: the pressed sprite plain on the icon's own
    // fill, shaded where the icon is; one name alone selected as any sprite.
    let press = 0x2E_66A7;
    let (mut s, shown) = sprites_drawn(
        |s| {
            sprite(s, b"plain", DEEP, (16, 16), &[bgr(0x99_6633); 256]);
            sprite(s, b"press", DEEP, (16, 16), &[bgr(press); 256]);
        },
        &[
            ((0, 0), TEXT_AND_SPRITE | SELECTED, "", "Splain,press"),
            (
                (1, 0),
                TEXT_AND_SPRITE | SELECTED | SHADED,
                "",
                "Splain,press",
            ),
            ((2, 0), TEXT_AND_SPRITE | SELECTED, "", "Spress"),
            ((3, 0), TEXT_AND_SPRITE | SELECTED, "", "Splain,nosuch"),
        ],
    );
    let at = |s: &mut Session, c: u32, x: u32, y: u32| shown.at(s, 10 + 130 * c + x, 10 + y);
    assert_eq!(
        [at(&mut s, 0, 60, 20), at(&mut s, 0, 3, 3)],
        [bgr(press), WHITE],
        "pressed"
    );
    assert_eq!(
        [at(&mut s, 1, 60, 20), at(&mut s, 1, 3, 3)],
        [bgr(0xCB_CBCB), WHITE],
        "pressed and shaded"
    );
    assert_eq!(
        [at(&mut s, 2, 60, 20), at(&mut s, 2, 3, 3)],
        [bgr(0x1E_5995), BLACK],
        "one name alone"
    );
    assert_eq!(
        [at(&mut s, 3, 60, 20), at(&mut s, 3, 3, 3)],
        [WHITE, WHITE],
        "a pressed sprite missing"
    );
}

#[test]
fn an_unfilled_selected_icon_is_its_unselected_self_inverted_through_its_background() {
    // Probe 147: every pixel of the box exclusive-ored with the inverse of
    // the icon's background, here colour 11's, the tile beneath it too.
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 1, 1);
    let mut text_at = TEXTS;
    icon(
        &mut s,
        handle,
        cell(0, 0),
        0xB200_011D,
        ("MMMM", ""),
        &mut text_at,
    );
    open(&mut s, handle, (0, 0));
    let _ = drained_with(&mut s, 0);
    let shown = Shown::of(&mut s, (540, 400));
    let box_pixels = |s: &mut Session| {
        let mut pixels = Vec::new();
        for y in 10..50 {
            for x in 10..130 {
                pixels.push(shown.at(s, x, y));
            }
        }
        pixels
    };
    let before = box_pixels(&mut s);
    assert!(before.contains(&GREY_2), "its text and border in colour 2");
    s.kernel
        .os()
        .write_words(BLOCK, &[handle, 0, SELECTED, 0])
        .expect("the change");
    swi(&mut s, wimp::SET_ICON_STATE, &[0, BLOCK]).expect("selected");
    let _ = drained_with(&mut s, 0);
    let inverse = bgr(0x22_FFFF);
    let inverted: Vec<u32> = before.iter().map(|&pixel| pixel ^ inverse).collect();
    assert_eq!(box_pixels(&mut s), inverted);
}

#[test]
fn selected_text_beside_a_sprite_stands_on_a_box_of_its_foreground() {
    // Probe 146: the box is the text's character cells, the text on it in
    // the icon's background colour; the sprite highlighted beside it.
    let (mut s, shown) = sprites_drawn(
        |s| sprite(s, b"box", DEEP, (16, 16), &[bgr(0x33_1111); 256]),
        &[((0, 0), 0x0720_0113, "Abc", "Sbox")],
    );
    let at = |s: &mut Session, x: u32, y: u32| shown.at(s, 10 + x, 10 + y);
    assert_eq!(
        [at(&mut s, 19, 12), at(&mut s, 42, 27)],
        [BLACK, BLACK],
        "the box's corners"
    );
    assert_eq!(
        [
            at(&mut s, 18, 20),
            at(&mut s, 43, 20),
            at(&mut s, 30, 11),
            at(&mut s, 30, 28)
        ],
        [WHITE; 4],
        "nothing beyond it"
    );
    let text = (19..43).flat_map(|x| (12..28).map(move |y| (x, y)));
    assert!(
        text.into_iter().any(|(x, y)| at(&mut s, x, y) == WHITE),
        "white text on it"
    );
    assert_eq!(at(&mut s, 5, 20), bgr(0xCC_4545), "the sprite selected");
}

#[test]
fn shading_greys_a_plain_icon_but_never_into_its_work_area_s_colour_nor_its_fill_out_of_it() {
    // Probes 148 and 149: each icon's border, in its text's colour, and its
    // fill, &RRGGBB, on work area colours 1 and 3.
    let on_1 = [
        (0x0240_011D, 0xBB_BBBB, None),
        (0x0140_011D, 0xEE_EEEE, None),
        (0x1740_013D, 0x80_8080, Some(0xDD_DDDD)),
        (0xB740_013D, 0x80_8080, Some(0xA1_A1A1)),
        (0xB360_013D, 0xA1_A1A1, Some(0xCC_CCCC)),
        (0xB160_011D, 0xA1_A1A1, Some(0xDD_DDDD)),
    ];
    let on_3 = [
        (0x0640_011D, 0x33_3333, None),
        (0x0240_011D, 0xDD_DDDD, None),
        (0x3740_013D, 0x80_8080, Some(0x99_9999)),
        (0x1740_013D, 0x80_8080, Some(0xEE_EEEE)),
    ];
    for (background, icons) in [(1, &on_1[..]), (3, &on_3[..])] {
        let placed: Vec<_> = (0..)
            .zip(icons)
            .map(|(n, &(flags, ..))| ((n % 4, n / 4), flags, "MMMM", ""))
            .collect();
        let (mut s, shown) = drawn(background, &placed);
        for (n, &(flags, border, fill)) in (0u32..).zip(icons) {
            let (x0, top) = (10 + 130 * (n % 4), 10 + 50 * (n / 4));
            assert_eq!(
                shown.at(&mut s, x0, top + 20),
                bgr(border),
                "{flags:08X} on {background}: border"
            );
            if let Some(fill) = fill {
                assert_eq!(
                    shown.at(&mut s, x0 + 5, top + 5),
                    bgr(fill),
                    "{flags:08X} on {background}: fill"
                );
            }
        }
    }
}

#[test]
fn the_caret_is_kept_within_its_icon_s_border() {
    // As probe 144 saw genuine RISC OS 5.30 report it in the system font.
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    let mut text_at = TEXTS;
    let writable = 0x0700_F131;
    let icons = [
        (
            [20, -300, 260, -260],
            writable | 4,
            "R7",
            [52, -290, 0x0100_0014],
        ),
        (
            [280, -300, 520, -260],
            writable,
            "",
            [302, -298, 0x0100_0026],
        ),
        (
            [540, -400, 780, -320],
            writable | 4,
            "R7",
            [572, -378, 0x0100_0028],
        ),
        (
            [800, -390, 1040, -366],
            writable | 4,
            "R7",
            [832, -380, 0x0100_0004],
        ),
    ];
    for &(bbox, flags, validation, _) in &icons {
        icon(
            &mut s,
            handle,
            bbox,
            flags,
            ("Mmm", validation),
            &mut text_at,
        );
    }
    open(&mut s, handle, (0, 0));
    for (n, &(.., seen)) in (0u32..).zip(&icons) {
        assert_eq!(caret(&mut s, handle, n, 1), seen, "icon {n}");
    }
}

#[test]
fn the_caret_is_exclusive_ored_with_its_colour_s_inverse() {
    // Probe 151: red by default; a Wimp colour where bit 26 names one, or
    // that number as a pixel's value with bit 27 too; white is invisible.
    let mut s = wimp_session();
    let _ = initialise(&mut s, "Icons", Some(&[]));
    let handle = window(&mut s, 0, 1);
    open(&mut s, handle, (0, 0));
    for (height, ink) in [
        (0x28, 0x22_FFFF),
        (0x28 | 1 << 26 | 8 << 16, 0xFF_BB66),
        (0x28 | 3 << 26 | 0xC0 << 16, 0xC0_0000),
        (0x28 | 1 << 26 | 7 << 16, 0xFF_FFFF),
        (0x28 | 1 << 24, 0x22_FFFF),
        (0x28 | 1 << 26, 0),
    ] {
        let place = [
            handle,
            u32::MAX,
            40,
            (-60i32).cast_unsigned(),
            height,
            u32::MAX,
        ];
        swi(&mut s, wimp::SET_CARET_POSITION, &place).expect("set");
        let mut os = s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        let mut shown = None;
        (desktop.windows)(&mut os, &mut |view| {
            if view.handle == handle {
                shown = view.caret;
            }
        });
        let caret = shown.expect("the caret shown");
        assert_eq!(caret.ink, ink, "{height:#010X}");
        assert_eq!(caret.at[2], 40, "{height:#010X}: its height alone");
    }
}

/// Each run of rows holding black two pixels inside box `bbox`'s edges, of
/// work-area OS units, and the first and last columns black in it, in the
/// window's pixels.
fn black_lines(shown: &Shown, s: &mut Session, bbox: [i32; 4]) -> Vec<[u32; 4]> {
    let [x0, y0, x1, y1] = bbox.map(|edge| edge.unsigned_abs() / 2);
    let (left, right, top, bottom) = (x0 + 2, x1 - 2, y1 + 2, y0 - 2);
    let mut runs: Vec<[u32; 4]> = Vec::new();
    for y in top..bottom {
        let black: Vec<u32> = (left..right)
            .filter(|&x| shown.at(s, x, y) == BLACK)
            .collect();
        let (Some(&first), Some(&last)) = (black.first(), black.last()) else {
            continue;
        };
        match runs.last_mut() {
            Some(run) if run[1] + 1 == y => {
                run[1] = y;
                run[2] = run[2].min(first);
                run[3] = run[3].max(last);
            }
            _ => runs.push([y, y, first, last]),
        }
    }
    runs
}

/// A formatted icon's box, flags, text and validation, and each of its
/// lines as genuine RISC OS drew it: its first and last row, and its first
/// column.
type Formatted<'a> = ([i32; 4], u32, &'a str, &'a str, [[u32; 3]; 3]);

#[test]
fn formatted_text_is_broken_and_set_as_genuine_risc_os_sets_it() {
    const WORDS: &str = "one two three four five six seven eight";
    // Probe 155, in the system font: each icon's runs of rows holding black
    // and the first column black in each, whatever its flags centre. A
    // line's last column is its last glyph's, and TAIRiX draws its own.
    let icons: [Formatted<'_>; 6] = [
        (
            [20, -360, 260, -120],
            0x0700_013D,
            WORDS,
            "L40",
            [[92, 105, 19], [112, 125, 19], [132, 147, 27]],
        ),
        (
            [280, -360, 520, -120],
            0x0700_013D,
            WORDS,
            "L",
            [[92, 105, 149], [112, 125, 149], [132, 147, 157]],
        ),
        (
            [800, -360, 1040, -120],
            0x0700_013D,
            WORDS,
            "L60",
            [[82, 95, 409], [112, 125, 409], [142, 157, 417]],
        ),
        (
            [20, -620, 260, -380],
            0x0700_0125,
            WORDS,
            "L40",
            [[222, 235, 19], [242, 255, 19], [262, 277, 27]],
        ),
        (
            [280, -620, 520, -380],
            0x0700_0325,
            WORDS,
            "L40",
            [[222, 235, 149], [242, 255, 149], [262, 277, 157]],
        ),
        (
            [540, -620, 780, -380],
            0x0700_013D,
            "abcdefghijklmnopqrstuvwxyz end",
            "L40",
            [[222, 237, 275], [242, 257, 283], [262, 275, 319]],
        ),
    ];
    let placed: Vec<_> = icons
        .iter()
        .map(|&(bbox, flags, text, validation, _)| (bbox, flags, text, validation))
        .collect();
    let (mut s, shown) = drawn_at(0, &placed);
    for (bbox, flags, _, validation, lines) in icons {
        let set: Vec<[u32; 3]> = black_lines(&shown, &mut s, bbox)
            .into_iter()
            .map(|[top, bottom, left, _]| [top, bottom, left])
            .collect();
        assert_eq!(set, lines, "{validation} {flags:#X}");
    }
}

#[test]
fn a_formatted_line_takes_the_icon_s_width_less_sixteen_os_units() {
    // Probe 156: twenty x's broken at fourteen in an icon 254 across, at
    // fifteen in one 256 across.
    let xs = "xxxxxxxxxxxxxxxxxxxx";
    let icons = [
        ([20, -100, 274, -10], [[14, 23, 18, 127], [34, 43, 50, 95]]),
        ([20, -198, 276, -108], [[63, 72, 15, 132], [83, 92, 55, 92]]),
    ];
    let placed: Vec<_> = icons
        .iter()
        .map(|&(bbox, _)| (bbox, 0x0700_013D, xs, "L40"))
        .collect();
    let (mut s, shown) = drawn_at(0, &placed);
    for (bbox, lines) in icons {
        assert_eq!(black_lines(&shown, &mut s, bbox), lines, "{bbox:?}");
    }
}
