//! How a selected or shaded icon's sprite is drawn, as genuine RISC OS 5.30
//! draws it (`plans/RISCOS-EMULATOR.md` §9.4): each of its colours passed
//! through the Wimp's transfer function, which ColourTrans calls for each
//! colour of a sprite of 256 or fewer while it makes the sprite's table, and
//! SpriteExtend for each pixel of a deeper one while it plots it.

use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::colour::{drawn, weighed};

/// How an icon's sprite is shown for its state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Highlight {
    Selected,
    Shaded,
    SelectedShaded,
}

/// The transfer function's word's bit for a sprite of more than 256 colours,
/// each of whose colours the Wimp first cuts to four bits a channel.
const DEEP: u32 = 1 << 8;

impl Highlight {
    /// For a sprite shown `selected` and `shaded`; none for one that is
    /// neither.
    pub(crate) const fn of(selected: bool, shaded: bool) -> Option<Self> {
        match (selected, shaded) {
            (true, false) => Some(Self::Selected),
            (false, true) => Some(Self::Shaded),
            (true, true) => Some(Self::SelectedShaded),
            (false, false) => None,
        }
    }

    /// The word the transfer function is given, its R12, for this highlight
    /// of a sprite `deep` or not.
    pub(crate) const fn word(self, deep: bool) -> u32 {
        let kind = match self {
            Self::Selected => 1,
            Self::Shaded => 2,
            Self::SelectedShaded => 3,
        };
        if deep {
            kind | DEEP
        } else {
            kind
        }
    }

    /// The highlight `word` gives, and whether it is a deep sprite's; none
    /// for a word no highlight gives.
    const fn of_word(word: u32) -> Option<(Self, bool)> {
        let highlight = match word & !DEEP {
            1 => Self::Selected,
            2 => Self::Shaded,
            3 => Self::SelectedShaded,
            _ => return None,
        };
        Some((highlight, word & DEEP != 0))
    }

    /// `rgb` as this highlight shows it.
    pub(crate) fn applied(self, rgb: [u8; 3]) -> [u8; 3] {
        match self {
            Self::Selected => selected(rgb),
            Self::Shaded => greyed(rgb),
            Self::SelectedShaded => greyed(selected(rgb)),
        }
    }
}

/// The colour a selected sprite shows in place of `rgb`, as genuine RISC OS
/// 5.30 gives it: its hue and saturation kept and its value V taken to
/// 1 − V/2 − (1 + V)(1 − S)/4, each channel read as the middle of its step.
fn selected(rgb: [u8; 3]) -> [u8; 3] {
    let [high, low] = [rgb.into_iter().max(), rgb.into_iter().min()].map(|c| c.unwrap_or(0));
    // Doubled, so each channel's middle is a whole number.
    let (high, low) = (2 * u32::from(high) + 1, 2 * u32::from(low) + 1);
    let value = 2048 * high - 2 * high * high - (512 + high) * low;
    rgb.map(|c| {
        let channel = (2 * u32::from(c) + 1) * value / (8 * high * high);
        u8::try_from(channel).unwrap_or(u8::MAX)
    })
}

/// The grey a shaded sprite shows in place of `rgb`, as genuine RISC OS 5.30
/// gives it: lighter than a shaded icon's colour, over the top third.
fn greyed(rgb: [u8; 3]) -> [u8; 3] {
    let luma = (weighed(rgb.map(u32::from)) + 127) / 255;
    [u8::try_from(0xB0 + ((79 * luma) >> 8)).unwrap_or(u8::MAX); 3]
}

/// The Wimp's transfer function, called with R0 a colour, `&BBGGRR00`, and
/// R12 a highlight's word: R0 that colour highlighted, a deep sprite's cut to
/// four bits a channel first. A word no highlight gives leaves R0 as it is.
#[expect(clippy::unnecessary_wraps, reason = "a routine's signature")]
pub(crate) fn transfer(_os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    regs.r[0] = transferred(regs.r[0], regs.r[12]);
    Ok(())
}

