//! Sprite areas and the sprites in them through `OS_SpriteOp`, held to what
//! genuine RISC OS 5.30 was recorded doing: making, naming, finding, copying
//! and deleting sprites, their pixels and masks, their shape changed, their
//! palettes, verification, and the system area, dynamic area 3; plotting into
//! a sprite output is switched to, the JPEG SWIs' refusals, and sprite files
//! of no sprite refused.

mod common;

use common::{
    call, drivers, error_number, insert_module, select, vdu, with_files, BY_POINTER, USER,
};
use tairix_riscos_filing::session::{Session, SLOT_BYTES};
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::{Fail, Regs};
use tairix_riscos_kernel::swi::chunk::SPRITE_EXTEND;
use tairix_riscos_kernel::swi::os::{
    BYTE, CHANGE_DYNAMIC_AREA, READ_DYNAMIC_AREA, READ_VDU_VARIABLES, SET_COLOUR, SPRITE_OP,
};
use tairix_riscos_kernel::swi::X;
use tairix_vdu::mode::var::{N_COLOUR, X_EIG, Y_EIG};

/// Where a test's user area and the names it gives lie, in the slot.
const AREA: u32 = 0x2_0000;
const AREA_BYTES: u32 = 0x1_0000;
const NAME: u32 = 0x9000;
const OTHER_NAME: u32 = 0x9100;
/// A RISC OS 3.5 mode word: 32-bit pixels at 90 dots to the inch.
const DEEP: u32 = 0x3016_80B5;

/// The screen's first byte, as `OS_ReadVduVariables` 148 gives it.
fn screen_start(session: &mut Session) -> u32 {
    let asked = AREA + 0x7100;
    session.kernel.os().write_word(asked, 148).expect("written");
    session
        .kernel
        .os()
        .write_word(asked + 4, u32::MAX)
        .expect("written");
    swi(
        session,
        READ_VDU_VARIABLES,
        [asked, asked + 8, 0, 0, 0, 0, 0, 0],
    )
    .expect("read");
    session
        .kernel
        .os()
        .read_word(asked + 8)
        .expect("the screen")
}

/// `OS_SpriteOp` with registers R0 to R7: what it leaves, or its error's
/// number.
fn op(session: &mut Session, low: [u32; 8]) -> Result<Regs, u32> {
    swi(session, SPRITE_OP, low)
}

/// Writes `text` with a terminating zero at `at`.
fn put_name(session: &mut Session, at: u32, text: &[u8]) {
    let mut os = session.kernel.os();
    os.write_bytes(at, text).expect("written");
    os.write_byte(at + u32::try_from(text.len()).expect("short"), 0)
        .expect("written");
}

/// A session with an empty user area at [`AREA`].
fn with_area() -> Session {
    let mut session = drivers(b"");
    {
        let mut os = session.kernel.os();
        os.write_word(AREA, AREA_BYTES).expect("written");
        os.write_word(AREA + 8, 16).expect("written");
    }
    op(&mut session, [USER + 9, AREA, 0, 0, 0, 0, 0, 0]).expect("initialised");
    session
}

/// Makes sprite `name`, `width` by `height` in mode `mode`, with a palette
/// where `palette`.
fn make(session: &mut Session, name: &[u8], width: u32, height: u32, mode: u32, palette: bool) {
    put_name(session, NAME, name);
    op(
        session,
        [
            USER + 15,
            AREA,
            NAME,
            u32::from(palette),
            width,
            height,
            mode,
            0,
        ],
    )
    .unwrap_or_else(|e| panic!("made {}: error &{e:X}", String::from_utf8_lossy(name)));
}

/// The address of sprite `name`.
fn address(session: &mut Session, name: &[u8]) -> u32 {
    put_name(session, NAME, name);
    op(session, [USER + 24, AREA, NAME, 0, 0, 0, 0, 0])
        .expect("found")
        .r[2]
}

/// The words of the sprite control block at `at`, its name apart.
fn header(session: &mut Session, at: u32) -> [u32; 8] {
    let mut os = session.kernel.os();
    let word = |os: &mut tairix_riscos_kernel::os::Os<'_>, offset: u32| {
        os.read_word(at + offset).expect("readable")
    };
    [0, 16, 20, 24, 28, 32, 36, 40].map(|offset| word(&mut os, offset))
}

/// The area's control block.
fn block(session: &mut Session) -> [u32; 4] {
    let mut os = session.kernel.os();
    [0, 4, 8, 12].map(|offset| os.read_word(AREA + offset).expect("readable"))
}

#[test]
fn a_new_sprite_is_laid_out_as_risc_os_5_makes_it() {
    let mut session = with_area();
    make(&mut session, b"S", 5, 3, 0, false);
    let at = address(&mut session, b"s");
    assert_eq!(at, AREA + 16, "the first sprite of the area");
    assert_eq!(header(&mut session, at), [0x38, 0, 2, 0, 4, 0x2C, 0x2C, 0]);
    assert_eq!(block(&mut session), [AREA_BYTES, 1, 16, 0x48]);
    let name = session.kernel.os().read_word(at + 4).expect("readable");
    assert_eq!(
        name,
        u32::from(b's'),
        "stored in lower case, padded with zeros"
    );
    // Mode 2 doubles its pixels: five take two words.
    make(&mut session, b"two", 5, 3, 2, true);
    let at = address(&mut session, b"two");
    assert_eq!(header(&mut session, at), [0xC4, 1, 2, 0, 7, 0xAC, 0xAC, 2]);
    // An eight-bit mode's palette is VIDC1's sixty-four entries.
    make(&mut session, b"eight", 5, 3, 28, true);
    let at = address(&mut session, b"eight");
    assert_eq!(header(&mut session, at)[5], 0x22C);
}

#[test]
fn a_width_of_nought_is_minus_one_words_and_a_huge_one_finds_no_room() {
    let mut session = with_area();
    make(&mut session, b"w0", 0, 3, 28, false);
    let at = address(&mut session, b"w0");
    assert_eq!(
        header(&mut session, at),
        [0x2C, u32::MAX, 2, 0, 0x1F, 0x2C, 0x2C, 28]
    );
    put_name(&mut session, NAME, b"big");
    assert_eq!(
        op(
            &mut session,
            [USER + 15, AREA, NAME, 0, 0x1000_0000, 1, 28, 0]
        )
        .err(),
        Some(0x82)
    );
    assert_eq!(
        op(
            &mut session,
            [USER + 15, AREA, NAME, 0, 0xFFFF_FFFD, 3, 28, 0]
        )
        .err(),
        Some(0x82),
        "a negative width, which RISC OS 5 makes a corrupt sprite of"
    );
}

#[test]
fn modes_no_sprite_may_be_in_are_refused_as_recorded() {
    let mut session = with_area();
    put_name(&mut session, NAME, b"x");
    let refusal = |session: &mut Session, mode: u32| {
        op(session, [USER + 15, AREA, NAME, 0, 4, 4, mode, 0]).err()
    };
    assert_eq!(refusal(&mut session, 3), Some(0x708), "a text mode");
    assert_eq!(refusal(&mut session, 0x80), Some(0x708), "the shadow bit");
    assert_eq!(
        refusal(&mut session, 60),
        Some(0x19),
        "a mode nothing knows"
    );
    assert_eq!(
        refusal(&mut session, 0x0016_80B5),
        Some(0x719),
        "a type 0 word"
    );
    assert_eq!(
        refusal(&mut session, 0x302C_80B7),
        Some(0x719),
        "91 dots to the inch"
    );
    assert_eq!(
        refusal(&mut session, 0x7840_8051),
        Some(0x719),
        "a paletted type with flags"
    );
    assert_eq!(
        refusal(&mut session, 0x7860_1051),
        Some(0x719),
        "a colour space not RGB"
    );
    assert_eq!(
        refusal(&mut session, 0x7801_0001),
        Some(0x719),
        "a broken fixed pattern"
    );
    put_name(&mut session, NAME, b"deep");
    assert_eq!(
        op(&mut session, [USER + 15, AREA, NAME, 1, 4, 4, DEEP, 0]).err(),
        Some(0x718),
        "a palette for sixteen million colours"
    );
}

#[test]
fn names_match_without_regard_to_ascii_case_and_end_at_any_control_byte() {
    let mut session = with_area();
    make(&mut session, b"Abc", 4, 4, 12, false);
    for spelt in [&b"ABC"[..], b"abc\r", b"abc def", b"aBc\t"] {
        put_name(&mut session, NAME, spelt);
        assert!(op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).is_ok());
    }
    make(&mut session, b"abcdefghijklmn", 2, 2, 12, false);
    put_name(&mut session, NAME, b"ABCDEFGHIJKLzz");
    assert!(
        op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).is_ok(),
        "twelve bytes are a name"
    );
    put_name(&mut session, NAME, b"missing");
    assert_eq!(
        op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x86)
    );
    assert_eq!(
        op(&mut session, [BY_POINTER + 40, AREA, 0, 0, 0, 0, 0, 0]).err(),
        Some(0x86),
        "a null pointer"
    );
}

#[test]
fn a_name_is_returned_within_its_buffer_and_a_number_past_the_count_refused() {
    let mut session = with_area();
    make(&mut session, b"first", 2, 2, 12, false);
    make(&mut session, b"second", 2, 2, 12, false);
    let regs = op(&mut session, [USER + 13, AREA, NAME, 20, 2, 0, 0, 0]).expect("named");
    assert_eq!(regs.r[3], 6);
    let mut name = [0u8; 7];
    session
        .kernel
        .os()
        .read_bytes(NAME, &mut name)
        .expect("readable");
    assert_eq!(&name, b"second\0");
    let regs = op(&mut session, [USER + 13, AREA, NAME, 4, 1, 0, 0, 0]).expect("named");
    assert_eq!(regs.r[3], 3, "cut to fit with its zero");
    let regs = op(&mut session, [USER + 13, AREA, NAME, 0, 1, 0, 0, 0]).expect("named");
    assert_eq!(regs.r[3], 0);
    assert_eq!(
        op(&mut session, [USER + 13, AREA, NAME, 20, 3, 0, 0, 0]).err(),
        Some(0x86)
    );
    assert_eq!(
        op(&mut session, [USER + 13, AREA, NAME, 20, 0, 0, 0, 0]).err(),
        Some(0x86)
    );
}

#[test]
fn renaming_or_copying_onto_a_name_already_used_does_nothing() {
    let mut session = with_area();
    make(&mut session, b"one", 4, 2, 12, false);
    make(&mut session, b"two", 4, 2, 12, false);
    put_name(&mut session, NAME, b"one");
    put_name(&mut session, OTHER_NAME, b"TWO");
    let before = block(&mut session);
    op(
        &mut session,
        [USER + 26, AREA, NAME, OTHER_NAME, 0, 0, 0, 0],
    )
    .expect("no error");
    op(
        &mut session,
        [USER + 27, AREA, NAME, OTHER_NAME, 0, 0, 0, 0],
    )
    .expect("no error");
    assert_eq!(block(&mut session), before);
    put_name(&mut session, OTHER_NAME, b"Three");
    op(
        &mut session,
        [USER + 27, AREA, NAME, OTHER_NAME, 0, 0, 0, 0],
    )
    .expect("copied");
    assert_eq!(block(&mut session)[1], 3, "the copy appended");
    let regs = op(&mut session, [USER + 13, AREA, NAME, 20, 3, 0, 0, 0]).expect("named");
    assert_eq!(regs.r[3], 5);
    op(&mut session, [USER + 25, AREA, NAME, 0, 0, 0, 0, 0]).expect("deleted");
    assert_eq!(block(&mut session)[1], 2);
    let regs = op(&mut session, [USER + 13, AREA, NAME, 20, 1, 0, 0, 0]).expect("named");
    assert_eq!(regs.r[3], 3, "the area closed up: two first");
}

#[test]
fn pixels_are_masked_to_the_depth_and_eight_bits_take_a_colour_and_a_tint() {
    let mut session = with_area();
    make(&mut session, b"p", 4, 2, 12, false);
    put_name(&mut session, NAME, b"p");
    op(&mut session, [USER + 42, AREA, NAME, 1, 0, 0x13, 0, 0]).expect("written");
    let regs = op(&mut session, [USER + 41, AREA, NAME, 1, 0, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[5], regs.r[6]), (3, 0));
    assert_eq!(
        op(&mut session, [USER + 41, AREA, NAME, 4, 0, 0, 0, 0]).err(),
        Some(0x703)
    );
    make(&mut session, b"v", 4, 2, 10, false);
    put_name(&mut session, NAME, b"v");
    op(&mut session, [USER + 42, AREA, NAME, 0, 1, 5, 192, 0]).expect("written");
    let at = address(&mut session, b"v");
    let image = session.kernel.os().read_word(at + 0x2C).expect("readable");
    assert_eq!(
        image & 0xFFFF,
        0x2727,
        "the VIDC1 byte repeated across the field"
    );
    let regs = op(&mut session, [USER + 41, AREA, NAME, 0, 1, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[5], regs.r[6]), (5, 0xC0));
}

