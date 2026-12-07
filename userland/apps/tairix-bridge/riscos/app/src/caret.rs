//! The Wimp's caret as a window shows it (`plans/RISCOS-EMULATOR.md` §9.4),
//! as genuine RISC OS 5.30 draws it: a bar a pixel wide down its height,
//! crossed at its ends by bars three across, each exclusive-ored onto the
//! window in its ink, so the bar's own pixel at either end is left as it was.

use tairix_geometry::{to_i32, Rect};
use tairix_raster::Pixel;
use tairix_riscos_kernel::desktop::Caret;

/// The width of the bar down the caret, and of those across its ends.
const BAR: u32 = 1;
const ENDS: u32 = 3;

/// The caret placed in a window's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The box it is drawn in, from the window's top left.
    pub at: Rect,
    /// What it exclusive-ors, `&RRGGBB`.
    ink: u32,
}

impl Mark {
    /// `caret` in a window whose visible area is `visible`, a pixel `unit`
    /// OS units across; none where it is not a pixel high.
    #[must_use]
    pub fn of(caret: Caret, visible: [i32; 4], unit: i32) -> Option<Self> {
        let [x, y, height] = caret.at;
        let [x0, _, _, y1] = visible;
        let unit = unit.max(1);
        let left = (x - x0) / unit - to_i32(ENDS - BAR) / 2;
        let top = (y1 - (y + height)) / unit;
        let rows = u32::try_from(height / unit).ok().filter(|&rows| rows > 0)?;
        Some(Self {
            at: Rect::new(left, top, ENDS, rows),
            ink: caret.ink,
        })
    }

    /// `pixel`, at `column` and `row` of its box, as the caret leaves it.
    #[must_use]
    pub fn over(&self, pixel: Pixel, column: i32, row: i32) -> Pixel {
        let across = row == 0 || row == to_i32(self.at.height) - 1;
        let stem = to_i32((ENDS - BAR) / 2);
        let bar = (stem..stem + to_i32(BAR)).contains(&column);
        if across == bar {
            return pixel;
        }
        let [_, red, green, blue] = self.ink.to_be_bytes();
        Pixel {
            r: pixel.r ^ red,
            g: pixel.g ^ green,
            b: pixel.b ^ blue,
            a: pixel.a,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::opaque;

    /// Genuine RISC OS 5.30's default caret of 40 OS units on a white
    /// window at a pixel to two units, as probe 151 captured it: red at the
    /// bar's ends either side of it, and down it between them.
    #[test]
    fn the_caret_is_an_exclusive_ored_i_beam_its_bar_s_ends_left_as_they_were() {
        let caret = Caret {
            at: [140, 100, 40],
            ink: 0x22_FFFF,
        };
        let mark = Mark::of(caret, [100, 0, 1100, 200], 2).expect("shown");
        assert_eq!(mark.at, Rect::new(19, 30, 3, 20), "its box");
        let (white, red) = (opaque(0xFF_FFFF), opaque(0xDD_0000));
        let row = |row: i32| {
            (0..3)
                .map(|column| mark.over(white, column, row))
                .collect::<alloc::vec::Vec<_>>()
        };
        for end in [0, 19] {
            assert_eq!(row(end), [red, white, red], "row {end}");
        }
        for middle in 1..19 {
            assert_eq!(row(middle), [white, red, white], "row {middle}");
        }
    }

    #[test]
    fn a_caret_less_than_a_pixel_high_is_not_shown() {
        let caret = Caret {
            at: [140, 100, 1],
            ink: 0x22_FFFF,
        };
        assert_eq!(Mark::of(caret, [100, 0, 1100, 200], 2), None);
    }
}
