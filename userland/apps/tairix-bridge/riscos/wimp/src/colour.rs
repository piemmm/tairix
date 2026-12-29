//! The Wimp's colours (`plans/RISCOS-EMULATOR.md` §9.3): its sixteen, as
//! RISC OS 5.30's palette starts them, four bits a gun, set as graphics and
//! text colours through ColourTrans with each gun's four bits repeated into
//! eight, as genuine RISC OS 5.30 shows them on a deep screen.
//! `Wimp_SetPalette` changes them for every task, which is told;
//! `Wimp_SetColourMapping` changes them and the Wimp colours a sprite of no
//! palette is shown in, as genuine RISC OS 5.30 was probed changing them.

use tairix_riscos_kernel::desktop::{Depth, WIMP_COLOURS};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::colour_trans::{SET_FONT_COLOURS, SET_GCOL, SET_TEXT_COLOUR};
use tairix_riscos_kernel::swi::os::{READ_PALETTE, WORD};
use tairix_riscos_kernel::swi::X;
use tairix_vdu::palette::{WIMP, WIMP_2, WIMP_4};

use crate::pixtrans::gcol_of_rgb;

/// The Wimp's sixteen colours as RISC OS 5.30 starts them, each &BBGGRR00 of
/// four-bit guns.
pub(crate) const PALETTE: [u32; WIMP_COLOURS] = {
    let mut palette = [0; WIMP_COLOURS];
    let mut n = 0;
    while n < WIMP_COLOURS {
        let [red, green, blue] = WIMP[n];
        palette[n] = u32::from_le_bytes([0, red, green, blue]) & MAPPED_CHANNELS;
        n += 1;
    }
    palette
};
/// The Wimp colour windows are drawn on as a rule: tiled where there is a tile
/// for it, and what a window that leaves its background undrawn shows until its
/// task draws there.
pub(crate) const GROUND: u8 = 1;
/// White as the screen shows it, `&BBGGRR00`.
pub(crate) const WHITE: u32 = 0xFFFF_FF00;
/// `Wimp_SetColour`'s bit for the background colour.
pub(crate) const BACKGROUND: u32 = 1 << 7;
/// `Wimp_SetColourMapping`'s word for one put back as it starts, and for
/// one left as it is.
const DEFAULT: u32 = u32::MAX;
const AS_IT_IS: u32 = 0;
/// A palette entry's guns as the Wimp keeps them: their top four bits.
const MAPPED_CHANNELS: u32 = 0xF0F0_F000;
/// `OS_ReadPalette`'s kinds for the border and the pointer's colours.
const BORDER: u32 = tairix_vdu::palette::kind::BORDER as u32;
const POINTER: u32 = tairix_vdu::palette::kind::POINTER as u32;
/// `OS_Word`'s reason that writes a palette entry.
const WRITE_PALETTE_ENTRY: u32 = 12;
/// The anti-aliasing colours a font's text is given between its two.
pub(crate) const FONT_OFFSET: u32 = 14;
/// What `Wimp_ReadPalette` gives: the sixteen, the border and the pointer's
/// three.
const ENTRIES: u32 = 20;

/// The Wimp's colours: its sixteen, each &BBGGRR00 of four-bit guns; and the
/// Wimp colours a sprite of no palette is shown in at one, two and four bits
/// a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Colours {
    pub(crate) palette: [u32; WIMP_COLOURS],
    pub(crate) one_bit: [u8; 2],
    pub(crate) two_bits: [u8; 4],
    pub(crate) four_bits: [u8; 16],
}

impl Colours {
    /// Its sixteen as the screen shows them.
    fn shown(&self) -> [u32; WIMP_COLOURS] {
        self.palette.map(drawn)
    }

    /// As RISC OS 5.30 starts them.
    pub(crate) fn new() -> Self {
        Self {
            palette: PALETTE,
            one_bit: WIMP_2,
            two_bits: WIMP_4,
            four_bits: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        }
    }
}

/// The desktops of sixteen colours given the Wimp's as their palette.
pub(crate) fn publish(os: &mut Os<'_>) -> Result<(), Fail> {
    let shown = crate::with(os, |wimp| wimp.colours.shown())?;
    tairix_riscos_vdu::desktop::set_colours(os, &shown);
    Ok(())
}

/// The palette entry, &BBGGRR00, of Wimp colour `colour`.
pub(crate) fn entry(os: &mut Os<'_>, colour: u32) -> Result<u32, Fail> {
    crate::with(os, |wimp| wimp.colours.palette[(colour & 15) as usize])
}

/// Palette entry `word` as the screen shows it: each gun's four bits
/// repeated into the eight it is drawn with, as VIDC1 drew them.
pub(crate) const fn drawn(word: u32) -> u32 {
    use tairix_vdu::palette::vidc1_channel;
    let [_, red, green, blue] = word.to_le_bytes();
    u32::from_le_bytes([
        0,
        vidc1_channel(red),
        vidc1_channel(green),
        vidc1_channel(blue),
    ])
}