#[test]
fn a_mask_is_made_opaque_after_the_image_and_removed_again() {
    let mut session = with_area();
    make(&mut session, b"m", 5, 3, 12, false);
    put_name(&mut session, NAME, b"m");
    let regs = op(&mut session, [USER + 43, AREA, NAME, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[5], 1, "a sprite with no mask is opaque");
    op(&mut session, [USER + 44, AREA, NAME, 0, 0, 0, 0, 0]).expect("nothing to write");
    op(&mut session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("masked");
    let at = address(&mut session, b"m");
    let words = header(&mut session, at);
    assert_eq!(
        (words[5], words[6]),
        (0x2C, 0x38),
        "the mask after the image"
    );
    assert_eq!(
        session.kernel.os().read_word(at + 0x38).expect("readable"),
        u32::MAX
    );
    op(&mut session, [USER + 44, AREA, NAME, 2, 1, 0, 0, 0]).expect("written");
    let regs = op(&mut session, [USER + 43, AREA, NAME, 2, 1, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[5], 0);
    op(&mut session, [USER + 30, AREA, NAME, 0, 0, 0, 0, 0]).expect("unmasked");
    let words = header(&mut session, at);
    assert_eq!((words[0], words[5], words[6]), (0x38, 0x2C, 0x2C));
    assert_eq!(block(&mut session)[3], 16 + 0x38, "the area closed up");
}

#[test]
fn rows_and_columns_go_in_and_out_counted_from_the_bottom_left() {
    let mut session = with_area();
    make(&mut session, b"r", 4, 2, 28, false);
    put_name(&mut session, NAME, b"r");
    op(&mut session, [USER + 42, AREA, NAME, 0, 0, 7, 0, 0]).expect("bottom left");
    op(&mut session, [USER + 31, AREA, NAME, 0, 0, 0, 0, 0]).expect("a row below");
    let regs = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[3], regs.r[4]), (4, 3));
    let regs = op(&mut session, [USER + 41, AREA, NAME, 0, 1, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[5], 7, "the old bottom row is now the second");
    assert_eq!(
        op(&mut session, [USER + 31, AREA, NAME, 4, 0, 0, 0, 0]).err(),
        Some(0x703)
    );
    op(&mut session, [USER + 45, AREA, NAME, 0, 0, 0, 0, 0]).expect("a column at the left");
    let regs = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[3], regs.r[4]), (5, 3));
    let regs = op(&mut session, [USER + 41, AREA, NAME, 1, 1, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[5], 7, "moved right");
    op(
        &mut session,
        [USER + 58, AREA, NAME, 0, (-2i32).cast_unsigned(), 0, 0, 0],
    )
    .expect("two out");
    op(
        &mut session,
        [USER + 57, AREA, NAME, 1, (-2i32).cast_unsigned(), 0, 0, 0],
    )
    .expect("two out");
    let regs = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[3], regs.r[4]), (3, 1));
    assert_eq!(
        op(
            &mut session,
            [USER + 57, AREA, NAME, 1, (-2i32).cast_unsigned(), 0, 0, 0]
        )
        .err(),
        Some(0x703)
    );
}

#[test]
fn flipping_left_to_right_moves_an_old_format_sprite_s_wastage_across() {
    let mut session = with_area();
    {
        let mut os = session.kernel.os();
        let at = AREA + 16;
        let block = [0x38, u32::from(b'f'), 0, 0, 0, 2, 0, 0x13, 0x2C, 0x2C, 12];
        os.write_words(at, &block).expect("written");
        os.write_word(AREA + 4, 1).expect("written");
        os.write_word(AREA + 12, 16 + 0x38).expect("written");
        for row in 0..3 {
            os.write_word(at + 0x2C + 4 * row, 0x0004_3210)
                .expect("written");
        }
    }
    put_name(&mut session, NAME, b"f");
    op(&mut session, [USER + 47, AREA, NAME, 0, 0, 0, 0, 0]).expect("flipped");
    let words = header(&mut session, AREA + 16);
    assert_eq!(
        (words[3], words[4]),
        (0xC, 0x1F),
        "first and last bits swapped across"
    );
    let row = session
        .kernel
        .os()
        .read_word(AREA + 16 + 0x2C)
        .expect("readable");
    assert_eq!(row, 0x0123_4000);
}

#[test]
fn a_sprite_nought_pixels_wide_is_changed_without_walking_its_rows() {
    // Its rows hold no bytes, so each change costs a million of them what it
    // costs two.
    let work = |rows: u32| {
        let mut session = with_area();
        make(&mut session, b"n", 0, rows, DEEP, false);
        put_name(&mut session, NAME, b"n");
        [[33, 0], [47, 0], [58, 0], [38, 3 << 30], [38, 2 << 30]].map(|[reason, r3]| {
            let before = session.kernel.os().work_done();
            op(&mut session, [USER + reason, AREA, NAME, r3, 0, 0, 0, 0])
                .unwrap_or_else(|e| panic!("reason {reason}: error &{e:X}"));
            session.kernel.os().work_done() - before
        })
    };
    assert_eq!(work(2), work(1 << 20));
}

/// The work `OS_SpriteOp` `reason` with R3 `r3` counts toward the host's
/// word on a sprite of 32-bit pixels one wide and `rows` high, `prepare`d.
fn counted(rows: u32, prepare: fn(&mut Session, u32), [reason, r3]: [u32; 2]) -> u64 {
    let mut session = with_area();
    make(&mut session, b"c", 1, rows, DEEP, false);
    put_name(&mut session, NAME, b"c");
    prepare(&mut session, rows);
    let before = session.kernel.os().work_done();
    op(&mut session, [USER + reason, AREA, NAME, r3, 0, 0, 0, 0])
        .unwrap_or_else(|e| panic!("reason {reason}: error &{e:X}"));
    session.kernel.os().work_done() - before
}

/// The work a walk of a sprite's rows counts for each row it visits, as a
/// flip, which visits them a pair at a time, counts it.
fn row_step() -> u64 {
    let flip = |rows| counted(rows, |_, _| {}, [33, 0]);
    (flip(258) - flip(2)) / 128
}

#[test]
fn converting_transparency_counts_each_row_toward_the_host_s_word() {
    // As every walk of a sprite's rows does, so that a long one can be
    // stopped.
    let growth = |prepare: fn(&mut Session, u32), change| {
        counted(258, prepare, change) - counted(2, prepare, change)
    };
    let alphas_lost_in_one_bit = |session: &mut Session, rows: u32| {
        op(session, [USER + 38, AREA, NAME, 3 << 30, 0, 0, 0, 0]).expect("a channel");
        let at = address(session, b"c");
        let image = header(session, at)[5];
        for y in 0..rows {
            let pixel = at + image + 4 * y;
            session
                .kernel
                .os()
                .write_word(pixel, 0x8000_0000)
                .expect("written");
        }
    };
    let step = 256 * row_step();
    assert_ne!(step, 0);
    assert_eq!(
        growth(|_, _| {}, [38, 3 << 30]),
        step,
        "the channel written"
    );
    assert_eq!(
        growth(alphas_lost_in_one_bit, [38, 0]),
        step,
        "the alphas read"
    );
    assert_eq!(growth(|_, _| {}, [38, 2 << 30]), step, "the mask written");
}

#[test]
fn a_sprite_taken_from_the_screen_counts_each_row_toward_the_host_s_word() {
    let taken = |top: u32| {
        let mut session = with_area();
        put_name(&mut session, NAME, b"g");
        let before = session.kernel.os().work_done();
        op(&mut session, [USER + 16, AREA, NAME, 0, 0, 0, 0, top]).expect("taken");
        let work = session.kernel.os().work_done() - before;
        let rows = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0])
            .expect("read")
            .r[4];
        (work, rows)
    };
    let ((short_work, short), (tall_work, tall)) = (taken(16), taken(512));
    assert!(tall > short);
    assert_eq!(tall_work - short_work, u64::from(tall - short) * row_step());
}

#[test]
fn a_palette_made_where_there_was_one_is_rebuilt_from_its_first_sixteen() {
    let mut session = with_area();
    make(&mut session, b"p", 3, 2, 28, false);
    put_name(&mut session, NAME, b"p");
    op(
        &mut session,
        [USER + 37, AREA, NAME, 0x8000_0001, 0, 0, 0, 0],
    )
    .expect("made");
    let regs = op(&mut session, [USER + 37, AREA, NAME, u32::MAX, 0, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[3], 256);
    let palette = regs.r[4];
    let entry = |session: &mut Session, i: u32| {
        session
            .kernel
            .os()
            .read_word(palette + 8 * i)
            .expect("readable")
    };
    assert_eq!(
        entry(&mut session, 1),
        0x1111_1110,
        "the default's second entry"
    );
    for i in 0..256 {
        let at = palette + 8 * i;
        let word = (i << 16) + (i << 8) + 0x100;
        session.kernel.os().write_word(at, word).expect("written");
    }
    op(&mut session, [USER + 37, AREA, NAME, 1, 0, 0, 0, 0]).expect("rebuilt");
    let regs = op(&mut session, [USER + 37, AREA, NAME, u32::MAX, 0, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[3], 64);
    let palette = regs.r[4];
    let entry = |session: &mut Session, i: u32| {
        session
            .kernel
            .os()
            .read_word(palette + 8 * i)
            .expect("readable")
    };
    assert_eq!(entry(&mut session, 0), 0x10);
    assert_eq!(
        entry(&mut session, 63),
        0x0044_9910,
        "as RISC OS 5.30 rebuilt it"
    );
    op(&mut session, [USER + 37, AREA, NAME, 0, 0, 0, 0, 0]).expect("removed");
    let regs = op(&mut session, [USER + 37, AREA, NAME, u32::MAX, 0, 0, 0, 0]).expect("read");
    assert_eq!((regs.r[3], regs.r[4]), (0, 0));
    make(&mut session, b"deep", 3, 2, DEEP, false);
    put_name(&mut session, NAME, b"deep");
    assert_eq!(
        op(&mut session, [USER + 37, AREA, NAME, 1, 0, 0, 0, 0]).err(),
        Some(0x716)
    );
}

#[test]
fn verification_passes_what_risc_os_5_passes_and_refuses_the_rest() {
    let mut session = with_area();
    make(&mut session, b"one", 5, 3, 12, false);
    make(&mut session, b"two", 4, 4, 12, false);
    assert!(op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).is_ok());
    let first = AREA + 16;
    let poke = |session: &mut Session, at: u32, value: u32| {
        session.kernel.os().write_word(at, value).expect("written");
    };
    poke(&mut session, first + 32, 0x3C);
    poke(&mut session, first + 36, 0x3C);
    assert!(
        op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).is_ok(),
        "an image past the sprite's end passes RISC OS 5's sum"
    );
    poke(&mut session, first + 32, 0x30);
    poke(&mut session, first + 36, 0x30);
    assert_eq!(
        op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).err(),
        Some(0x71E)
    );
    poke(&mut session, first + 32, 0x2C);
    poke(&mut session, first + 36, 0x2C);
    poke(&mut session, AREA + 4, 3);
    assert_eq!(
        op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).err(),
        Some(0x71E)
    );
}

/// The two sprites the area rules were recorded over, 16 by 16 in mode 28.
fn with_two_sprites(session: &mut Session) {
    session
        .kernel
        .os()
        .write_words(AREA, &[AREA_BYTES, 0, 16, 16])
        .expect("an empty area");
    make(session, b"one", 16, 16, 28, false);
    make(session, b"two", 16, 16, 28, false);
}

/// `OS_SpriteOp` 17's error, if it refuses the area.
fn verified(session: &mut Session) -> Result<(), u32> {
    op(session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).map(drop)
}

/// The size word as RISC OS 5.30 reads it: an address the free space may not lie
/// past, so one that comes round below it is refused and any other passes,
/// however large.
#[test]
fn verification_reads_the_size_word_by_address() {
    let mut session = with_area();
    let used = 616;
    for (size, sound) in [
        (8191, true),
        (8193, true),
        (8194, true),
        (0x4000_0000, true),
        (0x7FFF_FFFC, true),
        (0x8000_0000, true),
        (used, true),
        (used - 1, false),
        (0, false),
        (u32::MAX, false),
        (u32::MAX - 3, false),
    ] {
        with_two_sprites(&mut session);
        assert_eq!(block(&mut session)[3], used);
        session.kernel.os().write_word(AREA, size).expect("written");
        let expected = if sound { Ok(()) } else { Err(0x71E) };
        assert_eq!(verified(&mut session), expected, "a size of {size:#X}");
    }
    for ([count, first, free], sound) in [
        ([1, 16, used], true),
        ([0, 16, used], true),
        ([3, 16, used], false),
        ([2, 12, used], false),
        ([2, 18, used], false),
        ([2, 16, used + 4], true),
        ([2, 16, used - 4], false),
        ([2, 16, used + 2], false),
    ] {
        with_two_sprites(&mut session);
        session
            .kernel
            .os()
            .write_words(AREA + 4, &[count, first, free])
            .expect("written");
        let expected = if sound { Ok(()) } else { Err(0x71E) };
        assert_eq!(
            verified(&mut session),
            expected,
            "{count} sprites from {first}, free from {free}"
        );
    }
}