/// Colour `colour`, `&BBGGRR00`, as the transfer function gives it for
/// highlight word `word`.
fn transferred(colour: u32, word: u32) -> u32 {
    let Some((highlight, deep)) = Highlight::of_word(word) else {
        return colour;
    };
    let [_, red, green, blue] = if deep { drawn(colour) } else { colour }.to_le_bytes();
    let [red, green, blue] = highlight.applied([red, green, blue]);
    u32::from_le_bytes([0, red, green, blue])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Colours of the 32bpp sprite probe 142 drew, `&RRGGBB` and cut to four
    /// bits a channel, and what genuine RISC OS 5.30 showed for each
    /// selected, shaded, and both.
    const DEEP_SAMPLES: [(u32, u32, u32, u32); 15] = [
        (0x00_0000, 0xBF_BFBF, 0xB0_B0B0, 0xEA_EAEA),
        (0xFF_FFFF, 0x00_0000, 0xFE_FEFE, 0xB0_B0B0),
        (0xFF_0000, 0x7F_0000, 0xC7_C7C7, 0xBB_BBBB),
        (0x33_1111, 0xCC_4545, 0xB8_B8B8, 0xD1_D1D1),
        (0x00_FF00, 0x00_7F00, 0xDE_DEDE, 0xC7_C7C7),
        (0x00_00FF, 0x00_007F, 0xB8_B8B8, 0xB4_B4B4),
        (0xFF_FF00, 0x7F_7F00, 0xF6_F6F6, 0xD2_D2D2),
        (0x00_FFFF, 0x00_7F7F, 0xE6_E6E6, 0xCB_CBCB),
        (0xFF_55FF, 0x55_1C55, 0xDF_DFDF, 0xBF_BFBF),
        (0x33_AA11, 0x30_9F10, 0xD4_D4D4, 0xD1_D1D1),
        (0xEE_22AA, 0x76_1154, 0xD2_D2D2, 0xC0_C0C0),
        (0x00_11AA, 0x00_11AA, 0xB8_B8B8, 0xB8_B8B8),
        (0x22_6611, 0x3F_BD20, 0xC6_C6C6, 0xD9_D9D9),
        (0x88_DD77, 0x31_502B, 0xE8_E8E8, 0xC4_C4C4),
        (0xCC_BBAA, 0x39_3430, 0xEA_EAEA, 0xC0_C0C0),
    ];

    fn rgb(colour: u32) -> [u8; 3] {
        let [_, red, green, blue] = colour.to_be_bytes();
        [red, green, blue]
    }

    fn word([red, green, blue]: [u8; 3]) -> u32 {
        u32::from_le_bytes([0, red, green, blue])
    }

    #[test]
    fn a_highlight_shows_a_colour_as_genuine_risc_os_shows_it() {
        for (colour, picked, shaded, both) in DEEP_SAMPLES {
            let shown = [
                Highlight::Selected,
                Highlight::Shaded,
                Highlight::SelectedShaded,
            ]
            .map(|highlight| highlight.applied(rgb(colour)));
            assert_eq!(shown, [rgb(picked), rgb(shaded), rgb(both)], "{colour:06X}");
        }
    }

    #[test]
    fn a_selected_colour_keeps_its_hue() {
        for high in 0..=u8::MAX {
            for low in 0..=high {
                let [red, green, blue] = selected([high, low, low]);
                assert!(red >= green && green == blue, "{high} {low}");
            }
        }
    }

    #[test]
    fn the_transfer_function_highlights_by_its_word_a_deep_sprite_s_colour_cut_first() {
        // Probe 142's &F954F8, cut to &FF55FF before it is selected.
        let colour = word([0xF9, 0x54, 0xF8]);
        assert_eq!(
            transferred(colour, Highlight::Selected.word(true)),
            word(rgb(0x55_1C55))
        );
        assert_eq!(
            transferred(colour, Highlight::Selected.word(false)),
            word(selected([0xF9, 0x54, 0xF8]))
        );
        assert_ne!(
            transferred(colour, Highlight::Selected.word(false)),
            transferred(colour, Highlight::Selected.word(true)),
            "a palette's colour is highlighted as it is"
        );
        for word in [0, 4, 0x105, u32::MAX] {
            assert_eq!(
                transferred(colour, word),
                colour,
                "{word:#X} gives no highlight"
            );
        }
    }
}
