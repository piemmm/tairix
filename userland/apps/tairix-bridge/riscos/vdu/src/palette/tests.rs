use super::*;
use crate::mode::Format;

fn numbered(n: u32) -> Format {
    Format::numbered(tairix_vdu::mode::numbered(n).expect("a mode"))
}

#[test]
fn each_depth_starts_with_its_default_colours_held_bare() {
    let sixteen = Palette::for_mode(&numbered(12));
    assert_eq!(sixteen.entries[1], [0x0000_FF00; 2], "red");
    assert_eq!(
        sixteen.entries[9],
        [0x0000_FF00, 0xFFFF_0000],
        "red and cyan flashing"
    );
    let teletext = Palette::for_mode(&numbered(7));
    assert_eq!(teletext.entries[9], [0x0000_FFFF; 2], "red with supremacy");
    let four = Palette::for_mode(&numbered(1));
    assert_eq!(four.entries[2][0], 0x00FF_FF00, "yellow");
    let full = Palette::for_mode(&numbered(28));
    assert_eq!(full.entries[0x10][0], 0x0000_8800);
    assert!(sixteen.flashing(&numbered(12)));
    assert!(!four.flashing(&numbered(1)));
}

#[test]
fn vdu_19_s_forms_set_one_state_both_or_the_border() {
    let blue = vdu_19(4, [0; 3], [0; 2]);
    assert_eq!(blue, Some((16, [0xFF00_0000; 2])));
    let first = vdu_19(17, [0xFF, 0, 0], [1, 2]);
    assert_eq!(first, Some((16, [0x0000_FF00, 2])), "the second kept");
    assert_eq!(
        vdu_19(24, [0x80, 0x40, 0x20], [0; 2]),
        Some((24, [0x2040_8000; 2]))
    );
    assert_eq!(vdu_19(144, [1, 2, 3], [0; 2]), Some((16, [0x0302_01FF; 2])));
    assert_eq!(vdu_19(30, [0; 3], [0; 2]), None);
}

#[test]
fn an_entry_is_reported_with_how_it_shows_in_place_of_its_low_byte() {
    // As RISC OS 5's OS_ReadPalette reports them.
    assert_eq!(reported(16, [0x0000_FF00; 2]), [0x0000_FF10; 2], "steady");
    assert_eq!(
        reported(16, [0x0302_01FF; 2]),
        [0x0302_0190; 2],
        "of supremacy"
    );
    assert_eq!(
        reported(16, [0x0000_FF00, 0xFFFF_0000]),
        [0x0000_FF11, 0xFFFF_0012],
        "flashing"
    );
    assert_eq!(
        reported(16, [0x1111_1111, 0x2222_2282]),
        [0x1111_1111, 0x2222_2292],
        "bits 0 to 6 dropped"
    );
    assert_eq!(
        reported(24, [0x2040_8000; 2]),
        [0x2040_8018; 2],
        "the border"
    );
    assert_eq!(
        reported(25, [0xFF00_FF00; 2]),
        [0xFF00_FF19; 2],
        "a pointer colour"
    );
}

#[test]
fn a_256_colour_mode_s_group_shares_its_base_colour() {
    let format = numbered(28);
    let mut palette = Palette::for_mode(&format);
    palette.write(&format, 1, 16, [0xA090_855A; 2]);
    let entry = palette.entries[17][0];
    assert_eq!(entry, grouped(0xA090_855A, 17));
    assert_eq!(entry & 0xFF, 0x5A, "the base's low byte kept");
    assert_eq!(
        (entry >> 8) & 0xFF,
        0x8D,
        "red's low bits from the base, its top bits from bit 4"
    );
}

#[test]
fn a_palette_is_the_default_where_each_channel_s_kept_bits_are_its_own() {
    let default = default_colours(3, 256);
    assert!(is_default_256(&default, u8::MAX));
    let mut low_nibbles = default.clone();
    for colour in &mut low_nibbles {
        colour.r |= 0x0F;
    }
    assert!(
        is_default_256(&low_nibbles, VIDC1_CHANNEL),
        "low nibbles not compared"
    );
    assert!(!is_default_256(&low_nibbles, u8::MAX), "every bit compared");
    let mut moved = default.clone();
    moved[1].r = 0x21;
    assert!(!is_default_256(&moved, VIDC1_CHANNEL));
    assert!(!is_default_256(&default[..16], VIDC1_CHANNEL));
}

