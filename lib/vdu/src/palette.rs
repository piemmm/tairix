//! The default palettes, and the 256-colour modes' palette arithmetic as RISC
//! OS 5 programs it: the default palette, and the sixteen-entry arrangement in
//! which a pixel's top four bits override those of the entry its low four
//! select.

/// The physical colours a two-colour mode's logical colours start as: black
/// and white.
pub const DEFAULT_2: [u8; 2] = [0, 7];
/// The physical colours a four-colour mode's logical colours start as: black,
/// red, yellow and white.
pub const DEFAULT_4: [u8; 4] = [0, 1, 3, 7];

/// The desktop's sixteen colours as RISC OS starts them, in Wimp colour
/// order: the palette of a desktop of sixteen colours.
pub const WIMP: [[u8; 3]; 16] = [
    [0xFF, 0xFF, 0xFF],
    [0xDD, 0xDD, 0xDD],
    [0xBB, 0xBB, 0xBB],
    [0x99, 0x99, 0x99],
    [0x77, 0x77, 0x77],
    [0x55, 0x55, 0x55],
    [0x33, 0x33, 0x33],
    [0x00, 0x00, 0x00],
    [0x00, 0x44, 0x99],
    [0xEE, 0xEE, 0x00],
    [0x00, 0xCC, 0x00],
    [0xDD, 0x00, 0x00],
    [0xEE, 0xEE, 0xBB],
    [0x55, 0x88, 0x00],
    [0xFF, 0xBB, 0x00],
    [0x00, 0xBB, 0xFF],
];
/// The Wimp colours a two-colour sprite with no palette is shown in.
pub const WIMP_2: [u8; 2] = [0, 7];
/// The Wimp colours a four-colour sprite with no palette is shown in, as RISC
/// OS 5.30's Wimp was probed showing one.
pub const WIMP_4: [u8; 4] = [0, 2, 5, 7];

/// The colour 256-colour pixel `pixel` shows when the entry its low four bits
/// select is `base`: the pixel's bits 4 to 7 give red's bit 3, green's bits 2
/// and 3 and blue's bit 3, in both nibbles of each channel, and every other
/// bit is the base's.
#[must_use]
pub const fn grouped(base: [u8; 3], pixel: u8) -> [u8; 3] {
    const fn both(set: bool, bits: u8) -> u8 {
        if set {
            bits
        } else {
            0
        }
    }
    [
        base[0] & 0x77 | both(pixel & 0x10 != 0, 0x88),
        base[1] & 0x33 | both(pixel & 0x20 != 0, 0x44) | both(pixel & 0x40 != 0, 0x88),
        base[2] & 0x77 | both(pixel & 0x80 != 0, 0x88),
    ]
}

/// What `VDU 19` sets when its second byte is past the sixteen physical
/// colours, and what `OS_ReadPalette` reads by the same number in R1.
pub mod kind {
    /// Both flash states of a logical colour alike.
    pub const NORMAL: u8 = 16;
    /// Its first flash state alone.
    pub const FIRST: u8 = 17;
    /// Its second alone.
    pub const SECOND: u8 = 18;
    /// The border.
    pub const BORDER: u8 = 24;
    /// One of the pointer's colours.
    pub const POINTER: u8 = 25;
}

/// The bits of a channel VIDC1 held a colour in: its top four.
pub const VIDC1_CHANNEL: u8 = 0xF0;

/// `channel` as VIDC1 showed it: its [`VIDC1_CHANNEL`] bits, repeated below
/// them.
#[must_use]
pub const fn vidc1_channel(channel: u8) -> u8 {
    (channel & VIDC1_CHANNEL) | (channel >> 4)
}

/// The default palette's colour for 256-colour pixel `pixel`: four bits of
/// each channel, widened to eight, its top bit red's, green's or blue's own
/// and its low two, the tint, shared.
#[must_use]
pub const fn default_256(pixel: u8) -> [u8; 3] {
    let tint = pixel & 3;
    let red = (pixel >> 4 & 1) << 3 | (pixel >> 2 & 1) << 2 | tint;
    let green = (pixel >> 6 & 1) << 3 | (pixel >> 5 & 1) << 2 | tint;
    let blue = (pixel >> 7 & 1) << 3 | (pixel >> 3 & 1) << 2 | tint;
    [red * 0x11, green * 0x11, blue * 0x11]
}

