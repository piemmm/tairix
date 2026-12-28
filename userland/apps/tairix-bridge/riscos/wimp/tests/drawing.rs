//! The Window Manager's drawing calls, held to what genuine RISC OS 5.30 was
//! probed giving on a 32bpp desktop: `Wimp_TextOp`'s widths, split points
//! and cut-short text; `Wimp_SetMode`, which takes only the desktop's mode;
//! the palette and the colours a sprite is plotted in; and
//! `Wimp_SetFontColours`.

mod common;

use common::sprites::{named, pix_trans, with_sprites, AREA, CLEARED, NAME_AT, SCALE_AT, TABLE_AT};
use common::{
    drained_with, font_session, found, initialise, launched, swi, swi_number, wimp_session, BLOCK,
    NULLS_MASKED, SENDS_MOST,
};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::{Depth, DesktopScreen};
use tairix_riscos_kernel::swi::colour_trans::{GENERATE_TABLE, RETURN_COLOUR_NUMBER};
use tairix_riscos_kernel::swi::os::{
    PLOT, READ_MODE_VARIABLE, READ_PALETTE, READ_POINT, SCREEN_MODE, WRITE_C,
};
use tairix_riscos_kernel::swi::{font, wimp};
use tairix_riscos_kernel::Choices;
use tairix_vdu::mode::var::{LOG2_BPP, X_WIND_LIMIT};

const TEXT: u32 = 0xA000;
const BUFFER: u32 = 0xA100;
/// The system font's characters across, in OS units: the desktop's face
/// where no font service serves one.
const CHARACTER: u32 = 16;
const ELLIPSIS: u8 = 0x8C;
/// `Wimp_SetColourMapping`'s word for a part put back as it starts.
const DEFAULT: u32 = u32::MAX;
/// The Wimp's sixteen colours' GCOLs on genuine RISC OS 5.30's 32bpp
/// desktop: what `Wimp_ReadPalette` gives in each low byte and a
/// paletteless sprite of sixteen colours is plotted in.
const WIMP_GCOLS: [u8; 16] = [
    0xFF, 0xFD, 0xAB, 0xA9, 0x57, 0x55, 0x03, 0x00, 0x90, 0x3E, 0x30, 0x0C, 0xBE, 0x24, 0x2F, 0xE2,
];

fn text_op(s: &mut Session, low: &[u32]) -> Result<u32, u32> {
    swi_number(s, wimp::TEXT_OP, low).map(|regs| regs.r[0])
}

fn with_text(s: &mut Session, text: &[u8]) {
    s.kernel
        .os()
        .write_terminated(TEXT, text, 0, 64)
        .expect("the text");
}

#[test]
fn text_op_measures_splits_and_cuts_text_short_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_text(&mut s, b"Hello");
    assert_eq!(
        text_op(&mut s, &[1, TEXT, 0]),
        Ok(5 * CHARACTER),
        "all of it for nought"
    );
    assert_eq!(text_op(&mut s, &[1, TEXT, 3]), Ok(3 * CHARACTER));
    assert_eq!(
        text_op(&mut s, &[1, TEXT, u32::MAX]),
        Ok(5 * CHARACTER),
        "and for -1"
    );
    with_text(&mut s, b"Hello world");
    // Six characters fit in 100 OS units.
    let split = |s: &mut Session, width: u32, at: u8| {
        text_op(s, &[3, TEXT, width, u32::from(at)]).map(|r0| r0 - TEXT)
    };
    assert_eq!(split(&mut s, 100, b' '), Ok(5), "at the space");
    assert_eq!(
        text_op(&mut s, &[3, TEXT, 100, u32::MAX]).map(|r0| r0 - TEXT),
        Ok(6),
        "at the first that does not fit"
    );
    assert_eq!(split(&mut s, 100, b'o'), Ok(4), "the last within what fits");
    assert_eq!(
        split(&mut s, 100, b'w'),
        Ok(6),
        "the first that does not fit may be the one"
    );
    assert_eq!(split(&mut s, 1000, b' '), Ok(11), "all of it fits");
    assert_eq!(split(&mut s, 10, b' '), Ok(0), "none before one: the start");
    assert_eq!(text_op(&mut s, &[4, TEXT, BUFFER, 64, 100]), Ok(7));
    let (cut, _) = s
        .kernel
        .os()
        .read_until(BUFFER, 64, |b| b == 0)
        .expect("read");
    assert_eq!(
        cut,
        [b'H', b'e', b'l', b'l', b'o', ELLIPSIS],
        "an ellipsis where it was cut"
    );
    assert_eq!(
        text_op(&mut s, &[4, TEXT, BUFFER, 0, 100]),
        Ok(13),
        "no buffer: the most it could need"
    );
    assert_eq!(
        text_op(&mut s, &[4, TEXT, BUFFER, 64, 1000]),
        Ok(12),
        "all of it, uncut"
    );
    assert_eq!(text_op(&mut s, &[5, TEXT]), Err(0x297));
}

