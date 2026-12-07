//! How the Wimp plots a sprite (`plans/RISCOS-EMULATOR.md` §9.4), as genuine
//! RISC OS 5.30 was probed giving `Wimp_ReadPixTrans` on a 32bpp desktop: the
//! factors that take its pixels to the desktop's, and, for a sprite of 256
//! colours or fewer, a table giving each of its colours as the GCOL nearest
//! it, which SpriteExtend shows on a deep screen. A sprite with no palette
//! takes the Wimp's colours: 0 and 7 at one bit a pixel, 0, 2, 5 and 7 at two, all
//! sixteen at four; at eight each pixel is its own. A highlighted sprite's
//! table ColourTrans makes from those colours, each passed through the Wimp's
//! transfer function.

use tairix_image::{sprite_control, SPRITE_HEADER_LEN, SPRITE_PALETTE_ENTRY_LEN};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::colour_trans::{
    BARE_SPRITE, CURRENT, GENERATE_TABLE, SPRITE_POINTER, TRANSFER_FUNCTION,
};
use tairix_riscos_kernel::swi::os::{READ_MODE_VARIABLE, SPRITE_OP};
use tairix_riscos_kernel::swi::sprite_op::{BY_POINTER, READ_INFO};
use tairix_riscos_kernel::swi::X;
use tairix_vdu::mode::var;
use tairix_vdu::palette::{gcol_of_number, grouped};

use crate::colour::{drawn, Colours};
use crate::highlight::Highlight;
use crate::render::SpriteName;

/// The palette entries a 256-colour sprite's colours are grouped from.
const GROUPED_ENTRIES: usize = 16;

/// How the Wimp plots a sprite: its size, its scale factors, and for a
/// sprite of 256 colours or fewer where its colours come from.
pub(crate) struct Plotted {
    /// Its width and height in pixels.
    pub(crate) size: (u32, u32),
    /// The x and y multipliers, then the divisors.
    pub(crate) scale: [u32; 4],
    /// Its address.
    pub(crate) at: u32,
    mode: u32,
    palette: Option<Palette>,
}

/// A sprite of 256 colours or fewer: its depth and where its colours come
/// from.
#[derive(Clone, Copy)]
struct Palette {
    log2_bpp: u32,
    source: Source,
}

/// Where the colours of a sprite of 256 or fewer come from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Its palette, an entry for each.
    Own,
    /// The sixteen entries of its palette a 256-colour sprite's colours are
    /// grouped from.
    Grouped,
    /// The default 256-colour palette: a 256-colour sprite of neither.
    Default,
    /// The Wimp's colours: a sprite of one, two or four bits a pixel with no
    /// whole palette.
    Wimp,
}

impl Palette {
    const fn count(self) -> usize {
        colours_at(self.log2_bpp)
    }
}

/// The colours a sprite of `log2_bpp` bits a pixel holds.
const fn colours_at(log2_bpp: u32) -> usize {
    1 << (1 << log2_bpp)
}

/// A translation table: a GCOL for each of a sprite's colours.
pub(crate) struct Table {
    gcols: [u8; 256],
    len: usize,
}

impl Table {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.gcols[..self.len]
    }
}

/// The GCOL nearest colour `rgb`, `&BBGGRR00`, on the desktop, as genuine RISC
/// OS 5.30's Wimp finds it for a deep screen: each channel of a GCOL its two
/// top bits then two of tint, shifted up four, and the error RISC OS weighs,
/// red's twice and green's four times. The nearer tint, and then the lower
/// GCOL, where two are as near.
pub(crate) fn gcol_of_rgb(rgb: u32) -> u8 {
    let [_, red, green, blue] = rgb.to_le_bytes();
    // A GCOL is blue's top bits, green's, red's, then the tint.
    let channels = [(blue, 1, 6), (green, 4, 4), (red, 2, 2)];
    let mut best = (u32::MAX, 0u8);
    for tint in 0..4u8 {
        let mut error = 0;
        let mut gcol = tint;
        for (have, weight, shift) in channels {
            let (top, missed) = (0..4u8)
                .map(|top| {
                    let shown = i32::from(top << 6 | tint << 4);
                    (top, (i32::from(have) - shown).unsigned_abs().pow(2))
                })
                .min_by_key(|&(_, missed)| missed)
                .unwrap_or((0, 0));
            error += weight * missed;
            gcol |= top << shift;
        }
        if (error, gcol) < best {
            best = (error, gcol);
        }
    }
    best.1
}