/// The eight-bit VIDC1 form of a six-bit colour number and a tint: blue's
/// high bit at the top, then green's two, red's high bit, blue's low bit,
/// red's low bit and the tint's two.
#[must_use]
pub const fn internal(colour: u32, tint: u32) -> u8 {
    let c = colour & 63;
    let value = (bit(c, 5) << 7)
        | (bit(c, 3) << 6)
        | (bit(c, 2) << 5)
        | (bit(c, 1) << 4)
        | (bit(c, 4) << 3)
        | (bit(c, 0) << 2)
        | ((tint >> 6) & 3);
    value.to_le_bytes()[0]
}

const fn bit(value: u32, n: u32) -> u32 {
    (value >> n) & 1
}

/// The colour number and tint an eight-bit VIDC1-form pixel holds.
#[must_use]
pub const fn number_of_internal(pixel: u8) -> (u32, u32) {
    let p = pixel as u32;
    let colour = (bit(p, 7) << 5)
        | (bit(p, 6) << 3)
        | (bit(p, 5) << 2)
        | (bit(p, 4) << 1)
        | (bit(p, 3) << 4)
        | bit(p, 2);
    (colour, (p & 3) << 6)
}

/// A 256-colour mode's GCOL for colour number `number`: its colour's bits
/// as `GCOL` lays them out, above its tint.
#[must_use]
pub const fn gcol_of_number(number: u8) -> u8 {
    let (colour, tint) = number_of_internal(number);
    ((colour << 2) | (tint >> 6)).to_le_bytes()[0]
}

/// The colour number of a 256-colour mode's GCOL `gcol`.
#[must_use]
pub const fn number_of_gcol(gcol: u8) -> u8 {
    internal((gcol >> 2) as u32, ((gcol & 3) as u32) << 6)
}

#[cfg(test)]
mod tests {
    use super::{
        default_256, gcol_of_number, grouped, internal, number_of_gcol, number_of_internal,
        vidc1_channel,
    };

    #[test]
    fn vidc1_shows_a_channel_s_top_four_bits_twice() {
        assert_eq!(vidc1_channel(0xAB), 0xAA);
        assert_eq!(vidc1_channel(0x0F), 0x00);
        assert_eq!(vidc1_channel(0xF0), 0xFF);
    }

    #[test]
    fn a_group_keeps_its_base_s_low_bits_as_risc_os_5_reads_them_back() {
        // Entries 49, 161 and 168 as RISC OS 5.30's OS_ReadPalette read them
        // after VDU 19,17,16,&10,&20,&30 and VDU 19,200,16,1,2,3 in mode 28.
        let base_1 = [0x10, 0x20, 0x30];
        assert_eq!(grouped(base_1, 49), [0x98, 0x64, 0x30]);
        assert_eq!(grouped(base_1, 161), [0x10, 0x64, 0xB8]);
        assert_eq!(grouped([1, 2, 3], 168), [0x01, 0x46, 0x8B]);
    }

    #[test]
    fn the_default_palette_is_its_own_base_grouped() {
        for pixel in 0..=u8::MAX {
            let base = default_256(pixel & 0xF);
            assert_eq!(grouped(base, pixel), default_256(pixel), "pixel {pixel}");
        }
    }

    #[test]
    fn the_default_palette_runs_from_black_to_white_through_its_tints() {
        assert_eq!(default_256(0), [0, 0, 0]);
        assert_eq!(default_256(0xFF), [0xFF, 0xFF, 0xFF]);
        assert_eq!(default_256(0x10), [0x88, 0, 0], "red's top bit");
        assert_eq!(default_256(0x03), [0x33, 0x33, 0x33], "the tint");
    }

    #[test]
    fn a_six_bit_colour_and_tint_make_the_vidc1_byte_and_back() {
        assert_eq!(
            internal(21, 0x80),
            0x2E,
            "as genuine RISC OS 5's block read"
        );
        assert_eq!(internal(63, 0xFF), 0xFF);
        assert_eq!(internal(1, 0xFF), 0x07);
        assert_eq!(internal(2, 0), 0x10);
        for c in 0..64 {
            for tint in [0, 0x40, 0x80, 0xC0] {
                assert_eq!(number_of_internal(internal(c, tint)), (c, tint));
            }
        }
    }

    #[test]
    fn a_256_colour_gcol_and_colour_number_shuffle_their_bits() {
        for (number, gcol) in [
            (0x15, 0x0D),
            (0x62, 0x32),
            (0x88, 0xC0),
            (0xF0, 0xB8),
            (0x25, 0x15),
            (0x98, 0xC8),
        ] {
            assert_eq!(gcol_of_number(number), gcol);
            assert_eq!(number_of_gcol(gcol), number);
        }
        for n in 0..=u8::MAX {
            assert_eq!(number_of_gcol(gcol_of_number(n)), n);
        }
    }
}