#[test]
fn set_mode_takes_the_desktop_s_mode_alone_and_tells_every_task_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    assert_eq!(
        swi_number(&mut s, wimp::SET_MODE, &[28]).map(drop),
        Err(0x29C),
        "256 colours"
    );
    let current = swi(&mut s, SCREEN_MODE, &[1]).expect("read").r[1];
    swi(&mut s, wimp::SET_MODE, &[current]).expect("the desktop's own");
    let told: Vec<u32> = drained_with(&mut s, NULLS_MASKED)
        .into_iter()
        .map(|(_, words)| words[4])
        .collect();
    assert_eq!(
        told,
        [9, 0x400CF, 0x400C1],
        "the palette, the font, then the mode"
    );
}

/// A game that takes the screen for a mode of its own and gives it back by
/// asking for the desktop's, each time it is played.
#[test]
fn a_task_in_a_mode_of_its_own_puts_the_desktop_back_by_asking_for_its_mode() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let mode = |s: &mut Session| swi(s, SCREEN_MODE, &[1]).expect("read").r[1];
    // The selector as the game keeps it: its own copy.
    let selector = mode(&mut s);
    let mut words = [0; 10];
    s.kernel
        .os()
        .read_words(selector, &mut words)
        .expect("the selector");
    s.kernel.os().write_words(BUFFER, &words).expect("kept");
    let across = |s: &mut Session| {
        let regs = swi(s, READ_MODE_VARIABLE, &[u32::MAX, X_WIND_LIMIT]).expect("read");
        regs.r[2] + 1
    };
    let desktop = across(&mut s);
    for _ in 0..2 {
        for byte in [22, 13] {
            swi(&mut s, WRITE_C, &[byte]).expect("mode 13");
        }
        assert_eq!((mode(&mut s), across(&mut s)), (13, 320), "its own");
        assert_eq!(
            swi_number(&mut s, wimp::SET_MODE, &[13]).map(drop),
            Err(0x29C),
            "its own is not the desktop's"
        );
        drained_with(&mut s, NULLS_MASKED);
        swi(&mut s, wimp::SET_MODE, &[BUFFER]).expect("the desktop's");
        assert_eq!(across(&mut s), desktop, "shown again");
        let told = drained_with(&mut s, NULLS_MASKED);
        assert_eq!(told.len(), 3, "and told of it");
    }
}