/// How the Wimp plots the sprite at `at` in area `area`.
pub(crate) fn plotted(os: &mut Os<'_>, area: u32, at: u32) -> Result<Plotted, Fail> {
    let mut info = Regs::default();
    info.r[..3].copy_from_slice(&[BY_POINTER | READ_INFO, area, at]);
    os.perform(X | SPRITE_OP, &mut info)?;
    let (size, mode) = ((info.r[3], info.r[4]), info.r[6]);
    let variable = |os: &mut Os<'_>, variable: u32| -> Result<u32, Fail> {
        let mut read = Regs::default();
        read.r[..2].copy_from_slice(&[mode, variable]);
        os.perform(X | READ_MODE_VARIABLE, &mut read)?;
        Ok(read.r[2])
    };
    let (x_eig, y_eig, log2_bpp) = (
        variable(os, var::X_EIG)?,
        variable(os, var::Y_EIG)?,
        variable(os, var::LOG2_BPP)?,
    );
    let screen = os.desktop_screen().eig;
    let ratio = |sprite: u32| {
        let common = sprite.min(screen);
        [1 << (sprite - common), 1 << (screen - common)]
    };
    let ([x_mul, x_div], [y_mul, y_div]) = (ratio(x_eig.min(8)), ratio(y_eig.min(8)));
    let palette = if log2_bpp <= 3 {
        let image = os.read_word(at + sprite_control::IMAGE)?;
        let mask = os.read_word(at + sprite_control::MASK)?;
        let room = image.min(mask).saturating_sub(SPRITE_HEADER_LEN);
        let entries = (room / SPRITE_PALETTE_ENTRY_LEN) as usize;
        let count = colours_at(log2_bpp);
        let source = match (log2_bpp, entries.min(count)) {
            (_, held) if held == count => Source::Own,
            (3, GROUPED_ENTRIES) => Source::Grouped,
            (3, _) => Source::Default,
            _ => Source::Wimp,
        };
        Some(Palette { log2_bpp, source })
    } else {
        None
    };
    Ok(Plotted {
        size,
        scale: [x_mul, y_mul, x_div, y_div],
        at,
        mode,
        palette,
    })
}

impl Plotted {
    /// Whether it has more colours than a table translates.
    pub(crate) const fn deep(&self) -> bool {
        self.palette.is_none()
    }

    /// The GCOLs of its colours, which `Wimp_ReadPixTrans` gives and its
    /// plot takes unhighlighted, the Wimp's `colours` giving a sprite of no
    /// palette its own; none for a deep sprite.
    pub(crate) fn table(&self, os: &mut Os<'_>, colours: &Colours) -> Result<Option<Table>, Fail> {
        let Some(palette) = self.palette else {
            return Ok(None);
        };
        let count = palette.count();
        let mut gcols = [0; 256];
        match palette.source {
            Source::Own | Source::Grouped => {
                let entries = if palette.source == Source::Own {
                    count
                } else {
                    GROUPED_ENTRIES
                };
                let mut words = [0u32; 2 * 256];
                os.read_words(self.at + SPRITE_HEADER_LEN, &mut words[..2 * entries])?;
                let first = |n: usize| words[2 * n];
                for (pixel, gcol) in (0..=u8::MAX).zip(gcols.iter_mut()).take(count) {
                    *gcol = if palette.source == Source::Own {
                        gcol_of_rgb(first(usize::from(pixel)))
                    } else {
                        let [blue, green, red, _] = first(usize::from(pixel & 15)).to_be_bytes();
                        let [red, green, blue] = grouped([red, green, blue], pixel);
                        gcol_of_rgb(u32::from_be_bytes([blue, green, red, 0]))
                    };
                }
            }
            Source::Default => {
                for (pixel, gcol) in (0..=u8::MAX).zip(gcols.iter_mut()) {
                    *gcol = gcol_of_number(pixel);
                }
            }
            Source::Wimp => {
                for (gcol, &colour) in gcols.iter_mut().zip(wimp_numbers(palette, colours)) {
                    *gcol = gcol_of_rgb(colours.palette[usize::from(colour & 15)]);
                }
            }
        }
        Ok(Some(Table { gcols, len: count }))
    }