/// Palette entry `word` shaded, as genuine RISC OS 5.30 shades an icon: the
/// grey of its luma over the upper half of the range, exact for every
/// colour of four-bit guns.
pub(crate) fn shaded(word: u32) -> u32 {
    let [_, red, green, blue] = word.to_le_bytes().map(|gun| u32::from(gun >> 4));
    let grey = 128 + (weighed([red, green, blue]) + 7) / 30;
    grey << 24 | grey << 16 | grey << 8
}

/// A colour's red, green and blue weighed by their shares of its luma, which
/// add up to 255.
pub(crate) const fn weighed([red, green, blue]: [u32; 3]) -> u32 {
    77 * red + 150 * green + 28 * blue
}

/// Wimp colour `colour` as the screen shows it, `&BBGGRR00`.
pub(crate) fn shown(os: &mut Os<'_>, colour: u32) -> Result<u32, Fail> {
    entry(os, colour).map(drawn)
}

/// Wimp colour `colour` made the graphics foreground, or background where
/// bit 7 is set, plotted with the action in bits 4 to 6.
pub(crate) fn set(os: &mut Os<'_>, colour: u32) -> Result<(), Fail> {
    let rgb = shown(os, colour)?;
    gcol(os, rgb, colour & BACKGROUND, (colour >> 4) & 7)
}

/// Colour `rgb`, `&BBGGRR00`, made the graphics foreground.
pub(crate) fn set_rgb(os: &mut Os<'_>, rgb: u32) -> Result<(), Fail> {
    set_rgb_with(os, rgb, 0)
}

/// Colour `rgb`, `&BBGGRR00`, made the graphics foreground, plotted with
/// GCOL action `action`.
pub(crate) fn set_rgb_with(os: &mut Os<'_>, rgb: u32, action: u32) -> Result<(), Fail> {
    gcol(os, rgb, 0, action)
}

fn gcol(os: &mut Os<'_>, rgb: u32, background: u32, action: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[0] = rgb;
    regs.r[3] = background;
    regs.r[4] = action;
    os.perform(X | SET_GCOL, &mut regs)
}

/// `Wimp_SetColour`.
pub(crate) fn set_colour(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    set(os, regs.r[0])
}

/// `Wimp_TextColour`: Wimp colour R0 made the text foreground, or
/// background where bit 7 is set.
pub(crate) fn text_colour(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut colour = Regs::default();
    colour.r[0] = shown(os, regs.r[0])?;
    colour.r[3] = regs.r[0] & BACKGROUND;
    os.perform(X | SET_TEXT_COLOUR, &mut colour)
}

/// `Wimp_ReadPalette`: R1's block the sixteen colours, the border and the
/// pointer's three, each &BBGGRR of four-bit guns, a Wimp colour with in the
/// low byte what genuine RISC OS 5.30 gives there: on a desktop of sixteen
/// colours its number, on one of 256 the GCOL nearest it, and on a deep one
/// the GCOL of the colour it starts as, whatever it has been set to since.
pub(crate) fn read_palette(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let depth = os.desktop_depth();
    let palette = crate::with(os, |wimp| wimp.colours.palette)?;
    let mut block = [0; ENTRIES as usize];
    let (colours, others) = block.split_at_mut(WIMP_COLOURS);
    for ((n, word), (&colour, &start)) in (0..).zip(colours).zip(palette.iter().zip(&PALETTE)) {
        let known_by = match depth {
            Depth::Bits4 => n,
            Depth::Bits8 => gcol_of_rgb(colour),
            Depth::Bits32 => gcol_of_rgb(drawn(start)),
        };
        *word = colour | u32::from(known_by);
    }
    for (n, word) in (0..).zip(others) {
        let (colour, kind) = other(n);
        *word = read_os_palette(os, colour, kind)? & MAPPED_CHANNELS;
    }
    os.write_words(at, &block)
}

/// `OS_ReadPalette`'s colour and kind for the `n`th that `Wimp_ReadPalette`
/// gives after the sixteen: the border, then the pointer's three.
const fn other(n: u32) -> (u32, u32) {
    if n == 0 {
        (0, BORDER)
    } else {
        (n, POINTER)
    }
}

/// The first flash colour of `kind` `colour` as `OS_ReadPalette` gives it.
fn read_os_palette(os: &mut Os<'_>, colour: u32, kind: u32) -> Result<u32, Fail> {
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[colour, kind]);
    os.perform(X | READ_PALETTE, &mut regs)?;
    Ok(regs.r[2])
}