/// The desktop resized while a game holds the screen: the mode the game
/// kept still names the desktop, which it is given at its new size.
#[test]
fn a_desktop_changed_while_a_task_showed_its_own_mode_is_put_back_as_it_now_is() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    let selector = swi(&mut s, SCREEN_MODE, &[1]).expect("read").r[1];
    let mut words = [0; 10];
    s.kernel
        .os()
        .read_words(selector, &mut words)
        .expect("the selector");
    s.kernel.os().write_words(BUFFER, &words).expect("kept");
    for byte in [22, 13] {
        swi(&mut s, WRITE_C, &[byte]).expect("mode 13");
    }
    s.kernel.os().set_desktop_screen(DesktopScreen {
        width: 800,
        height: 600,
        ..DesktopScreen::REFERENCE
    });
    swi(&mut s, wimp::SET_MODE, &[BUFFER]).expect("the desktop it knew");
    let regs = swi(&mut s, READ_MODE_VARIABLE, &[u32::MAX, X_WIND_LIMIT]).expect("read");
    assert_eq!(regs.r[2], 799, "as it is now");
    drained_with(&mut s, NULLS_MASKED);
    assert_eq!(
        swi_number(&mut s, wimp::SET_MODE, &[BUFFER]).map(drop),
        Err(0x29C),
        "gone, once the task has seen the new one"
    );
}

/// The sixteen words `Wimp_ReadPalette` gives for the Wimp's colours.
fn palette(s: &mut Session) -> [u32; 16] {
    swi(s, wimp::READ_PALETTE, &[0, BLOCK]).expect("read");
    let mut words = [0; 16];
    s.kernel.os().read_words(BLOCK, &mut words).expect("read");
    words
}

#[test]
fn the_palette_read_gives_each_colour_its_number_on_the_desktop_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let words = palette(&mut s);
    assert_eq!(words.map(|word| word.to_le_bytes()[0]), WIMP_GCOLS);
    assert_eq!(words[0] & !0xFF, 0xF0F0_F000, "the colour as it was");
}

/// What `Wimp_ReadPalette` gives of a palette set, as genuine RISC OS 5.30 was
/// probed giving it on a desktop of each depth: a Wimp colour's low byte its
/// number of sixteen, the GCOL nearest it of 256, and on a deep one the GCOL
/// it started as.
#[test]
fn a_palette_set_is_read_back_as_genuine_risc_os_gives_it_at_every_depth() {
    let set: Vec<u32> = (0..20u32)
        .map(|n| {
            let gun = |step: u32, first: u32| (n * step + first) & 0xFF;
            gun(37, 11) << 8 | gun(91, 60) << 16 | gun(53, 99) << 24
        })
        .collect();
    let of_256 = [
        0x50, 0xA4, 0xB6, 0x18, 0x29, 0x4C, 0x9D, 0xE1, 0x04, 0x55, 0x67, 0x8A, 0xEC, 0x3D, 0x50,
        0xA4,
    ];
    for (depth, known_by) in [
        (Depth::Bits4, core::array::from_fn(|n| n.to_le_bytes()[0])),
        (Depth::Bits8, of_256),
        (Depth::Bits32, WIMP_GCOLS),
    ] {
        let mut s = wimp_session();
        s.kernel.os().set_desktop_depth(depth).expect("its depth");
        initialise(&mut s, "Probe", Some(&[]));
        s.kernel.os().write_words(BUFFER, &set).expect("given");
        swi(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).expect("set");
        swi(&mut s, wimp::READ_PALETTE, &[0, BLOCK]).expect("read");
        let mut words = [0; 20];
        s.kernel.os().read_words(BLOCK, &mut words).expect("read");
        for (n, (&word, &given)) in words.iter().zip(&set).enumerate() {
            let low = known_by.get(n).copied().unwrap_or(0);
            let kept = given & 0xF0F0_F000 | u32::from(low);
            assert_eq!(word, kept, "{n} at {depth:?}");
        }
    }
}