    /// Its table for `highlight`, made by ColourTrans at `table` for the
    /// desktop from its colours, each through the Wimp's transfer function at
    /// `routine`; a sprite of no palette's, the Wimp's `colours`, written as
    /// the screen shows them at `palette` first. Nothing for a deep sprite.
    pub(crate) fn highlighted(
        &self,
        os: &mut Os<'_>,
        colours: &Colours,
        (highlight, routine): (Highlight, u32),
        [table, palette]: [u32; 2],
    ) -> Result<(), Fail> {
        let Some(shown) = self.palette else {
            return Ok(());
        };
        let (source, given, flags) = match shown.source {
            Source::Own | Source::Grouped => (BARE_SPRITE, self.at, SPRITE_POINTER),
            Source::Default => (self.mode, 0, 0),
            Source::Wimp => {
                let numbers = wimp_numbers(shown, colours);
                let mut words = [0u32; 16];
                for (word, &colour) in words.iter_mut().zip(numbers) {
                    *word = drawn(colours.palette[usize::from(colour & 15)]);
                }
                os.write_words(palette, &words[..numbers.len()])?;
                (self.mode, palette, 0)
            }
        };
        let mut regs = Regs::default();
        regs.r[..8].copy_from_slice(&[
            source,
            given,
            CURRENT,
            CURRENT,
            table,
            flags | TRANSFER_FUNCTION,
            highlight.word(false),
            routine,
        ]);
        os.perform(X | GENERATE_TABLE, &mut regs)
    }
}

/// The Wimp colours a sprite of `palette`'s depth and no palette of its own
/// shows its pixels in.
fn wimp_numbers(palette: Palette, colours: &Colours) -> &[u8] {
    match palette.log2_bpp {
        0 => &colours.one_bit,
        1 => &colours.two_bits,
        _ => &colours.four_bits,
    }
}

/// `Wimp_ReadPixTrans`: for the sprite R2 names, by R0 as `OS_SpriteOp` has
/// it in area R1, the Wimp's area for 1, the scale factors the Wimp plots it
/// with written to R6's block and, for one of 256 colours or fewer, its
/// translation table to R7's.
pub(crate) fn read_pix_trans(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let sprite = match regs.r[0] & 0xFF00 {
        0x200 => SpriteName::At {
            sprite: regs.r[2],
            area: regs.r[1],
        },
        reason => {
            let (name, _) = os.read_until(regs.r[2], crate::render::NAME_MOST, |b| b < b' ')?;
            SpriteName::Named {
                name,
                area: if reason == 0x100 { regs.r[1] } else { 0 },
            }
        }
    };
    let (area, at) = crate::render::locate(os, &sprite)?;
    let plotted = plotted(os, area, at)?;
    if regs.r[6] != 0 {
        os.write_words(regs.r[6], &plotted.scale)?;
    }
    if regs.r[7] == 0 {
        return Ok(());
    }
    let colours = crate::with(os, |wimp| wimp.colours)?;
    if let Some(table) = plotted.table(os, &colours)? {
        os.write_bytes(regs.r[7], table.bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour::PALETTE;

    #[test]
    fn the_wimp_s_colours_are_the_gcols_genuine_risc_os_5_gives_them_on_a_deep_desktop() {
        let gcols = PALETTE.map(gcol_of_rgb);
        assert_eq!(
            gcols,
            [
                0xFF, 0xFD, 0xAB, 0xA9, 0x57, 0x55, 0x03, 0x00, 0x90, 0x3E, 0x30, 0x0C, 0xBE, 0x24,
                0x2F, 0xE2
            ]
        );
    }

    #[test]
    fn a_colour_a_gcol_shows_exactly_is_that_gcol() {
        for gcol in 0..=u8::MAX {
            let shown = |top: u8| u32::from((top & 3) << 6 | (gcol & 3) << 4);
            let rgb = shown(gcol >> 6) << 24 | shown(gcol >> 4) << 16 | shown(gcol >> 2) << 8;
            assert_eq!(gcol_of_rgb(rgb), gcol, "{gcol:#X}");
        }
    }

    #[test]
    fn the_nearest_gcol_is_found_as_a_search_of_all_of_them_finds_it() {
        let searched = |rgb: u32| {
            let [_, r, g, b] = rgb.to_le_bytes();
            (0..=u8::MAX)
                .min_by_key(|&gcol| {
                    let shown = |top: u8| i32::from((top & 3) << 6 | (gcol & 3) << 4);
                    let d = |have: u8, top: u8| (i32::from(have) - shown(top)).pow(2);
                    2 * d(r, gcol >> 2) + 4 * d(g, gcol >> 4) + d(b, gcol >> 6)
                })
                .unwrap_or(0)
        };
        let mut seed = 0x9E37_79B9u32;
        for _ in 0..4096 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let rgb = seed & !0xFF;
            assert_eq!(gcol_of_rgb(rgb), searched(rgb), "{rgb:#010X}");
        }
    }
}