/// Nothing but its verifying looks at an area's size word otherwise than for
/// the room left past its free space, and one nought, below what the area
/// holds or past all memory has all the room there is: each program's area as
/// it left it, as genuine RISC OS 5.30 used it.
#[test]
fn an_area_whose_size_was_never_set_is_used_as_genuine_uses_it() {
    let mut session = with_files(&[("Two", &[])]);
    let changing = [
        (15, (3, 916), 0x82),
        (27, (3, 916), 0x701),
        (29, (2, 872), 0x85),
    ];
    let others = [
        (40, (2, 616)),
        (24, (2, 616)),
        (25, (1, 316)),
        (26, (2, 616)),
        (8, (2, 616)),
        (9, (0, 16)),
        (13, (2, 616)),
    ];
    let mut done = |size: u32, reason: u32| {
        with_two_sprites(&mut session);
        session.kernel.os().write_word(AREA, size).expect("written");
        put_name(&mut session, NAME, b"one");
        put_name(&mut session, OTHER_NAME, b"new");
        let [r2, r3, r4, r5, r6] = match reason {
            15 => {
                put_name(&mut session, NAME, b"thr");
                [NAME, 0, 16, 16, 28]
            }
            26 | 27 => [NAME, OTHER_NAME, 0, 0, 0],
            13 => [OTHER_NAME, 20, 1, 0, 0],
            _ => [NAME, 0, 0, 0, 0],
        };
        let answer = op(&mut session, [USER + reason, AREA, r2, r3, r4, r5, r6, 0]);
        let [left, count, _, free] = block(&mut session);
        assert_eq!(left, size, "{reason}: the size word is the program's");
        answer.map(|_| (count, free))
    };
    for size in [0x2000, 0, u32::MAX, 1, 4, 0x8000_0000] {
        for (reason, left, _) in changing {
            assert_eq!(done(size, reason), Ok(left), "{reason} at {size:#X}");
        }
        for (reason, left) in others {
            assert_eq!(done(size, reason), Ok(left), "{reason} at {size:#X}");
        }
    }
    for (reason, _, full) in changing {
        assert_eq!(done(700, reason), Err(full), "{reason} with 84 bytes left");
    }
    for (reason, left) in others {
        assert_eq!(done(700, reason), Ok(left), "{reason} at 700");
    }
}

/// A file loads into an area whose size word leaves it room after itself, and
/// merges into one with room past its free space, each a bare difference: an
/// area whose size was never set takes any.
#[test]
fn a_sprite_file_is_loaded_or_merged_where_the_size_word_leaves_it_room() {
    let mut maker = with_area();
    make(&mut maker, b"one", 16, 16, 28, false);
    let [_, _, _, used] = block(&mut maker);
    let length = used - 4;
    let mut file = vec![0; usize::try_from(length).expect("short")];
    maker
        .kernel
        .os()
        .read_bytes(AREA + 4, &mut file)
        .expect("the area past its size word");
    assert_eq!((length, used), (312, 316));

    let mut session = with_files(&[("One", &file)]);
    put_name(&mut session, NAME, b"HostFS:$.One");
    let mut taken = |reason: u32, size: u32, first: u32| {
        session
            .kernel
            .os()
            .write_words(AREA, &[size, 0, first, 16])
            .expect("an empty area");
        let answer = op(&mut session, [USER + reason, AREA, NAME, 0, 0, 0, 0, 0]);
        let [left, count, _, free] = block(&mut session);
        assert_eq!(left, size);
        match answer {
            Ok(_) => assert_eq!((count, free), (1, used), "{reason} at {size:#X}"),
            Err(error) => assert_eq!((error, count, free), (0x85, 0, 16), "{reason}"),
        }
        answer.is_ok()
    };
    let load = 10;
    for (size, fits) in [
        (length - 8, false),
        (length, false),
        (length + 3, false),
        (length + 4, true),
        (length + 24, true),
        (4, false),
        (0, true),
        (1, true),
        (u32::MAX, true),
        (0x8000_0000, true),
    ] {
        assert_eq!(taken(load, size, 16), fits, "a load at {size:#X}");
    }
    for first in [0, 99] {
        assert!(
            taken(load, length + 4, first),
            "the file's own word is kept"
        );
    }
    for (size, fits) in [
        (length + 12, false),
        (length + 16, true),
        (length + 24, true),
    ] {
        assert_eq!(taken(11, size, 16), fits, "a merge at {size:#X}");
    }
}

/// A user area at nought is no area: "No system sprite area" to every call but
/// its verifying, whichever way the sprite is named.
#[test]
fn a_user_area_at_nought_is_no_area() {
    let mut session = with_area();
    make(&mut session, b"one", 16, 16, 28, false);
    let pointer = address(&mut session, b"one");
    for (naming, named) in [(USER, NAME), (BY_POINTER, pointer)] {
        for reason in [
            8, 9, 10, 11, 12, 13, 15, 16, 24, 25, 26, 27, 28, 29, 30, 31, 33, 34, 40, 41, 44,
        ] {
            assert_eq!(
                op(&mut session, [naming + reason, 0, named, 0, 8, 8, 28, 0]).err(),
                Some(0x80),
                "reason {reason}"
            );
        }
        assert_eq!(
            op(&mut session, [naming + 17, 0, named, 0, 0, 0, 0, 0]).err(),
            Some(0x71E)
        );
    }
}

#[test]
fn a_chain_leaving_its_area_is_refused_where_risc_os_5_would_wander() {
    let mut session = with_area();
    make(&mut session, b"one", 5, 3, 12, false);
    session
        .kernel
        .os()
        .write_word(AREA + 8, 18)
        .expect("written");
    put_name(&mut session, NAME, b"x");
    assert_eq!(
        op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x71E)
    );
    session
        .kernel
        .os()
        .write_word(AREA + 8, 16)
        .expect("written");
    session
        .kernel
        .os()
        .write_word(AREA + 4, 0x7FFF_FFFF)
        .expect("written");
    session
        .kernel
        .os()
        .write_word(AREA + 16, 0)
        .expect("written");
    assert_eq!(
        op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x86),
        "a sprite claiming no length is met again, so the walk ends"
    );
}