/// A desktop of sixteen colours has the Wimp's for its palette, in every
/// context that shows one, whichever program sets them.
#[test]
fn a_desktop_of_sixteen_colours_shows_the_wimp_s_whichever_program_sets_them() {
    let mut s = wimp_session();
    s.kernel
        .os()
        .set_desktop_depth(Depth::Bits4)
        .expect("its depth");
    initialise(&mut s, "Old", Some(&[]));
    let shown = |s: &mut Session, colour: u32| {
        swi(s, READ_PALETTE, &[colour, 16]).expect("read").r[2] & !0xFF
    };
    let old = s.kernel.os().context();
    assert_eq!(shown(&mut s, 9), 0x00EE_EE00, "yellow");
    assert_eq!(shown(&mut s, 12), 0xBBEE_EE00, "cream");
    launched(&mut s);
    let mut colours = [0; 20];
    colours[9] = 0x1234_5600;
    s.kernel.os().write_words(BUFFER, &colours).expect("given");
    swi(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).expect("set");
    s.kernel.os().switch_context(old).expect("switched");
    assert_eq!(shown(&mut s, 9), 0x1133_5500, "each gun its top four bits");
    assert_eq!(shown(&mut s, 12), 0);
}

/// As genuine RISC OS 5.30 was probed on a desktop of sixteen colours:
/// ColourTrans matches those `Wimp_SetPalette` gives it at once, where a
/// mapping changes which of them a Wimp colour is drawn in and none of them.
#[test]
fn a_palette_set_is_matched_at_once_and_a_mapping_leaves_the_screen_s() {
    const RED: u32 = 0x0000_F000;
    let mut s = wimp_session();
    s.kernel
        .os()
        .set_desktop_depth(Depth::Bits4)
        .expect("its depth");
    initialise(&mut s, "Probe", Some(&[]));
    // What red is matched to, and what Wimp colour 5 is drawn in.
    let red_and_five = |s: &mut Session| {
        let red = swi(s, RETURN_COLOUR_NUMBER, &[RED]).expect("matched").r[0];
        swi(s, wimp::SET_COLOUR, &[5]).expect("set");
        swi(s, PLOT, &[69, 8, 8]).expect("a point");
        (red, swi(s, READ_POINT, &[8, 8]).expect("read").r[2])
    };
    let start = palette(&mut s);
    let mut with_red = start;
    with_red[5] = RED;
    let given = |s: &mut Session, colours: &[u32; 16]| {
        s.kernel.os().write_words(BUFFER, colours).expect("given");
    };
    assert_eq!(red_and_five(&mut s), (11, 5), "the Wimp's red is nearest");
    for (colours, nearest) in [(&with_red, 5), (&start, 11)] {
        given(&mut s, colours);
        swi(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).expect("set");
        assert_eq!(red_and_five(&mut s), (nearest, 5));
    }
    given(&mut s, &with_red);
    mapped(&mut s, [BUFFER, 0, 0, 0]);
    assert_eq!(red_and_five(&mut s), (11, 11), "drawn in the red there is");
    mapped(&mut s, [DEFAULT; 4]);
    assert_eq!(red_and_five(&mut s), (11, 5));
}

/// `Wimp_SetMode` naming the desktop's pixels at another depth shows its
/// caller the desktop at that depth, and every other program the one it had.
#[test]
fn set_mode_at_another_depth_is_the_caller_s_desktop_alone() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let depth = |s: &mut Session| {
        let regs = swi(s, READ_MODE_VARIABLE, &[u32::MAX, LOG2_BPP]).expect("read");
        regs.r[2]
    };
    let selector = |s: &mut Session, log2_bpp: u32| {
        let DesktopScreen { width, height, .. } = s.kernel.os().desktop_screen();
        let words = [1, width, height, log2_bpp, u32::MAX, u32::MAX];
        s.kernel.os().write_words(BUFFER, &words).expect("written");
        swi_number(s, wimp::SET_MODE, &[BUFFER]).map(drop)
    };
    assert_eq!(depth(&mut s), 5);
    for log2_bpp in [2, 3, 5, 2] {
        assert_eq!(selector(&mut s, log2_bpp), Ok(()));
        assert_eq!(depth(&mut s), log2_bpp);
    }
    for log2_bpp in [0, 1, 4] {
        assert_eq!(
            selector(&mut s, log2_bpp),
            Err(0x29C),
            "no depth of the desktop's"
        );
        assert_eq!(depth(&mut s), 2, "its own kept");
    }
    launched(&mut s);
    assert_eq!(depth(&mut s), 5);
}