/// `Wimp_SetPalette`: the sixteen colours of R1's block made the Wimp's,
/// four bits a gun, every task told, and its border and pointer colours set,
/// as RISC OS 5.30 sets them; nothing changed where they cannot be.
pub(crate) fn set_palette(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut words = [0; 16];
    os.read_words(regs.r[1], &mut words)?;
    let mut others = [0; ENTRIES as usize - WIMP_COLOURS];
    os.read_words(regs.r[1] + 64, &mut others)?;
    let told = crate::with(os, |wimp| {
        if !wimp
            .tasks
            .notify(&[(crate::message::PALETTE_CHANGE, &[])], 0)
        {
            return false;
        }
        wimp.colours.palette = words.map(|word| word & MAPPED_CHANNELS);
        true
    })?;
    if !told {
        return Err(os.no_memory());
    }
    publish(os)?;
    for (n, word) in (0..).zip(others) {
        let (colour, kind) = other(n);
        write_os_palette(os, colour, kind, drawn(word))?;
    }
    crate::redraw::all(os)
}

/// `OS_Word` 12: colour `colour` of `kind` given `word`'s &BBGGRR.
fn write_os_palette(os: &mut Os<'_>, colour: u32, kind: u32, word: u32) -> Result<(), Fail> {
    let [_, red, green, blue] = word.to_le_bytes();
    let entry = [
        colour.to_le_bytes()[0],
        kind.to_le_bytes()[0],
        red,
        green,
        blue,
    ];
    os.with_text(&entry, 0, |os, block| {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[WRITE_PALETTE_ENTRY, block]);
        os.perform(X | WORD, &mut regs)
    })
}

/// `Wimp_SetColourMapping`: R1's block the Wimp's sixteen colours, kept to
/// four bits a channel; R2's, R3's and R4's the Wimp colours a sprite of no
/// palette is shown in at one, two and four bits a pixel, a byte each. Each -1
/// puts its part back as it starts, and 0 leaves it as it is. The screen's
/// palette stays: on a desktop of sixteen colours a Wimp colour is drawn in the
/// nearest of them from then on.
pub(crate) fn set_colour_mapping(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let start = Colours::new();
    let mut colours = crate::with(os, |wimp| wimp.colours)?;
    match regs.r[1] {
        AS_IT_IS => {}
        DEFAULT => colours.palette = start.palette,
        at => {
            let mut words = [0; 16];
            os.read_words(at, &mut words)?;
            colours.palette = words.map(|word| word & MAPPED_CHANNELS);
        }
    }
    mapping(os, regs.r[2], &mut colours.one_bit, start.one_bit)?;
    mapping(os, regs.r[3], &mut colours.two_bits, start.two_bits)?;
    mapping(os, regs.r[4], &mut colours.four_bits, start.four_bits)?;
    crate::with(os, |wimp| wimp.colours = colours)?;
    crate::redraw::all(os)
}

/// One of `Wimp_SetColourMapping`'s mappings read from `at` into `held`.
fn mapping<const N: usize>(
    os: &mut Os<'_>,
    at: u32,
    held: &mut [u8; N],
    start: [u8; N],
) -> Result<(), Fail> {
    match at {
        AS_IT_IS => {}
        DEFAULT => *held = start,
        at => {
            os.read_bytes(at, held)?;
            for colour in held.iter_mut() {
                *colour &= 15;
            }
        }
    }
    Ok(())
}

/// `Wimp_SetFontColours`: font R0's colours, nought for the current font's,
/// Wimp colour R1 behind and R2 in front, set through ColourTrans as genuine
/// RISC OS 5.30 sets them, the caller's registers left as they were.
pub(crate) fn set_font_colours(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut set = Regs::default();
    set.r[..4].copy_from_slice(&[
        regs.r[0],
        shown(os, regs.r[1])?,
        shown(os, regs.r[2])?,
        FONT_OFFSET,
    ]);
    os.perform(X | SET_FONT_COLOURS, &mut set)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Genuine RISC OS 5.30's shade of every colour of four-bit guns, as a
    /// shaded icon's border was read back from it: byte
    /// `blue | green << 4 | red << 8` the grey's level.
    const SHADES: &[u8; 4096] = include_bytes!("../tests/corpus/shades.bin");

    #[test]
    fn every_shade_is_the_grey_genuine_risc_os_gives() {
        for (n, &grey) in (0u32..).zip(SHADES) {
            let (red, green, blue) = (n >> 8 & 15, n >> 4 & 15, n & 15);
            let word = blue << 28 | green << 20 | red << 12;
            assert_eq!(
                shaded(word),
                u32::from(grey) * 0x0101_0100,
                "red {red}, green {green}, blue {blue}"
            );
        }
    }

    #[test]
    fn a_colour_is_drawn_with_each_gun_s_four_bits_repeated() {
        assert_eq!(drawn(0xF0F0_F000), 0xFFFF_FF00);
        assert_eq!(drawn(0xB0E0_E000), 0xBBEE_EE00);
        assert_eq!(drawn(0x1234_5600), 0x1133_5500, "the top four bits alone");
    }
}