#[test]
fn unknown_reasons_and_area_values_are_refused_after_any_lookup() {
    let mut session = with_area();
    make(&mut session, b"s", 4, 4, 28, false);
    put_name(&mut session, NAME, b"s");
    put_name(&mut session, OTHER_NAME, b"nowhere");
    for reason in [0, 1, 4, 7, 18, 23, 63, 66, 255] {
        assert_eq!(
            op(&mut session, [USER + reason, AREA, NAME, 0, 0, 0, 0, 0]).err(),
            Some(0x709),
            "reason {reason}"
        );
    }
    assert_eq!(
        op(&mut session, [USER + 59, AREA, OTHER_NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x86),
        "59 looks its sprite up first"
    );
    assert_eq!(
        op(&mut session, [USER + 59, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x709)
    );
    assert_eq!(
        op(&mut session, [768 + 8, AREA, 0, 0, 0, 0, 0, 0]).err(),
        Some(0x709)
    );
    assert_eq!(
        op(&mut session, [USER + 53, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x71F)
    );
}

#[test]
fn the_system_area_is_dynamic_area_3_made_empty_as_it_first_grows() {
    let mut session = drivers(b"");
    put_name(&mut session, NAME, b"x");
    assert_eq!(op(&mut session, [8, 0, 0, 0, 0, 0, 0, 0]).err(), Some(0x80));
    assert_eq!(
        op(&mut session, [15, 0, NAME, 0, 4, 4, 28, 0]).err(),
        Some(0x80)
    );
    let mut grow = Regs::new([3, 0x8000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    session
        .kernel
        .os()
        .perform(X | CHANGE_DYNAMIC_AREA, &mut grow)
        .expect("grown");
    let regs = op(&mut session, [8, 0, 0, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!(
        (regs.r[2], regs.r[3], regs.r[4], regs.r[5]),
        (0x8000, 0, 16, 16)
    );
    let mut byte = Regs::new([163, 242, 65, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    session
        .kernel
        .os()
        .perform(X | BYTE, &mut byte)
        .expect("read");
    assert_eq!((byte.r[1], byte.r[2]), (0xC8, 0x8000));
    put_name(&mut session, NAME, b"7");
    op(&mut session, [15, 0, NAME, 0, 12, 9, 28, 0]).expect("made");
    vdu(&mut session, &[23, 27, 0, 7, 0, 0, 0, 0, 0, 0]).expect("selected");
    let mut byte = Regs::new([163, 242, 66, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    session
        .kernel
        .os()
        .perform(X | BYTE, &mut byte)
        .expect("read");
    assert_eq!((byte.r[1], byte.r[2]), (12, 9));
    op(&mut session, [9, 0, 0, 0, 0, 0, 0, 0]).expect("initialised");
    let mut byte = Regs::new([163, 242, 66, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    session
        .kernel
        .os()
        .perform(X | BYTE, &mut byte)
        .expect("read");
    assert_eq!((byte.r[1], byte.r[2]), (0, 0), "the selection forgotten");
    let mut shrink = Regs::new([
        3,
        (-0x7000i32).cast_unsigned(),
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    let _ = session
        .kernel
        .os()
        .perform(X | CHANGE_DYNAMIC_AREA, &mut shrink);
    let mut read = Regs::new([3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    session
        .kernel
        .os()
        .perform(X | READ_DYNAMIC_AREA, &mut read)
        .expect("read");
    let size = read.r[1] & 0x7FFF_FFFF;
    let regs = op(&mut session, [8, 0, 0, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!(regs.r[2], size, "the size word follows the area");
}

/// SpriteExtend's `JPEG_Info`, `JPEG_PlotScaled` and
/// `JPEG_PlotTransformed`, and the first offset past its SWIs.
const JPEG_INFO: u32 = SPRITE_EXTEND;
const JPEG_PLOT_SCALED: u32 = SPRITE_EXTEND + 2;
const JPEG_PLOT_TRANSFORMED: u32 = SPRITE_EXTEND + 4;
const JPEG_PAST_SWIS: u32 = SPRITE_EXTEND + 7;

/// A JPEG of 8 by 8 pixels at [`AREA`] plus `at`, its frame header saying it
/// is `width` by `height`: its length.
fn jpeg_at(session: &mut Session, at: u32, (width, height): (u16, u16)) -> u32 {
    let picture = tairix_image::Picture::rgba(8, 8, vec![0x80; 8 * 8 * 4]).expect("a picture");
    let options = tairix_image::JpegOptions::new(80, [0, 0, 0]).expect("options");
    let mut bytes = tairix_image::encode_jpeg(&picture, options).expect("encoded");
    let sof = bytes
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("a frame header");
    bytes[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
    bytes[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
    session
        .kernel
        .os()
        .write_bytes(AREA + at, &bytes)
        .expect("written");
    u32::try_from(bytes.len()).expect("short")
}

/// SWI `number` with R0 to R7 `low`: what it leaves, or its error's number.
fn swi(session: &mut Session, number: u32, low: [u32; 8]) -> Result<Regs, u32> {
    call(session, number, &low).map_err(|fail| error_number(session, fail))
}

/// The number and text of the error SWI `number` gives.
fn refusal(session: &mut Session, number: u32, low: [u32; 8]) -> (u32, Vec<u8>) {
    match call(session, number, &low) {
        Err(Fail::Error(block)) => {
            let os = &mut session.kernel.os();
            (
                os.read_word(block).expect("a number"),
                os.read_zstring(block + 4, 256).expect("a text"),
            )
        }
        other => panic!("SWI &{number:X} gave {other:?}"),
    }
}

/// The first pixel of 8-bit sprite `name`.
fn first_pixel(session: &mut Session, name: &[u8]) -> u8 {
    let at = address(session, name);
    let os = &mut session.kernel.os();
    let image = at + os.read_word(at + 32).expect("read");
    let mut pixel = [0];
    os.read_bytes(image, &mut pixel).expect("read");
    pixel[0]
}

#[test]
fn a_blend_into_a_sprite_with_no_palette_takes_its_mode_s_default_colours() {
    let mut session = with_area();
    vdu(&mut session, &[22, 12]).expect("mode 12");
    make(&mut session, b"into", 4, 1, 28, false);
    make(&mut session, b"over", 1, 1, 28, false);
    put_name(&mut session, NAME, b"into");
    op(&mut session, [USER + 42, AREA, NAME, 0, 0, 63, 192, 0]).expect("white");
    put_name(&mut session, OTHER_NAME, b"over");
    let switched =
        op(&mut session, [USER + 60, AREA, NAME, 0, 0, 0, 0, 0]).expect("output to the sprite");
    op(
        &mut session,
        [USER + 52, AREA, OTHER_NAME, 0, 0, 0x8000, 0, 0],
    )
    .expect("half black over white");
    op(
        &mut session,
        [
            switched.r[0],
            switched.r[1],
            switched.r[2],
            switched.r[3],
            0,
            0,
            0,
            0,
        ],
    )
    .expect("back");
    let into_sprite = first_pixel(&mut session, b"into");
    vdu(&mut session, &[22, 28]).expect("mode 28, the default 256 colours");
    let screen = screen_start(&mut session);
    let bottom_left = screen + 479 * 640;
    session
        .kernel
        .os()
        .write_bytes(bottom_left, &[0xFF])
        .expect("white");
    op(
        &mut session,
        [USER + 52, AREA, OTHER_NAME, 0, 0, 0x8000, 0, 0],
    )
    .expect("half black over white");
    let mut on_screen = [0];
    session
        .kernel
        .os()
        .read_bytes(bottom_left, &mut on_screen)
        .expect("read");
    assert_eq!(
        into_sprite, on_screen[0],
        "the sprite's own mode's colours, not the screen's sixteen"
    );
}

#[test]
fn a_sprite_deeper_than_the_destination_is_drawn_through_its_table() {
    let mut session = with_area();
    vdu(&mut session, &[22, 12]).expect("mode 12");
    make(&mut session, b"deep", 2, 1, 28, false);
    put_name(&mut session, NAME, b"deep");
    op(&mut session, [USER + 42, AREA, NAME, 0, 0, 0, 0, 0]).expect("pixel 0");
    op(&mut session, [USER + 42, AREA, NAME, 1, 0, 1, 0, 0]).expect("pixel 1");
    let table = AREA + 0x8000;
    let colours: Vec<u8> = (0..=255u8).map(|n| 15 - (n & 15)).collect();
    session
        .kernel
        .os()
        .write_bytes(table, &colours)
        .expect("written");
    op(&mut session, [USER + 52, AREA, NAME, 0, 0, 0, 0, table]).expect("drawn through the table");
    let screen = screen_start(&mut session);
    let mut bottom_left = [0];
    session
        .kernel
        .os()
        .read_bytes(screen + 255 * 320, &mut bottom_left)
        .expect("read");
    assert_eq!(
        bottom_left[0], 0xBF,
        "colours 0 and 1, pixels 0 and 4, drawn as 15 and 11"
    );
}

#[test]
fn a_jpeg_on_a_palettised_screen_takes_each_colour_from_colourtrans_s_32k_table() {
    use tairix_riscos_kernel::swi::colour_trans::{SELECT_TABLE, WRITE_PALETTE};
    let mut session = with_area();
    common::select_full_palette(&mut session).expect("256 colours");
    let words = AREA + 0x4000;
    for i in 0..256u32 {
        let colour = (((i * 0x3B5) ^ (i << 9)) & 0xFF_FFFF) << 8;
        session
            .kernel
            .os()
            .write_word(words + 4 * i, colour)
            .expect("written");
    }
    swi(
        &mut session,
        WRITE_PALETTE,
        [u32::MAX, u32::MAX, words, 0, 0, 0, 0, 0],
    )
    .expect("written");
    let side = 16usize;
    let gradient: Vec<u8> = (0..side * side)
        .flat_map(|at| {
            let (across, down) = (at % side, at / side);
            let [red, ..] = (across * 16).to_le_bytes();
            let [green, ..] = (down * 16).to_le_bytes();
            let [blue, ..] = (255 - across * 8 - down * 8).to_le_bytes();
            [red, green, blue, 0xFF]
        })
        .collect();
    let picture = tairix_image::Picture::rgba(16, 16, gradient).expect("a picture");
    let options = tairix_image::JpegOptions::new(90, [0, 0, 0]).expect("options");
    let bytes = tairix_image::encode_jpeg(&picture, options).expect("encoded");
    let at = AREA + 0x8000;
    session
        .kernel
        .os()
        .write_bytes(at, &bytes)
        .expect("written");
    let length = u32::try_from(bytes.len()).expect("short");
    swi(
        &mut session,
        JPEG_PLOT_SCALED,
        [at, 0, 0, 0, length, 0, 0, 0],
    )
    .expect("plotted");
    let guard = AREA + 0x7000;
    swi(
        &mut session,
        SELECT_TABLE,
        [DEEP, u32::MAX, u32::MAX, u32::MAX, guard, 0, 0, 0],
    )
    .expect("a 32K table");
    let table = session
        .kernel
        .os()
        .read_word(guard + 4)
        .expect("its address");
    let limits = tairix_image::DecodeLimits::new(64, 64, 1 << 12, 1 << 20);
    let decoded = tairix_image::jpeg_decode_stored(&bytes, &limits).expect("decoded");
    let screen = screen_start(&mut session);
    for (at, rgba) in decoded.pixels().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (
            u32::try_from(at % side).expect("small"),
            u32::try_from(at / side).expect("small"),
        );
        let cell =
            u32::from(rgba[0] >> 3) | u32::from(rgba[1] >> 3) << 5 | u32::from(rgba[2] >> 3) << 10;
        let mut wanted = [0];
        session
            .kernel
            .os()
            .read_bytes(table + cell, &mut wanted)
            .expect("read");
        let mut drawn = [0];
        let row = 479 - 15 + y;
        session
            .kernel
            .os()
            .read_bytes(screen + row * 640 + x, &mut drawn)
            .expect("read");
        assert_eq!(drawn, wanted, "pixel {x}, {y}");
    }
}

#[test]
fn the_jpeg_swis_refuse_in_their_own_words_and_past_their_last_swi() {
    let mut session = with_area();
    let at = AREA + 0x8000;
    session
        .kernel
        .os()
        .write_bytes(at, b"no JPEG here")
        .expect("written");
    assert_eq!(
        refusal(&mut session, JPEG_INFO, [0, at, 12, 0, 0, 0, 0, 0]),
        (0x71A, b"The JPEG cannot be read".to_vec())
    );
    let length = jpeg_at(&mut session, 0x8000, (8, 8));
    let quarter_turn = [0, 0x1_0000, 0xFFFF_0000, 0, 0, 0];
    for (word, value) in (0..).zip(quarter_turn) {
        session
            .kernel
            .os()
            .write_word(AREA + 0x9000 + 4 * word, value)
            .expect("written");
    }
    let (number, text) = refusal(
        &mut session,
        JPEG_PLOT_TRANSFORMED,
        [at, 0, AREA + 0x9000, length, 0, 0, 0, 0],
    );
    assert_eq!(number, 0x71B);
    assert!(
        text.starts_with(b"A JPEG is plotted only scaled"),
        "{text:?}"
    );
    let (number, text) = refusal(&mut session, JPEG_PAST_SWIS, [0; 8]);
    assert_eq!(number, 0x110, "not taken as PDriverIntercept");
    assert!(
        text.windows(12).any(|w| w == b"SpriteExtend"),
        "naming the module: {text:?}"
    );
}

#[test]
fn a_jpeg_of_no_rows_is_refused_however_it_is_plotted() {
    let mut session = with_area();
    let at = AREA + 0x8000;
    let shape = AREA + 0x9000;
    let none_high = [
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00,
    ];
    {
        let os = &mut session.kernel.os();
        os.write_bytes(at, &none_high).expect("written");
        os.write_words(shape, &[0, 256, 256, 256, 256, 0, 0, 0])
            .expect("a scaling parallelogram");
    }
    let length = u32::try_from(none_high.len()).expect("short");
    let bad = (0x71A, b"The JPEG cannot be read".to_vec());
    assert_eq!(
        refusal(
            &mut session,
            JPEG_PLOT_TRANSFORMED,
            [at, 1, shape, length, 0, 0, 0, 0]
        ),
        bad,
        "through a parallelogram"
    );
    assert_eq!(
        refusal(
            &mut session,
            JPEG_PLOT_SCALED,
            [at, 0, 0, 0, length, 0, 0, 0]
        ),
        bad,
        "scaled"
    );
    assert!(common::answers(&mut session));
}

#[test]
fn a_jpeg_s_header_is_read_to_the_end_of_memory_and_a_length_past_it_aborts() {
    let mut session = with_area();
    let length = jpeg_at(&mut session, 0x8000, (8, 8));
    let end = APPLICATION + SLOT_BYTES;
    let at = end - length;
    jpeg_at(&mut session, at - AREA, (8, 8));
    let info = swi(&mut session, JPEG_INFO, [1, at, 0, 0, 0, 0, 0, 0]).expect("read");
    assert_eq!((info.r[2], info.r[3]), (8, 8), "nothing past the end read");
    let mut head = [0; 12];
    session.kernel.os().read_bytes(at, &mut head).expect("read");
    session
        .kernel
        .os()
        .write_bytes(end - 12, &head)
        .expect("written");
    let mut regs = Regs::new([1, end - 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let cut = session.kernel.os().perform(X | JPEG_INFO, &mut regs);
    assert!(
        matches!(cut, Err(Fail::Unwind(_))),
        "a header the end of memory cuts off aborts there: {cut:?}"
    );
    let mut regs = Regs::new([at, 0, 0, 0, u32::MAX, 0, 0, 0, 0, 0, 0, 0, 0]);
    let plotted = session.kernel.os().perform(X | JPEG_PLOT_SCALED, &mut regs);
    assert!(
        matches!(plotted, Err(Fail::Unwind(_))),
        "the abort at the end, before any copy: {plotted:?}"
    );
}

#[test]
fn a_jpeg_too_large_to_decode_is_short_of_memory_and_its_header_still_read() {
    let mut session = with_area();
    let length = jpeg_at(&mut session, 0x8000, (20_000, 30_000));
    let info = swi(
        &mut session,
        JPEG_INFO,
        [1, AREA + 0x8000, length, 0, 0, 0, 0, 0],
    )
    .expect("read");
    assert_eq!((info.r[2], info.r[3]), (20_000, 30_000));
    assert_eq!(
        swi(
            &mut session,
            JPEG_PLOT_SCALED,
            [AREA + 0x8000, 0, 0, 0, length, 0, 0, 0]
        )
        .err(),
        Some(0x85)
    );
    assert_eq!(
        swi(
            &mut session,
            JPEG_INFO,
            [4, AREA + 0x8000, length, 0, 0, 0, 0, 0]
        )
        .err(),
        Some(0x712),
        "a reserved flag"
    );
}

#[test]
fn a_transformed_plot_into_a_sprite_draws_in_the_sprite_s_pixels() {
    let mut session = with_area();
    make(&mut session, b"e", 4, 2, 28, false);
    make(&mut session, b"d", 8, 8, 28, false);
    for (x, y, colour) in [(0, 0, 5), (3, 0, 9), (0, 1, 17), (3, 1, 33)] {
        put_name(&mut session, NAME, b"e");
        op(&mut session, [USER + 42, AREA, NAME, x, y, colour, 0, 0]).expect("written");
    }
    put_name(&mut session, NAME, b"d");
    op(&mut session, [USER + 60, AREA, NAME, 0, 0, 0, 0, 0]).expect("switched");
    put_name(&mut session, OTHER_NAME, b"e");
    op(&mut session, [USER + 56, AREA, OTHER_NAME, 0, 0, 0, 0, 0]).expect("plotted with no matrix");
    op(&mut session, [60, 0, 0, 0, 0, 0, 0, 0]).expect("back to the screen");
    let pixel = |session: &mut Session, name: &[u8], x: u32, y: u32| {
        put_name(session, NAME, name);
        let regs = op(session, [USER + 41, AREA, NAME, x, y, 0, 0, 0]).expect("read");
        (regs.r[5], regs.r[6])
    };
    for (x, y) in [(0, 0), (3, 0), (0, 1), (3, 1), (1, 1)] {
        assert_eq!(
            pixel(&mut session, b"d", x, y),
            pixel(&mut session, b"e", x, y),
            "pixel {x},{y}"
        );
    }
}

#[test]
fn the_kernel_s_plots_refuse_an_alpha_mask_they_would_use() {
    let mut session = with_area();
    make(&mut session, b"w", 4, 4, 0xB016_80B5, false);
    put_name(&mut session, NAME, b"w");
    op(&mut session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("masked");
    assert_eq!(
        op(&mut session, [USER + 34, AREA, NAME, 0, 0, 8, 0, 0]).err(),
        Some(0x708)
    );
    assert_eq!(
        op(&mut session, [USER + 49, AREA, NAME, 0, 0, 0, 0, 0]).err(),
        Some(0x708)
    );
    assert!(
        op(&mut session, [USER + 34, AREA, NAME, 0, 0, 0, 0, 0]).is_ok(),
        "the colours alone"
    );
    assert!(
        op(&mut session, [USER + 52, AREA, NAME, 0, 0, 8, 0, 0]).is_ok(),
        "SpriteExtend's blend"
    );
}

#[test]
fn a_plot_into_a_mode_doubling_its_pixels_fills_each_pixel_s_whole_field() {
    let mut session = with_area();
    vdu(&mut session, &[22, 4]).expect("mode 4");
    make(&mut session, b"dot", 8, 1, 4, false);
    put_name(&mut session, NAME, b"dot");
    op(&mut session, [USER + 42, AREA, NAME, 0, 0, 1, 0, 0]).expect("pixel 0 set");
    op(&mut session, [USER + 52, AREA, NAME, 0, 0, 0, 0, 0]).expect("drawn scaled");
    let screen = screen_start(&mut session);
    let mut first = [0];
    session
        .kernel
        .os()
        .read_bytes(screen + 255 * 80, &mut first)
        .expect("read");
    assert_eq!(first[0] & 0b11, 0b11, "the pixel's two bits both set");
}

/// Screen rows `bottom..=top` up from the bottom of a mode 28 screen, the
/// top one first.
fn mode_28_rows(session: &mut Session, bottom: u32, top: u32) -> Vec<u8> {
    let screen = screen_start(session);
    let mut bytes = vec![0; ((top - bottom + 1) * 640) as usize];
    session
        .kernel
        .os()
        .read_bytes(screen + (479 - top) * 640, &mut bytes)
        .expect("read");
    bytes
}

/// The graphics window over every column of pixel rows `bottom..=top`.
fn rows_window(bottom: u32, top: u32) -> Vec<u8> {
    let mut sequence = vec![24, 0, 0];
    for unit in [bottom * 2, 1279, top * 2 + 1] {
        sequence.extend_from_slice(&u16::try_from(unit).expect("on screen").to_le_bytes());
    }
    sequence
}

#[test]
fn a_plot_held_to_a_few_rows_draws_them_as_it_draws_them_on_the_whole_screen() {
    let mut session = with_area();
    vdu(&mut session, &[22, 28]).expect("mode 28");
    make(&mut session, b"rows", 8, 23, 28, false);
    put_name(&mut session, NAME, b"rows");
    op(&mut session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("masked");
    for y in 0..23 {
        for x in 0..8 {
            op(
                &mut session,
                [USER + 42, AREA, NAME, x, y, y * 8 + x + 1, 0, 0],
            )
            .expect("set");
        }
        op(&mut session, [USER + 44, AREA, NAME, y % 8, y, 0, 0, 0]).expect("clear");
    }
    let scale = AREA + 0x7200;
    for (i, factor) in [3, 3, 2, 2].into_iter().enumerate() {
        let at = scale + 4 * u32::try_from(i).expect("small");
        session.kernel.os().write_word(at, factor).expect("written");
    }
    let plots = [
        ("blit", [USER + 34, AREA, NAME, 100, 100, 8, 0, 0], 50..=72),
        (
            "scaled",
            [USER + 52, AREA, NAME, 100, 100, 8, scale, 0],
            50..=83,
        ),
        (
            "tiled",
            [USER + 65, AREA, NAME, 100, 100, 8, scale, 0],
            40..=95,
        ),
    ];
    let windows = (45..=90).map(|y| (y, y)).chain([
        (49, 51),
        (55, 60),
        (70, 90),
        (80, 86),
        (83, 84),
        (50, 84),
        (61, 95),
        (40, 95),
    ]);
    for (name, plot, drawn) in plots {
        vdu(&mut session, &[26, 16]).expect("cleared");
        op(&mut session, plot).expect("drawn");
        let whole = mode_28_rows(&mut session, 40, 95);
        for (y, row) in (40..=95).rev().zip(whole.chunks(640)) {
            assert_eq!(
                row.iter().any(|&pixel| pixel != 0),
                drawn.contains(&y),
                "{name} draws on row {y}"
            );
        }
        for (bottom, top) in windows.clone() {
            vdu(&mut session, &[26, 16]).expect("cleared");
            vdu(&mut session, &rows_window(bottom, top)).expect("window");
            op(&mut session, plot).expect("drawn");
            let start = ((95 - top) * 640) as usize;
            assert_eq!(
                mode_28_rows(&mut session, bottom, top),
                whole[start..start + ((top - bottom + 1) * 640) as usize],
                "{name} held to rows {bottom} to {top}"
            );
        }
    }
}

#[test]
fn a_masked_colour_plot_meets_the_colour_s_words_on_lines_off_a_word() {
    let mut session = with_area();
    // Lines of 1281 bytes: each starts a byte on from the one above.
    select(&mut session, &[1, 320, 256, 5, u32::MAX, 6, 1281, u32::MAX]).expect("selected");
    call(
        &mut session,
        SET_COLOUR,
        &[
            tairix_riscos_kernel::swi::os::set_colour::BACKGROUND,
            0x0012_3456,
        ],
    )
    .expect("background");
    make(&mut session, b"masked", 4, 4, DEEP, false);
    put_name(&mut session, NAME, b"masked");
    op(&mut session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("mask made");
    make(&mut session, b"plain", 4, 4, DEEP, false);
    let screen = screen_start(&mut session);
    let mut drawn = Vec::new();
    for name in [b"masked".as_slice(), b"plain"] {
        vdu(&mut session, &[12]).expect("cleared");
        put_name(&mut session, NAME, name);
        op(&mut session, [USER + 49, AREA, NAME, 0, 0, 0, 0, 0]).expect("plotted");
        let mut rows = vec![0; 1281 * 4];
        session
            .kernel
            .os()
            .read_bytes(screen + 1281 * 252, &mut rows)
            .expect("read");
        drawn.push(rows);
    }
    assert!(drawn[1].chunks(1281).all(|row| row[..16] != [0; 16]));
    assert_eq!(drawn[0], drawn[1], "a solid mask covers what no mask does");
}

#[test]
fn a_jpeg_through_a_matrix_takes_its_pixels_as_the_standard_screen_s() {
    let mut session = with_area();
    common::select_depth(&mut session, 5).expect("32 bits a pixel");
    let picture = tairix_image::Picture::rgba(16, 16, vec![0xFF; 16 * 16 * 4]).expect("a picture");
    let options = tairix_image::JpegOptions::new(90, [0, 0, 0]).expect("options");
    let bytes = tairix_image::encode_jpeg(&picture, options).expect("encoded");
    let at = AREA + 0x8000;
    session
        .kernel
        .os()
        .write_bytes(at, &bytes)
        .expect("written");
    let length = u32::try_from(bytes.len()).expect("short");
    let matrix = AREA + 0x7000;
    let screen = screen_start(&mut session);
    for (scale, side) in [(0x1_0000, 16), (0x2_0000, 32)] {
        vdu(&mut session, &[12]).expect("cleared");
        let words = [scale, 0, 0, scale, 100 << 8, 100 << 8];
        common::write_words(&mut session, matrix, &words);
        swi(
            &mut session,
            JPEG_PLOT_TRANSFORMED,
            [at, 0, matrix, length, 0, 0, 0, 0],
        )
        .expect("plotted");
        let mut pixels = vec![0; 640 * 480 * 4];
        session
            .kernel
            .os()
            .read_bytes(screen, &mut pixels)
            .expect("read");
        let drawn = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| **pixel != [0; 4])
            .count();
        assert_eq!(
            drawn,
            side * side,
            "a picture pixel two OS units at {scale:#x}"
        );
    }
}

/// A 32-bit guest module whose service handler answers
/// `Service_ModeExtension` for mode 99 as mode 12, which no mode the drivers
/// fall back to is.
fn mode_99_module() -> Vec<u8> {
    let header = [0, 0, 0, 0x34, 0x60, 0x60, 0, 0, 0, 0, 0, 0, 0x50];
    let handler = [
        0xE331_0050, // TEQ R1, #&50
        0x11A0_F00E, // MOVNE PC, R14
        0xE332_0063, // TEQ R2, #99
        0x11A0_F00E, // MOVNE PC, R14
        0xE28F_4008, // ADR R4, workspace list
        0xE3A0_1000, // MOV R1, #0
        0xE1A0_F00E, // MOV PC, R14
    ];
    let flags = [1];
    let workspace_list = [0, 12, u32::MAX];
    let mut image: Vec<u8> = header
        .iter()
        .chain(&handler)
        .chain(&flags)
        .chain(&workspace_list)
        .flat_map(|w: &u32| w.to_le_bytes())
        .collect();
    image.extend_from_slice(b"Mode99\0\0");
    image
}

#[test]
fn a_sprite_in_a_mode_a_module_describes_is_read_through_that_module() {
    use tairix_riscos_kernel::swi::colour_trans::READ_PALETTE;
    let mut session = with_area();
    insert_module(&mut session, &mode_99_module()).expect("inserted");
    let buffer = 0xB000;
    let mut palettes = Vec::new();
    for (name, mode) in [(b"m12".as_slice(), 12), (b"m99", 99)] {
        make(&mut session, name, 4, 2, mode, true);
        put_name(&mut session, NAME, name);
        op(&mut session, [USER + 42, AREA, NAME, 1, 0, 0x2A, 0x40, 0]).expect("written");
        let regs = op(&mut session, [USER + 41, AREA, NAME, 1, 0, 0, 0, 0]).expect("read");
        assert_eq!((regs.r[5], regs.r[6]), (0xA, 0), "mode {mode}'s four bits");
        let regs = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).expect("read");
        assert_eq!(regs.r[6], mode, "the number kept");
        swi(
            &mut session,
            READ_PALETTE,
            [AREA, NAME, buffer, 0x400, 0, 0, 0, 0],
        )
        .expect("read");
        let mut words = vec![0; 0x400];
        session
            .kernel
            .os()
            .read_bytes(buffer, &mut words)
            .expect("read");
        palettes.push(words);
    }
    assert_eq!(palettes[0], palettes[1], "every entry its pixels name");
}

/// Where a test's hook routine is written, in the slot.
const ROUTINE: u32 = 0xB800;

#[test]
fn a_scaled_plot_reads_the_rows_shown_once_guest_code_has_moved_the_window() {
    use tairix_riscos_kernel::swi::os::WRITE_C;
    let mut session = with_area();
    vdu(&mut session, &[22, 28]).expect("mode 28");
    make(&mut session, b"tall", 8, 64, 28, false);
    put_name(&mut session, NAME, b"tall");
    for y in 0..64 {
        for x in 0..8 {
            op(&mut session, [USER + 42, AREA, NAME, x, y, 7, 0, 0]).expect("set");
        }
    }
    let (hook, slot) = common::palette_v_hook();
    let base = insert_module(&mut session, &hook).expect("inserted");
    common::write_words(
        &mut session,
        ROUTINE,
        &common::once_routine(base + slot, WRITE_C, [26, 0, 0, 0, 0, 0, 0, 0]),
    );
    for (name, reason) in [("scaled", 52), ("tiled", 65)] {
        let translucent = [USER + reason, AREA, NAME, 0, 160, 0x8000, 0, 0];
        vdu(&mut session, &[26, 16]).expect("cleared");
        op(&mut session, translucent).expect("drawn");
        let whole = mode_28_rows(&mut session, 60, 160);
        vdu(&mut session, &[26, 16]).expect("cleared");
        vdu(&mut session, &rows_window(100, 110)).expect("a few rows");
        common::write_words(&mut session, base + slot, &[ROUTINE]);
        op(&mut session, translucent).expect("drawn");
        assert_eq!(
            session.kernel.os().read_word(base + slot).expect("read"),
            0,
            "{name}: the window moved during the plot"
        );
        assert_eq!(
            mode_28_rows(&mut session, 60, 160),
            whole,
            "{name}: every row the moved window shows"
        );
    }
}

/// The bytes of sprite `name`'s image, as many as `length`.
fn image_bytes(session: &mut Session, name: &[u8], length: usize) -> Vec<u8> {
    let at = address(session, name);
    let image = session.kernel.os().read_word(at + 32).expect("its image");
    let mut bytes = vec![0; length];
    session
        .kernel
        .os()
        .read_bytes(at + image, &mut bytes)
        .expect("read");
    bytes
}

#[test]
fn a_plot_draws_where_guest_code_moved_output_and_nowhere_in_another_form() {
    let mut session = with_area();
    vdu(&mut session, &[22, 28]).expect("mode 28");
    make(&mut session, b"tall", 8, 64, 28, false);
    put_name(&mut session, NAME, b"tall");
    for y in 0..64 {
        for x in 0..8 {
            op(&mut session, [USER + 42, AREA, NAME, x, y, 7, 0, 0]).expect("set");
        }
    }
    let (hook, slot) = common::palette_v_hook();
    let base = insert_module(&mut session, &hook).expect("inserted");
    for (target, mode, drawn) in [(&b"same"[..], 28, true), (b"other", 12, false)] {
        make(&mut session, target, 64, 64, mode, false);
        put_name(&mut session, OTHER_NAME, target);
        common::write_words(
            &mut session,
            ROUTINE,
            &common::once_routine(
                base + slot,
                SPRITE_OP,
                [USER + 60, AREA, OTHER_NAME, 0, 0, 0, 0, 0],
            ),
        );
        common::write_words(&mut session, base + slot, &[ROUTINE]);
        vdu(&mut session, &[16]).expect("cleared");
        put_name(&mut session, NAME, b"tall");
        op(&mut session, [USER + 52, AREA, NAME, 0, 0, 0x8000, 0, 0]).expect("drawn");
        op(&mut session, [USER + 60, AREA, 0, 0, 0, 0, 0, 0]).expect("back to the screen");
        let mode = String::from_utf8_lossy(target).into_owned();
        assert_eq!(
            session.kernel.os().read_word(base + slot).expect("read"),
            0,
            "{mode}: output moved during the plot"
        );
        assert!(
            mode_28_rows(&mut session, 0, 63)
                .iter()
                .all(|&pixel| pixel == 0),
            "{mode}: nothing on the screen output moved from"
        );
        assert_eq!(
            image_bytes(&mut session, target, 64 * 4)
                .iter()
                .any(|&byte| byte != 0),
            drawn,
            "{mode}: drawn into a sprite of the screen's form alone"
        );
    }
}

/// The colours a transfer function recording each it is given was given by
/// a plot through the colour mapping descriptor it is the function of, of
/// sprite `name` with scale block `scale` and action `action`.
fn mapped_calls(session: &mut Session, name: &[u8], scale: u32, action: u32) -> Vec<u32> {
    const PLACE: u32 = 0xBC00;
    const DESCRIPTOR: u32 = 0xBC10;
    const SEEN: u32 = 0xBD00;
    let recording = [
        0xE92D_4006, // STMFD R13!, {R1, R2, R14}
        0xE59F_100C, // LDR R1, place
        0xE591_2000, // LDR R2, [R1]
        0xE482_0004, // STR R0, [R2], #4
        0xE581_2000, // STR R2, [R1]
        0xE8BD_8006, // LDMFD R13!, {R1, R2, PC}
        PLACE,
    ];
    common::write_words(session, ROUTINE, &recording);
    common::write_words(session, DESCRIPTOR, &[0, ROUTINE]);
    common::write_words(session, PLACE, &[SEEN]);
    put_name(session, NAME, name);
    op(
        session,
        [
            USER + 52,
            AREA,
            NAME,
            0,
            0,
            0x80 | action,
            scale,
            DESCRIPTOR,
        ],
    )
    .expect("drawn");
    let end = session.kernel.os().read_word(PLACE).expect("the place");
    let mut seen = vec![0; ((end - SEEN) / 4) as usize];
    session
        .kernel
        .os()
        .read_words(SEEN, &mut seen)
        .expect("the colours");
    seen
}

#[test]
fn a_plot_whose_colour_mapping_moves_output_draws_nothing_more() {
    const DESCRIPTOR: u32 = 0xBC10;
    let mut session = with_area();
    vdu(&mut session, &[22, 28]).expect("mode 28");
    // A sprite of direct colour, whose every pixel the mapping is given in
    // turn.
    make(&mut session, b"tall", 8, 64, DEEP, false);
    let at = address(&mut session, b"tall");
    let image = at + session.kernel.os().read_word(at + 32).expect("its offset");
    common::write_words(&mut session, image, &[0x00FF_FFFF; 8 * 64]);
    make(&mut session, b"other", 64, 64, 12, false);
    put_name(&mut session, OTHER_NAME, b"other");
    // The mapping gives each colour back as it was given, having moved
    // output into a sprite of another form.
    common::write_words(
        &mut session,
        ROUTINE,
        &common::once_routine(
            DESCRIPTOR,
            SPRITE_OP,
            [USER + 60, AREA, OTHER_NAME, 0, 0, 0, 0, 0],
        ),
    );
    common::write_words(&mut session, DESCRIPTOR, &[0, ROUTINE]);
    vdu(&mut session, &[16]).expect("cleared");
    put_name(&mut session, NAME, b"tall");
    op(
        &mut session,
        [USER + 52, AREA, NAME, 0, 0, 0x80, 0, DESCRIPTOR],
    )
    .expect("drawn");
    op(&mut session, [USER + 60, AREA, 0, 0, 0, 0, 0, 0]).expect("back to the screen");
    assert!(
        mode_28_rows(&mut session, 0, 63)
            .iter()
            .all(|&pixel| pixel == 0),
        "nothing on the screen output moved from"
    );
    assert!(
        image_bytes(&mut session, b"other", 64 * 4)
            .iter()
            .all(|&byte| byte == 0),
        "nor in the sprite of another form"
    );
}

#[test]
fn a_colour_mapping_is_given_each_source_pixel_as_genuine_risc_os_gives_it() {
    // As probes 144 to 146 saw RISC OS 5.30 call one: each pixel, its spare
    // byte dropped, the bottom row first; each source pixel once on every
    // row of the destination it reaches; a masked one not at all.
    const SCALE: u32 = 0xBE00;
    let mut session = with_area();
    vdu(&mut session, &[22, 28]).expect("mode 28");
    make(&mut session, b"rep", 8, 1, DEEP, false);
    make(&mut session, b"sq", 2, 2, DEEP, false);
    make(&mut session, b"mk", 4, 1, DEEP, false);
    put_name(&mut session, NAME, b"mk");
    op(&mut session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("a mask");
    let image = |s: &mut Session, name: &[u8]| {
        let at = address(s, name);
        let offsets = [32, 36].map(|o| s.kernel.os().read_word(at + o).expect("its offsets"));
        offsets.map(|offset| at + offset)
    };
    let [rep, _] = image(&mut session, b"rep");
    let (a, b, c) = (0x0010_2030, 0x0040_5060, 0x0070_8090);
    common::write_words(&mut session, rep, &[a, b, a, b, c, a, 0xFF10_2030, a]);
    let [sq, _] = image(&mut session, b"sq");
    common::write_words(&mut session, sq, &[0x11, 0x22, 0x33, 0x44]);
    let [mk, mask] = image(&mut session, b"mk");
    common::write_words(&mut session, mk, &[0x55, 0x66, 0x77, 0x88]);
    common::write_words(&mut session, mask, &[0b1101]);
    common::write_words(&mut session, SCALE, &[2, 2, 1, 1]);
    let word = |pixel: u32| pixel << 8;
    assert_eq!(
        mapped_calls(&mut session, b"rep", 0, 0),
        [a, b, a, b, c, a, a, a].map(word),
        "every pixel, its spare byte dropped"
    );
    assert_eq!(
        mapped_calls(&mut session, b"sq", 0, 0),
        [0x33, 0x44, 0x11, 0x22].map(word),
        "the bottom row first"
    );
    assert_eq!(
        mapped_calls(&mut session, b"sq", SCALE, 0),
        [0x33, 0x44, 0x33, 0x44, 0x11, 0x22, 0x11, 0x22].map(word),
        "doubled: once a row, once across"
    );
    assert_eq!(
        mapped_calls(&mut session, b"mk", 0, 8),
        [0x55, 0x77, 0x88].map(word),
        "the masked pixel skipped"
    );
}

#[test]
fn a_column_inserted_into_a_sprite_of_no_width_keeps_its_image_where_it_starts() {
    let mut session = with_area();
    make(&mut session, b"bare", 0, 3, 28, false);
    put_name(&mut session, NAME, b"bare");
    op(&mut session, [USER + 45, AREA, NAME, 0, 0, 0, 0, 0]).expect("a column");
    let at = address(&mut session, b"bare");
    assert_eq!(header(&mut session, at), [0x38, 0, 2, 0, 7, 0x2C, 0x2C, 28]);
    op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).expect("the area verified");
}

/// A session whose area holds sprite `a` in mode 28, `b` in mode 99 and a
/// larger `c` after them, a hook on `Service_ModeExtension` inserted ahead of
/// the module describing mode 99, and the address of the hook's slot.
fn hooked_mode_99() -> (Session, u32) {
    let mut session = with_area();
    let (hook, slot) = common::service_hook(tairix_riscos_kernel::service::MODE_EXTENSION);
    let base = insert_module(&mut session, &hook).expect("inserted");
    insert_module(&mut session, &mode_99_module()).expect("inserted");
    make(&mut session, b"a", 8, 8, 28, false);
    make(&mut session, b"b", 8, 8, 99, true);
    make(&mut session, b"c", 64, 64, 28, false);
    (session, base + slot)
}

#[test]
fn a_sprite_a_module_moves_while_its_mode_is_asked_is_not_changed_where_it_was() {
    let (mut session, slot) = hooked_mode_99();
    put_name(&mut session, OTHER_NAME, b"a");
    common::write_words(
        &mut session,
        ROUTINE,
        &common::once_routine(
            slot,
            SPRITE_OP,
            [USER + 25, AREA, OTHER_NAME, 0, 0, 0, 0, 0],
        ),
    );
    common::write_words(&mut session, slot, &[ROUTINE]);
    put_name(&mut session, NAME, b"b");
    assert_eq!(
        op(&mut session, [USER + 57, AREA, NAME, 0, 2, 0, 0, 0]).err(),
        Some(0x71E),
        "rows opened where b no longer is"
    );
    assert_eq!(
        session.kernel.os().read_word(slot).expect("read"),
        0,
        "a deleted"
    );
    op(&mut session, [USER + 17, AREA, 0, 0, 0, 0, 0, 0]).expect("the area verified");
    let info = op(&mut session, [USER + 40, AREA, NAME, 0, 0, 0, 0, 0]).expect("b found");
    assert_eq!((info.r[3], info.r[4]), (8, 8), "b as it was");
}

#[test]
fn a_palette_a_module_removes_while_its_mode_is_asked_is_not_written_over_the_image() {
    use tairix_riscos_kernel::swi::colour_trans::WRITE_PALETTE;
    let (mut session, slot) = hooked_mode_99();
    put_name(&mut session, OTHER_NAME, b"b");
    common::write_words(
        &mut session,
        ROUTINE,
        &common::once_routine(
            slot,
            SPRITE_OP,
            [USER + 37, AREA, OTHER_NAME, 0, 0, 0, 0, 0],
        ),
    );
    let at = address(&mut session, b"b");
    let image = |session: &mut Session| {
        let mut bytes = vec![0u8; 0x200];
        session
            .kernel
            .os()
            .read_bytes(at, &mut bytes)
            .expect("read");
        bytes
    };
    common::write_words(&mut session, slot, &[ROUTINE]);
    let words = AREA + 0x9000;
    common::write_words(&mut session, words, &[0x1122_3300; 16]);
    put_name(&mut session, NAME, b"b");
    let refused = swi(
        &mut session,
        WRITE_PALETTE,
        [AREA, NAME, words, 0, 0, 0, 0, 0],
    );
    assert_eq!(
        session.kernel.os().read_word(slot).expect("read"),
        0,
        "the palette removed"
    );
    let after = image(&mut session);
    assert_eq!(
        refused.err(),
        Some(0xA08),
        "a palette short of the mode's colours"
    );
    assert!(
        !after
            .windows(4)
            .any(|word| word == 0x1122_3300u32.to_le_bytes()),
        "no colour written over the image or past it"
    );
}

#[test]
fn a_sprite_in_a_mode_a_module_describes_shows_as_that_mode() {
    use tairix_riscos_kernel::swi::os::READ_MODE_VARIABLE;
    let mut session = with_area();
    insert_module(&mut session, &mode_99_module()).expect("inserted");
    make(&mut session, b"m99", 8, 8, 99, true);
    put_name(&mut session, NAME, b"m99");
    op(&mut session, [USER + 60, AREA, NAME, 0, 0, 0, 0, 0]).expect("output switched to it");
    let mut read = |variable: u32| {
        swi(
            &mut session,
            READ_MODE_VARIABLE,
            [u32::MAX, variable, 0, 0, 0, 0, 0, 0],
        )
        .expect("read")
        .r[2]
    };
    let (x_eig, y_eig, n_colour) = (read(X_EIG), read(Y_EIG), read(N_COLOUR));
    op(&mut session, [USER + 60, AREA, 0, 0, 0, 0, 0, 0]).expect("back to the screen");
    assert_eq!(
        (x_eig, y_eig, n_colour),
        (1, 2, 15),
        "mode 12's, as the module says"
    );
}

/// The reference case genuine RISC OS 5.30 set the pointer from sprites in
/// (`tests/riscos5/screens.txt`), and the answers it recorded: for each
/// sprite, the pointer image's top left `GraphicsV` was given and its shape.
const POINTER_CASE: &str = "pointer_active_point_of_a_masked_sprite";
const DRAWN: &str = include_str!("riscos5/drawn.txt");
/// Where the case's `OS_Word` 21,3 put the mouse, (640, 480), in mode 28's
/// pixels from the top left.
const MOUSE: (i64, i64) = (320, 239);
/// The pixels across of every shape `GraphicsV` was given, the image at the
/// right of each row.
const GIVEN_ACROSS: u32 = 32;
/// Where the test keeps the scale factors R6 names.
const FACTORS_AT: u32 = 0x9200;
/// Where the test keeps the translation table R7 names.
const TABLE_AT: u32 = 0x9280;
/// A new-format sprite's mode word: four colours at 90 dpi each way.
const NEW_FOUR_COLOURS: u32 = 0x1016_80B5;
/// The same with a mask of eight bits of alpha a pixel.
const ALPHA_FOUR_COLOURS: u32 = NEW_FOUR_COLOURS | 1 << 31;

const DOUBLE: [u32; 4] = [2, 2, 1, 1];
const HALF: [u32; 4] = [1, 1, 2, 2];
/// Four colours turned each into the next but colour 0.
const ROTATE: &[u8] = &[0, 2, 3, 1];
/// Sixteen colours turned each into its low two bits.
const LOW_BITS: &[u8] = &[0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3];

/// A sprite's image as the case made it: each pixel painted the colour the
/// function gives its column and its row from the bottom, or its bytes poked
/// by offset.
#[derive(Clone, Copy)]
enum Image {
    Painted(fn(u32, u32) -> u32),
    Poked(fn(u32) -> Option<u8>),
}

/// A sprite's mask as the case made it: the pixels it makes clear, from the
/// top left, or an alpha mask with one byte at an offset set.
#[derive(Clone, Copy)]
enum Mask {
    Clear(fn(u32, u32) -> bool),
    Alpha(Option<(u32, u8)>),
}

/// A sprite the case set the pointer from, made as its procedures make it.
struct PointerSprite {
    name: &'static str,
    /// A mode number, or a new-format sprite's mode word.
    mode: u32,
    size: (u32, u32),
    image: Image,
    mask: Option<Mask>,
    /// Whether its rows begin two bits into their first word.
    wastage: bool,
    /// R6's factors, across then down multiplied and then divided; none for
    /// an R6 of nought.
    factors: Option<[u32; 4]>,
    /// R7's translation table; none for an R7 of nought.
    table: Option<&'static [u8]>,
    /// The factors the eigen factors of its mode and the screen's give with
    /// no R6, where they are not one to one.
    eig: Option<[u32; 4]>,
    /// R4 and R5.
    asked: (u32, u32),
}

const fn sprite(
    name: &'static str,
    mode: u32,
    size: (u32, u32),
    asked: (u32, u32),
) -> PointerSprite {
    PointerSprite {
        name,
        mode,
        size,
        image: Image::Painted(colour_one),
        mask: None,
        wastage: false,
        factors: None,
        table: None,
        eig: None,
        asked,
    }
}

impl PointerSprite {
    const fn masked(self, clear: fn(u32, u32) -> bool) -> Self {
        Self {
            mask: Some(Mask::Clear(clear)),
            ..self
        }
    }

    const fn alpha(self, poke: Option<(u32, u8)>) -> Self {
        Self {
            mask: Some(Mask::Alpha(poke)),
            ..self
        }
    }

    const fn painted(self, colour: fn(u32, u32) -> u32) -> Self {
        Self {
            image: Image::Painted(colour),
            ..self
        }
    }

    const fn poked(self, bytes: fn(u32) -> Option<u8>) -> Self {
        Self {
            image: Image::Poked(bytes),
            ..self
        }
    }

    const fn wasted(self) -> Self {
        Self {
            wastage: true,
            ..self
        }
    }

    const fn scaled(self, factors: [u32; 4]) -> Self {
        Self {
            factors: Some(factors),
            ..self
        }
    }

    const fn eig_scaled(self, eig: [u32; 4]) -> Self {
        Self {
            eig: Some(eig),
            ..self
        }
    }

    const fn translated(self, table: &'static [u8]) -> Self {
        Self {
            table: Some(table),
            ..self
        }
    }

    /// The pixels across of the image it is scaled to, cut to the pointer's
    /// width.
    fn scaled_across(&self) -> u32 {
        let across = self
            .factors
            .or(self.eig)
            .map_or(self.size.0, |[mul, _, div, _]| self.size.0 * mul / div);
        across.min(GIVEN_ACROSS)
    }
}

fn colour_one(_: u32, _: u32) -> u32 {
    1
}

/// Colour 1 but the pixel three across and two up of four rows, which the
/// case paints colour 0.
fn nought_at_three_one(x: u32, up: u32) -> u32 {
    u32::from((x, up) != (3, 2))
}

fn gradient(x: u32, up: u32) -> u32 {
    (x + up) % 4
}

fn nowhere(_: u32, _: u32) -> bool {
    false
}

fn top_left(x: u32, y: u32) -> bool {
    (x, y) == (0, 0)
}

fn three_one(x: u32, y: u32) -> bool {
    (x, y) == (3, 1)
}

fn two_nought(x: u32, y: u32) -> bool {
    (x, y) == (2, 0)
}

fn top_rows(x: u32, y: u32) -> bool {
    y < 3 || (y == 3 && x < 5)
}

fn top_row(x: u32, y: u32) -> bool {
    y == 0 || (y == 1 && x == 0)
}

/// Clear pixels a row-major, a column-major and a corner reading take apart.
fn five_nought_and_nought_two(x: u32, y: u32) -> bool {
    (x, y) == (5, 0) || (x, y) == (0, 2)
}

fn six_one_and_two_three(x: u32, y: u32) -> bool {
    (x, y) == (6, 1) || (x, y) == (2, 3)
}

/// Two rows of one bit a pixel, alternate pixels set.
fn alternate_bits(offset: u32) -> Option<u8> {
    match offset {
        0 => Some(0xAA),
        4 => Some(0x55),
        _ => None,
    }
}

/// One row of four bits a pixel, colours 0 to 15 in turn.
fn sixteen_colours(offset: u32) -> Option<u8> {
    u8::try_from(offset)
        .ok()
        .filter(|&offset| offset < 8)
        .map(|offset| (2 * offset) | ((2 * offset + 1) << 4))
}

/// Eight rows of 32 pixels of eight bits, colours 0 to 255 in turn.
fn every_colour(offset: u32) -> Option<u8> {
    u8::try_from(offset).ok()
}

/// In the order the case set them: a sprite genuine RISC OS left the
/// pointer unchanged for is checked against the last one it took.
const POINTER_SPRITES: &[PointerSprite] = &[
    sprite("u", 26, (16, 16), (2, 1)),
    sprite("v", 26, (16, 16), (4, 3)),
    sprite("m", 26, (16, 16), (2, 1)).masked(top_rows),
    sprite("m2", 26, (16, 16), (4, 3)).masked(top_rows),
    sprite("m3", 26, (16, 16), (0, 0)).masked(top_rows),
    sprite("s", 26, (16, 16), (2, 1)).masked(nowhere),
    sprite("t", 26, (8, 4), (2, 1)).masked(top_row),
    sprite("w4", 26, (4, 4), (2, 1)).masked(top_left),
    sprite("w8", 26, (8, 4), (2, 1)).masked(top_left),
    sprite("w12", 26, (12, 4), (2, 1)).masked(top_left),
    sprite("w16", 26, (16, 4), (2, 1)).masked(top_left),
    sprite("w20", 26, (20, 4), (2, 1)).masked(top_left),
    sprite("w24", 26, (24, 4), (2, 1)).masked(top_left),
    sprite("w32", 26, (32, 4), (2, 1)).masked(top_left),
    sprite("p70", 26, (8, 4), (2, 1)).masked(|x, y| (x, y) == (7, 0)),
    sprite("p03", 26, (8, 4), (2, 1)).masked(|x, y| (x, y) == (0, 3)),
    sprite("p73", 26, (8, 4), (2, 1)).masked(|x, y| (x, y) == (7, 3)),
    sprite("p31", 26, (8, 4), (2, 1)).masked(three_one),
    sprite("h1", 26, (8, 1), (2, 1)).masked(top_left),
    sprite("h2", 26, (8, 2), (2, 1)).masked(top_left),
    sprite("h7", 26, (8, 7), (2, 1)).masked(top_left),
    sprite("a52", 26, (8, 4), (5, 2)).masked(top_left),
    sprite("a00", 26, (8, 4), (0, 0)).masked(top_left),
    sprite("d1", 25, (8, 4), (2, 1)).masked(top_left),
    sprite("d4", 27, (8, 4), (2, 1)).masked(top_left),
    sprite("j4", 26, (4, 4), (2, 1)),
    sprite("j8", 26, (8, 4), (2, 1)),
    sprite("j20", 26, (20, 4), (2, 1)),
    sprite("j32", 26, (32, 4), (2, 1)),
    sprite("q8", 26, (8, 4), (2, 1)).masked(nowhere),
    sprite("z31", 26, (8, 4), (2, 1)).painted(nought_at_three_one),
    sprite("y31", 26, (8, 4), (2, 1))
        .painted(nought_at_three_one)
        .masked(nowhere),
    sprite("su", 26, (8, 4), (3, 1)).scaled(DOUBLE),
    sprite("sc", 26, (8, 4), (2, 1))
        .masked(three_one)
        .scaled(DOUBLE),
    sprite("n0", NEW_FOUR_COLOURS, (8, 4), (2, 1)).masked(nowhere),
    sprite("n31", NEW_FOUR_COLOURS, (8, 4), (2, 1)).masked(three_one),
    sprite("lu", 26, (8, 4), (2, 1)).wasted(),
    sprite("l0", 26, (8, 4), (2, 1)).wasted().masked(nowhere),
    sprite("l31", 26, (8, 4), (2, 1)).wasted().masked(three_one),
    sprite("c1", 25, (8, 2), (0, 0)).poked(alternate_bits),
    sprite("c4", 27, (16, 1), (0, 0)).poked(sixteen_colours),
    sprite("c8", 28, (32, 8), (0, 0)).poked(every_colour),
    sprite("hs", 26, (8, 4), (3, 1)).scaled(HALF),
    sprite("hc", 26, (8, 4), (2, 1))
        .masked(three_one)
        .scaled(HALF),
    sprite("hd", 26, (8, 4), (2, 1))
        .masked(two_nought)
        .scaled(HALF),
    sprite("w6", 26, (6, 4), (2, 1)).masked(three_one),
    sprite("w6u", 26, (6, 4), (2, 1)),
    sprite("aa0", ALPHA_FOUR_COLOURS, (8, 4), (2, 1)).alpha(None),
    sprite("aa31", ALPHA_FOUR_COLOURS, (8, 4), (2, 1)).alpha(Some((11, 0))),
    sprite("ah31", ALPHA_FOUR_COLOURS, (8, 4), (2, 1)).alpha(Some((11, 128))),
    sprite("hd2", 26, (8, 4), (6, 3))
        .masked(two_nought)
        .scaled(HALF),
    sprite("g32", 26, (8, 4), (5, 3))
        .painted(gradient)
        .scaled([3, 3, 2, 2]),
    sprite("g12", 26, (8, 4), (5, 3))
        .painted(gradient)
        .scaled(HALF),
    sprite("g23", 26, (8, 4), (5, 3))
        .painted(gradient)
        .scaled([2, 2, 3, 3]),
    sprite("f23a", 26, (6, 3), (2, 1))
        .painted(gradient)
        .scaled([2, 2, 3, 3]),
    sprite("f34", 26, (8, 4), (2, 1))
        .painted(gradient)
        .scaled([3, 3, 4, 4]),
    sprite("f35", 26, (8, 4), (2, 1))
        .painted(gradient)
        .scaled([3, 3, 5, 5]),
    sprite("f53", 26, (8, 4), (2, 1))
        .painted(gradient)
        .scaled([5, 5, 3, 3]),
    sprite("f2x", 26, (8, 4), (2, 1))
        .painted(gradient)
        .scaled([2, 1, 1, 1]),
    sprite("f23y", 26, (8, 3), (2, 1))
        .painted(gradient)
        .scaled([1, 2, 1, 3]),
    sprite("o1", 26, (8, 4), (7, 3)),
    sprite("o2", 26, (8, 4), (8, 1)),
    sprite("o3", 26, (8, 4), (2, 4)),
    sprite("o4", 26, (8, 4), (9, 9)).masked(three_one),
    sprite("o5", 26, (8, 4), (40, 1)),
    sprite("o6", 26, (6, 4), (6, 1)),
    sprite("so1", 26, (8, 4), (2, 1)).masked(five_nought_and_nought_two),
    sprite("so2", 26, (8, 4), (2, 1)).masked(six_one_and_two_three),
    sprite("cu31", 26, (40, 4), (31, 1)),
    sprite("cu35", 26, (40, 4), (35, 1)),
    sprite("ei", 1, (8, 4), (3, 1)).eig_scaled(DOUBLE),
    sprite("tb31", 26, (8, 4), (2, 1))
        .masked(three_one)
        .translated(ROTATE),
    sprite("tc4", 27, (16, 1), (0, 0))
        .poked(sixteen_colours)
        .translated(LOW_BITS),
];

/// What `GraphicsV` was given for one sprite: the pointer image's top left in
/// screen pixels, its shape block's first word (all ones where it was given
/// no new shape), and the words of its image; and the bytes of the sprite's
/// mask where the case read them.
#[derive(Default)]
struct Given {
    at: (i64, i64),
    shape: u32,
    words: Vec<u32>,
    mask: Option<u32>,
}

/// What the case recorded `GraphicsV` was given, by the sprite's name.
fn recorded_pointers() -> std::collections::HashMap<String, Given> {
    let answers = tairix_riscos_vdu::corpus::parse_answers(DRAWN).expect("the answers");
    let case = answers
        .iter()
        .find(|answer| answer.name == POINTER_CASE)
        .expect("the case recorded");
    let mut given: std::collections::HashMap<String, Given> = std::collections::HashMap::new();
    for line in &case.recorded.lines {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [name, field, value] = words[..] else {
            continue;
        };
        let value = u32::from_str_radix(value, 16).expect("hexadecimal");
        if name == "ptr" {
            assert_eq!(value, u32::MAX, "{field}: the pointer set without an error");
            continue;
        }
        let entry = given.entry(name.to_string()).or_default();
        match field {
            "x" => entry.at.0 = i64::from(value.cast_signed()),
            "y" => entry.at.1 = i64::from(value.cast_signed()),
            "shape" => entry.shape = value,
            "mask" => entry.mask = Some(value),
            _ => {
                if let Some(index) = field.strip_prefix('d') {
                    let index: usize = index.parse().expect("an image word's index");
                    assert_eq!(index, entry.words.len(), "{name}: image words in order");
                    entry.words.push(value);
                }
            }
        }
    }
    given
}

/// Makes sprite `k` as the case's procedures made `sprite`, answering its
/// mask's bytes.
fn make_pointer_sprite(session: &mut Session, sprite: &PointerSprite) -> u32 {
    put_name(session, NAME, b"k");
    let _ = op(session, [USER + 25, AREA, NAME, 0, 0, 0, 0, 0]);
    let (width, height) = sprite.size;
    make(session, b"k", width, height, sprite.mode, false);
    if sprite.wastage {
        let at = address(session, b"k");
        common::write_words(session, at + 24, &[2, 17]);
    }
    match sprite.image {
        Image::Painted(colour) => {
            for up in 0..height {
                for column in 0..width {
                    let colour = colour(column, up);
                    op(session, [USER + 42, AREA, NAME, column, up, colour, 0, 0])
                        .expect("painted");
                }
            }
        }
        Image::Poked(byte) => {
            let at = address(session, b"k");
            let mut os = session.kernel.os();
            let image = at + os.read_word(at + 32).expect("its image");
            for offset in 0..256 {
                if let Some(byte) = byte(offset) {
                    os.write_byte(image + offset, byte).expect("poked");
                }
            }
        }
    }
    if let Some(mask) = sprite.mask {
        op(session, [USER + 29, AREA, NAME, 0, 0, 0, 0, 0]).expect("masked");
        match mask {
            Mask::Clear(clear) => {
                for row in 0..height {
                    for column in 0..width {
                        if clear(column, row) {
                            let up = height - 1 - row;
                            op(session, [USER + 44, AREA, NAME, column, up, 0, 0, 0])
                                .expect("cleared");
                        }
                    }
                }
            }
            Mask::Alpha(poke) => {
                if let Some((offset, alpha)) = poke {
                    let at = address(session, b"k");
                    let mut os = session.kernel.os();
                    let mask = at + os.read_word(at + 36).expect("its mask");
                    os.write_byte(mask + offset, alpha).expect("poked");
                }
            }
        }
    }
    let at = address(session, b"k");
    let [size, .., mask, _] = header(session, at);
    size - mask
}

/// A pointer as the test reads it back: its size, active point and pixels.
#[derive(Debug, PartialEq)]
struct Seen {
    width: u32,
    height: u32,
    active: (u32, u32),
    pixels: Vec<u8>,
}

/// Each sprite makes the pointer genuine RISC OS 5.30 gave `GraphicsV`: the
/// same pixels, and the same active point, the mouse less the image's top
/// left; and one genuine RISC OS defined no shape for leaves the pointer as
/// the last made it.
#[test]
fn each_pointer_shape_is_the_one_genuine_risc_os_5_gave() {
    let recorded = recorded_pointers();
    let mut session = with_area();
    common::select_depth(&mut session, 3).expect("256 colours, as the case's mode 28");
    let mut pixels = Vec::new();
    let mut last: Option<Seen> = None;
    for sprite in POINTER_SPRITES {
        let name = sprite.name;
        let given = recorded
            .get(name)
            .unwrap_or_else(|| panic!("{name}: recorded"));
        let mask_bytes = make_pointer_sprite(&mut session, sprite);
        if let Some(bytes) = given.mask {
            assert_eq!(mask_bytes, bytes, "{name}: the mask's bytes");
        }
        let (x, y) = sprite.asked;
        let factors = sprite.factors.map_or(0, |factors| {
            common::write_words(&mut session, FACTORS_AT, &factors);
            FACTORS_AT
        });
        let table = sprite.table.map_or(0, |table| {
            session
                .kernel
                .os()
                .write_bytes(TABLE_AT, table)
                .expect("written");
            TABLE_AT
        });
        op(
            &mut session,
            [USER + 36, AREA, NAME, 0x21, x, y, factors, table],
        )
        .expect("the pointer set");
        let view = tairix_riscos_vdu::display::pointer(&mut session.kernel.os(), &mut pixels)
            .expect("read")
            .expect("a pointer");
        let seen = Seen {
            width: view.width,
            height: view.height,
            active: view.active,
            pixels: pixels.clone(),
        };
        if given.shape == u32::MAX {
            assert_eq!(
                Some(&seen),
                last.as_ref(),
                "{name}: the pointer left as it was"
            );
            continue;
        }
        assert_given(name, given, &seen, sprite.scaled_across());
        last = Some(seen);
    }
    assert_selection_outlives_a_refused_shape(&mut session, &recorded, &mut pixels);
}

/// Genuine RISC OS 5 answered `OS_Byte` 106 with &2 after an unlinked &81
/// and a shape set into shape 2, and left &81 where R3 kept the selection.
#[test]
fn a_shape_set_from_a_sprite_selects_it_linked_to_the_mouse_as_os_byte_106_would() {
    const UNLINKED_SHAPE_1: u32 = 0x81;
    const KEEP_SELECTION: u32 = 0x40;
    let mut session = with_area();
    make_pointer_sprite(&mut session, &sprite("k", 26, (4, 4), (0, 0)));
    let programmed = |session: &mut Session| {
        tairix_riscos_vdu::hardware::counts(&mut session.kernel.os())
            .expect("the drivers")
            .pointer
    };
    let selection = |session: &mut Session| {
        let old = swi(session, BYTE, [106, 0, 0, 0, 0, 0, 0, 0])
            .expect("read")
            .r[1];
        swi(session, BYTE, [106, old, 0, 0, 0, 0, 0, 0]).expect("put back");
        old
    };
    swi(
        &mut session,
        BYTE,
        [106, UNLINKED_SHAPE_1, 0, 0, 0, 0, 0, 0],
    )
    .expect("unlinked");
    let before = programmed(&mut session);
    op(&mut session, [USER + 36, AREA, NAME, 2, 0, 0, 0, 0]).expect("shape 2 set");
    assert_eq!(
        programmed(&mut session).wrapping_sub(before),
        2,
        "the shape defined and selected, each told to the video hardware"
    );
    assert_eq!(selection(&mut session), 2, "shape 2, following the mouse");
    swi(
        &mut session,
        BYTE,
        [106, UNLINKED_SHAPE_1, 0, 0, 0, 0, 0, 0],
    )
    .expect("unlinked");
    op(
        &mut session,
        [USER + 36, AREA, NAME, KEEP_SELECTION | 2, 0, 0, 0, 0],
    )
    .expect("shape 2 set, kept unselected");
    assert_eq!(
        selection(&mut session),
        UNLINKED_SHAPE_1,
        "the selection kept"
    );
}

/// Genuine RISC OS's shape `given`, its image `across` pixels wide, is the
/// pointer the test `seen`: the same rows and pixels, the active point the
/// mouse less the image's top left.
fn assert_given(name: &str, given: &Given, seen: &Seen, across: u32) {
    let given_bytes = GIVEN_ACROSS / 4;
    assert_eq!(
        (given.shape & 0xFF, (given.shape >> 8) & 0xFF),
        (given_bytes, seen.height),
        "{name}: the shape's bytes across and rows"
    );
    let left = GIVEN_ACROSS - across;
    let active = (i64::from(seen.active.0), i64::from(seen.active.1));
    assert_eq!(
        active,
        (
            MOUSE.0 - (given.at.0 + i64::from(left)),
            MOUSE.1 - given.at.1
        ),
        "{name}: the active point"
    );
    let image: Vec<u8> = given
        .words
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    for row in 0..seen.height {
        for column in 0..GIVEN_ACROSS {
            let byte = image[(row * given_bytes + column / 4) as usize];
            let genuine = (byte >> (2 * (column % 4))) & 3;
            let ours = column
                .checked_sub(left)
                .map_or(0, |i| seen.pixels[(row * seen.width + i) as usize]);
            assert_eq!(ours, genuine, "{name}: pixel {column} of row {row}");
        }
        for i in across..seen.width {
            assert_eq!(
                seen.pixels[(row * seen.width + i) as usize],
                0,
                "{name}: padding"
            );
        }
    }
}

/// R3's selection stands where its shape is refused: the case defines shape
/// 2, selects shape 1, then asks for shape 2 from a sprite whose active point
/// lies outside it, and genuine RISC OS showed shape 2 as first defined.
fn assert_selection_outlives_a_refused_shape(
    session: &mut Session,
    recorded: &std::collections::HashMap<String, Given>,
    pixels: &mut Vec<u8>,
) {
    const SHAPE_2_SELECTED: u32 = 0x22;
    let given = recorded.get("sel").expect("sel: recorded");
    let two = sprite("two", 26, (4, 4), (0, 0));
    make_pointer_sprite(session, &two);
    op(
        session,
        [USER + 36, AREA, NAME, SHAPE_2_SELECTED, 0, 0, 0, 0],
    )
    .expect("shape 2 set");
    swi(session, BYTE, [106, 1, 0, 0, 0, 0, 0, 0]).expect("shape 1 selected");
    make_pointer_sprite(session, &sprite("k", 26, (8, 4), (9, 9)));
    op(
        session,
        [USER + 36, AREA, NAME, SHAPE_2_SELECTED, 9, 9, 0, 0],
    )
    .expect("asked");
    let view = tairix_riscos_vdu::display::pointer(&mut session.kernel.os(), pixels)
        .expect("read")
        .expect("a pointer");
    let seen = Seen {
        width: view.width,
        height: view.height,
        active: view.active,
        pixels: pixels.clone(),
    };
    assert_given("sel", given, &seen, two.scaled_across());
}

#[test]
fn a_sprite_file_of_no_sprite_is_refused_by_a_load_and_a_merge() {
    // Its count nought, its first sprite and free space straight after it.
    let none: Vec<u8> = [0u32, 16, 16]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let mut session = with_files(&[("None", &none)]);
    put_name(&mut session, NAME, b"HostFS:$.None\0");
    for reason in [USER | 0x0A, USER | 0x0B] {
        session
            .kernel
            .os()
            .write_words(AREA, &[AREA_BYTES, 0, 16, 16])
            .expect("an empty area");
        assert_eq!(
            op(&mut session, [reason, AREA, NAME, 0, 0, 0, 0, 0]).map(drop),
            Err(0x700),
            "{reason:#X}"
        );
        assert_eq!(block(&mut session), [AREA_BYTES, 0, 16, 16], "{reason:#X}");
    }
}