#[test]
fn a_palette_set_tells_every_task_and_is_refused_whole_where_it_cannot() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    let greys: Vec<u32> = (0..20).map(|n| (n * 0x0010_1010) << 8).collect();
    s.kernel
        .os()
        .write_words(BUFFER, &greys)
        .expect("the palette");
    swi(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).expect("set");
    let told: Vec<u32> = drained_with(&mut s, NULLS_MASKED)
        .into_iter()
        .map(|(_, words)| words[4])
        .collect();
    assert_eq!(told, [9], "Message_PaletteChange");
    let before = palette(&mut s);
    s.kernel
        .os()
        .write_words(BLOCK, &[24, 0, 0, 0, 0x4A0F0, 0])
        .expect("a message");
    let full = (0..SENDS_MOST)
        .find_map(|_| swi_number(&mut s, wimp::SEND_MESSAGE, &[17, BLOCK, task]).err())
        .expect("a refusal");
    s.kernel
        .os()
        .write_words(BUFFER, &[0; 20])
        .expect("the palette");
    assert_eq!(
        swi_number(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).map(drop),
        Err(full),
        "no room to tell them"
    );
    assert_eq!(palette(&mut s), before, "nothing changed");
    let current = swi(&mut s, SCREEN_MODE, &[1]).expect("read").r[1];
    assert_eq!(
        swi_number(&mut s, wimp::SET_MODE, &[current]).map(drop),
        Err(full)
    );
    let sent = drained_with(&mut s, NULLS_MASKED);
    assert!(
        sent.iter().all(|(_, words)| words[4] == 0x4A0F0),
        "only what was sent"
    );
    swi(&mut s, wimp::SET_PALETTE, &[0, BUFFER]).expect("room again");
}

#[test]
fn a_sprite_s_scale_and_colours_are_read_as_genuine_risc_os_gives_them_on_a_deep_desktop() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_sprites(&mut s);
    let (scale, one) = pix_trans(&mut s, b"one", 2);
    assert_eq!(
        (scale, one),
        ([1, 2, 1, 1], vec![0xFF, 0x00, CLEARED]),
        "Wimp colours 0 and 7"
    );
    assert_eq!(
        pix_trans(&mut s, b"two", 4).1,
        [0xFF, 0xAB, 0x55, 0x00, CLEARED],
        "0, 2, 5 and 7"
    );
    assert_eq!(pix_trans(&mut s, b"four", 16).1[..16], WIMP_GCOLS);
    let (scale, eight) = pix_trans(&mut s, b"eight", 16);
    assert_eq!(scale, [1, 2, 1, 1], "mode 15's pixels twice as tall");
    assert_eq!(
        eight,
        [0, 1, 2, 3, 4, 5, 6, 7, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, CLEARED],
        "each pixel its own, sixteen and no more"
    );
    named(&mut s, b"none");
    assert!(swi(
        &mut s,
        wimp::READ_PIX_TRANS,
        &[0x100, AREA, NAME_AT, 0, 0, 0, SCALE_AT, TABLE_AT]
    )
    .is_err());
}

fn mapped(s: &mut Session, mapping: [u32; 4]) {
    let mut regs = [0; 5];
    regs[1..].copy_from_slice(&mapping);
    swi(s, wimp::SET_COLOUR_MAPPING, &regs).expect("mapped");
}