#[test]
fn a_colour_is_one_of_the_twenty_registers_by_its_place_and_no_other() {
    for index in 0..COLOUR_REGISTERS {
        assert_eq!(Colour::at(index).map(Colour::index), Some(index));
    }
    assert_eq!(Colour::at(COLOUR_REGISTERS), None);
    assert_eq!(Colour::logical(15).map(Colour::index), Some(15));
    assert_eq!(Colour::logical(16), None, "past the palette registers");
    assert_eq!(Colour::BORDER.index(), 16);
    assert_eq!(Colour::pointer(0), None, "the pointer's are one to three");
    assert_eq!(
        Colour::pointer(1).map(Colour::index),
        Some(17),
        "not the border's"
    );
    assert_eq!(Colour::pointer(4), None);
}

#[test]
fn a_register_set_shows_where_the_mode_reads_it_and_is_counted_once() {
    let mode = numbered(12);
    let mut palette = Palette::for_mode(&mode);
    let before = palette.times_set();
    let registers = [
        (Colour::logical(1), 0x0000_FF00),
        (Some(Colour::BORDER), 0x00FF_0000),
        (Colour::pointer(2), 0xFF00_0000),
    ];
    for (colour, word) in registers {
        let colour = colour.expect("a register");
        palette.set_register(&mode, colour, word);
        let words = palette.register_words(&mode);
        assert_eq!(words[colour.index()], Some(word), "{colour:?}");
        assert_eq!(
            palette.times_set()[colour.index()],
            before[colour.index()] + 1,
            "{colour:?}"
        );
    }
    let two = numbered(0);
    let mut mono = Palette::for_mode(&two);
    let unread = Colour::logical(5).expect("a palette register");
    let counts = mono.times_set();
    mono.set_register(&two, unread, 0x0000_FF00);
    assert_eq!(
        mono.register_words(&two)[unread.index()],
        None,
        "no colour of mode 0 reads it"
    );
    assert_eq!(mono.times_set(), counts, "and nothing is set");
}

#[test]
fn a_256_colour_mode_s_entry_is_counted_against_its_group_s_register() {
    let format = numbered(28);
    let mut palette = Palette::for_mode(&format);
    let before = palette.times_set();
    palette.write(&format, 17, kind::NORMAL, [0x0000_FF00; 2]);
    let after = palette.times_set();
    assert_eq!(after[1], before[1] + 1, "entry 17 through register 1");
    assert_eq!(after[0], before[0]);
    assert_eq!(after[17], before[17], "not the pointer's first colour");
}

/// Genuine RISC OS 5 took a pointer colour by its logical colour's low two
/// bits, reading and writing alike, and colour nought as the clear one: read
/// as nought, never written.
#[test]
fn a_pointer_colour_is_taken_by_its_low_bits_and_nought_is_clear() {
    let format = numbered(12);
    let mut palette = Palette::for_mode(&format);
    for colour in 1..=3 {
        palette.write(&format, colour, kind::POINTER, [colour * 0x0101_0100; 2]);
    }
    for (logical, read) in [
        (5, Some(0x0101_0100)),
        (6, Some(0x0202_0200)),
        (17, Some(0x0101_0100)),
        (255, Some(0x0303_0300)),
        (u32::MAX, Some(0x0303_0300)),
        (0, None),
        (4, None),
        (256, None),
    ] {
        assert_eq!(
            palette
                .read(&format, logical, kind::POINTER)
                .map(|[first, _]| first),
            read,
            "colour {logical}"
        );
    }
    palette.write(&format, 6, kind::POINTER, [0x0606_0600; 2]);
    palette.write(&format, 255, kind::POINTER, [0x0909_0900; 2]);
    palette.write(&format, 4, kind::POINTER, [0x0808_0800; 2]);
    assert_eq!(
        palette.pointer.map(|[first, _]| first),
        [0x0101_0100, 0x0606_0600, 0x0909_0900],
        "6 is colour 2, 255 colour 3, and 4 the clear colour, unwritten"
    );
}