#[test]
fn set_colour_mapping_sets_the_colours_sprites_are_shown_in_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    with_sprites(&mut s);
    let before = palette(&mut s);
    // Probe 61: a byte for each Wimp colour, at each depth.
    s.kernel
        .os()
        .write_bytes(BUFFER, &[7, 2])
        .expect("the mapping");
    mapped(&mut s, [DEFAULT, BUFFER, 0, 0]);
    assert_eq!(
        pix_trans(&mut s, b"one", 2).1[..2],
        [0x00, 0xAB],
        "Wimp colours 7 and 2"
    );
    s.kernel
        .os()
        .write_bytes(BUFFER, &[7, 5, 2, 0])
        .expect("the mapping");
    mapped(&mut s, [0, 0, BUFFER, 0]);
    assert_eq!(
        pix_trans(&mut s, b"two", 4).1[..4],
        [0x00, 0x55, 0xAB, 0xFF]
    );
    let reversed: Vec<u8> = (0..16).rev().collect();
    s.kernel
        .os()
        .write_bytes(BUFFER, &reversed)
        .expect("the mapping");
    mapped(&mut s, [0, 0, 0, BUFFER]);
    let mut backwards = WIMP_GCOLS;
    backwards.reverse();
    assert_eq!(pix_trans(&mut s, b"four", 16).1[..16], backwards);
    assert_eq!(
        pix_trans(&mut s, b"one", 2).1[..2],
        [0x00, 0xAB],
        "the rest as they were"
    );
    // Probe 59: the palette kept to four bits a channel, its GCOLs as they were.
    let greys: Vec<u32> = (0..16).map(|n| (n * 0x0011_1111) << 8).collect();
    s.kernel
        .os()
        .write_words(BUFFER, &greys)
        .expect("the palette");
    mapped(&mut s, [BUFFER, DEFAULT, DEFAULT, DEFAULT]);
    let after = palette(&mut s);
    assert_eq!(after[1], 0x1010_1000 | (before[1] & 0xFF));
    assert_eq!(
        pix_trans(&mut s, b"four", 16).1[..16],
        [
            0x00, 0x01, 0x02, 0x03, 0x54, 0x55, 0x56, 0x57, 0xA8, 0xA9, 0xAA, 0xAB, 0xFC, 0xFD,
            0xFE, 0xFF
        ],
        "plotted from the colours now"
    );
    assert_eq!(pix_trans(&mut s, b"one", 2).1[..2], [0x00, 0x57]);
    swi(
        &mut s,
        wimp::SET_COLOUR_MAPPING,
        &[
            0, DEFAULT, DEFAULT, DEFAULT, DEFAULT, DEFAULT, DEFAULT, DEFAULT,
        ],
    )
    .expect("all as they start");
    assert_eq!(palette(&mut s), before);
    assert_eq!(pix_trans(&mut s, b"one", 2).1[..2], [0xFF, 0x00]);
}

/// The current font, its colours and their offset, as `Font_CurrentFont`
/// gives them.
fn current(s: &mut Session) -> [u32; 4] {
    let regs = swi(s, font::CURRENT_FONT, &[]).expect("read");
    [regs.r[0], regs.r[1], regs.r[2], regs.r[3]]
}

#[test]
fn set_font_colours_sets_them_through_colourtrans_as_genuine_risc_os_does() {
    let mut s = font_session(None);
    initialise(&mut s, "Probe", Some(&[]));
    let homerton = found(&mut s, b"Homerton.Medium");
    swi(&mut s, font::SET_FONT, &[homerton]).expect("set");
    // Probe 65: on a deep desktop ColourTrans leaves the Font Manager no
    // colour numbers to report.
    let given = swi(&mut s, wimp::SET_FONT_COLOURS, &[0, 1, 7]).expect("set");
    assert_eq!(
        given.r[..4],
        [0, 1, 7, 0],
        "the caller's registers as they were"
    );
    assert_eq!(current(&mut s), [homerton, 0, 0, 14]);
    swi(&mut s, font::SET_FONT_COLOURS, &[0, 1, 7, 14]).expect("set");
    assert_eq!(
        current(&mut s),
        [homerton, 1, 7, 14],
        "the Font Manager's own call"
    );
    let trinity = found(&mut s, b"Trinity.Medium");
    swi(&mut s, wimp::SET_FONT_COLOURS, &[trinity, 1, 7]).expect("set");
    assert_eq!(
        current(&mut s),
        [trinity, 0, 0, 14],
        "R0's font made the current one"
    );
}

#[test]
fn a_sprite_s_colours_are_read_only_where_its_table_is_asked_for() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let limit = swi(&mut s, tairix_riscos_kernel::swi::os::GET_ENV, &[])
        .expect("read")
        .r[1];
    // A 256-colour sprite whose palette lies past the end of the task's
    // memory, its header the last bytes there are.
    let sprite = limit - 44;
    let area = sprite - 16;
    let mut header = vec![0x1000, 1, 16, 0x1000];
    header.extend([44 + 2048]);
    header.extend(named_words(b"high"));
    header.extend([1, 7, 0, 31, 44 + 2048, 44 + 2048, 15]);
    s.kernel.os().write_words(area, &header).expect("the area");
    named(&mut s, b"high");
    let ask = |s: &mut Session, table: u32| {
        swi(
            s,
            wimp::READ_PIX_TRANS,
            &[0x100, area, NAME_AT, 0, 0, 0, SCALE_AT, table],
        )
        .map(drop)
    };
    assert_eq!(ask(&mut s, 0), Ok(()), "its scale alone");
}

/// `name` as a sprite's header holds it: twelve bytes, zero-padded, as
/// words.
fn named_words(name: &[u8]) -> [u32; 3] {
    let mut bytes = [0u8; 12];
    bytes[..name.len()].copy_from_slice(name);
    let word = |n: usize| u32::from_le_bytes([bytes[n], bytes[n + 1], bytes[n + 2], bytes[n + 3]]);
    [word(0), word(4), word(8)]
}

/// A task given sixteen colours by its age that asks how to show a sprite of
/// 256 is given a desktop of as many at its next poll, told as a mode change
/// is; one whose user chose sixteen keeps them.
#[test]
fn a_task_with_more_colours_to_show_is_given_a_desktop_of_as_many() {
    let of_256 = [15, 0, u32::MAX, u32::MAX, 0, 0];
    let mut s = wimp_session();
    s.kernel
        .os()
        .set_desktop_depth(Depth::Bits4)
        .expect("its age's");
    initialise(&mut s, "Paints", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    swi(&mut s, GENERATE_TABLE, &of_256).expect("sized");
    assert_eq!(
        s.kernel.os().desktop_depth(),
        Depth::Bits4,
        "until it polls"
    );
    let told: Vec<u32> = drained_with(&mut s, NULLS_MASKED)
        .into_iter()
        .map(|(reason, words)| if reason == 9 { 9 } else { words[4] })
        .collect();
    assert_eq!(s.kernel.os().desktop_depth(), Depth::Bits8);
    assert_eq!(told, [9, 0x400CF, 0x400C1], "as genuine RISC OS tells them");
    assert_eq!(depth_shown(&mut s), Depth::Bits8.log2_bpp());
    swi(&mut s, GENERATE_TABLE, &of_256).expect("sized");
    assert_eq!(drained_with(&mut s, NULLS_MASKED), [], "it has them now");
    let mut s = wimp_session();
    s.kernel.os().choose(Choices {
        depth: Some(Depth::Bits4),
        ..Choices::NONE
    });
    initialise(&mut s, "Paints", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    swi(&mut s, GENERATE_TABLE, &of_256).expect("sized");
    assert_eq!(drained_with(&mut s, NULLS_MASKED), []);
    assert_eq!(depth_shown(&mut s), Depth::Bits4.log2_bpp(), "the user's");
}

/// `Log2BPP` of the current mode.
fn depth_shown(s: &mut Session) -> u32 {
    swi(s, READ_MODE_VARIABLE, &[u32::MAX, LOG2_BPP])
        .expect("read")
        .r[2]
}
