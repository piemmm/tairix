//! How near two engines' pictures of one frame lie.
//!
//! Two engines never put an edge on the same samples, nor read a material at the same
//! level everywhere, so their pictures are held to each other square by square: where an
//! edge falls evens out over a square, and what was drawn does not.

use alloc::vec::Vec;
use core::fmt;

use tairix_raster::color::Pixel;

/// The side of the squares two pictures are compared over, in pixels.
pub const SQUARE: u32 = 8;

/// The pixels of a square: what a channel's difference summed over one is in units of, a
/// code of its mean being this many.
const PIXELS: u32 = SQUARE * SQUARE;

/// How far apart two pictures' squares may lie: half of them within a code, all but a
/// hundredth and all but a thousandth within so many, and each within sixteen.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Tolerance {
    hundredth: u32,
    thousandth: u32,
}

impl Tolerance {
    /// Frames drawn at their window's size.
    pub const WHOLE: Self = Self {
        hundredth: 4 * PIXELS + PIXELS / 2,
        thousandth: 8 * PIXELS,
    };
    /// Frames stretched onto a larger window, which spreads what an edge's samples left.
    pub const STRETCHED: Self = Self {
        hundredth: 6 * PIXELS,
        thousandth: MOST,
    };
}

/// The most any square may differ by. A crest narrower than a pixel is drawn by the
/// samples it covers in one engine, and in the other by whichever pixel's middle it lies
/// on: one crossing a square moves its mean by an eighth of how it stands out from what is
/// behind it, which is seldom by more than half of what a channel holds.
const MOST: u32 = 16 * PIXELS;

/// How far apart two pictures lie: the most any channel's sum over a square differs by, of
/// the middle square, of the last but a hundredth and but a thousandth of them, and of the
/// farthest apart.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Likeness {
    half: u32,
    hundredth: u32,
    thousandth: u32,
    farthest: u32,
}

impl Likeness {
    /// How near two pictures `extent` pixels big lie, `at` answering both their pixels at a
    /// column and row. A square is left out where any of its pixels answers none; `None`
    /// where every one is.
    pub fn between(
        (width, height): (u32, u32),
        at: impl Fn(u32, u32) -> Option<(Pixel, Pixel)>,
    ) -> Option<Self> {
        let mut apart: Vec<u32> = (0..height / SQUARE)
            .flat_map(|row| (0..width / SQUARE).map(move |column| (column, row)))
            .filter_map(|(column, row)| square((column * SQUARE, row * SQUARE), &at))
            .collect();
        apart.sort_unstable_by(|a, b| b.cmp(a));
        Some(Self {
            half: *apart.get(apart.len() / 2)?,
            hundredth: *apart.get(apart.len() / 100)?,
            thousandth: *apart.get(apart.len() / 1000)?,
            farthest: *apart.first()?,
        })
    }

    /// Whether they lie as near as `tolerance` asks.
    #[must_use]
    pub const fn within(self, tolerance: Tolerance) -> bool {
        self.half <= PIXELS
            && self.hundredth <= tolerance.hundredth
            && self.thousandth <= tolerance.thousandth
            && self.farthest <= MOST
    }
}

/// The most any channel's sum over the square from `left`, `top` differs by between two
/// pictures, `None` where `at` leaves a pixel of it out.
fn square(
    (left, top): (u32, u32),
    at: &impl Fn(u32, u32) -> Option<(Pixel, Pixel)>,
) -> Option<u32> {
    let mut sums = [0i32; 3];
    for y in top..top + SQUARE {
        for x in left..left + SQUARE {
            let (a, b) = at(x, y)?;
            for (sum, (a, b)) in sums.iter_mut().zip([(a.r, b.r), (a.g, b.g), (a.b, b.b)]) {
                *sum += i32::from(a) - i32::from(b);
            }
        }
    }
    sums.iter().map(|sum| sum.unsigned_abs()).max()
}

/// In codes of a channel's mean, to a tenth.
impl fmt::Display for Likeness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let codes = |sum: u32| (sum / PIXELS, sum % PIXELS * 10 / PIXELS);
        for (share, sum) in [
            ("half the squares lie", self.half),
            (" codes apart, a hundredth", self.hundredth),
            (", a thousandth", self.thousandth),
            (", one", self.farthest),
        ] {
            let (whole, tenths) = codes(sum);
            write!(f, "{share} {whole}.{tenths}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    const EXTENT: (u32, u32) = (160, 80);

    fn grey(level: u8) -> Pixel {
        Pixel {
            r: level,
            g: level,
            b: level,
            a: 255,
        }
    }

    /// An edge a pixel along from where the other engine put it is no difference that
    /// counts; the same share of the picture drawn wrong is.
    #[test]
    fn where_an_edge_falls_evens_out_and_what_is_drawn_does_not() {
        let edge = |column: u32| move |x: u32| grey(if x < column { 60 } else { 90 });
        let (a, b) = (edge(83), edge(84));
        let moved = Likeness::between(EXTENT, |x, _| Some((a(x), b(x)))).expect("compared");
        assert!(moved.within(Tolerance::WHOLE), "{moved}");
        let shown = |x: u32| grey(if (80..88).contains(&x) { 90 } else { 60 });
        let wrong = Likeness::between(EXTENT, |x, _| Some((shown(x), grey(60)))).expect("compared");
        assert!(!wrong.within(Tolerance::STRETCHED), "{wrong}");
    }

    /// Each of the four measures is held to on its own.
    #[test]
    fn every_share_of_the_squares_is_held_to() {
        // Of 2,000 squares, the first `far` in reading order differ by `by` in one channel.
        let (width, height) = (400, 320);
        let picture = |far: u32, by: u8| {
            Likeness::between((width, height), |x, y| {
                let nth = y / SQUARE * (width / SQUARE) + x / SQUARE;
                let mut drawn = grey(100);
                drawn.g += if nth < far { by } else { 0 };
                Some((drawn, grey(100)))
            })
            .expect("compared")
        };
        let whole = |far, by| picture(far, by).within(Tolerance::WHOLE);
        let stretched = |far, by| picture(far, by).within(Tolerance::STRETCHED);
        assert!(whole(2000, 1) && !whole(1001, 2), "half lie within a code");
        assert!(
            whole(20, 5) && !whole(21, 5),
            "all but a hundredth within 4.5"
        );
        assert!(stretched(21, 6) && !stretched(21, 7), "or six");
        assert!(
            whole(3, 8) && whole(2, 9) && !whole(3, 9),
            "and but a thousandth in eight"
        );
        assert!(stretched(20, 16) && whole(1, 16), "and every one within 16");
        assert!(!stretched(1, 17) && !whole(1, 17));
        assert_eq!(
            picture(3, 5).to_string(),
            "half the squares lie 0.0 codes apart, a hundredth 0.0, a thousandth 5.0, one 5.0"
        );
    }

    /// A square with a pixel that is not the picture's is not compared, and a picture with
    /// none that is has no likeness to state.
    #[test]
    fn a_square_only_part_the_pictures_own_is_left_out() {
        let of = 8..16;
        let beside = Likeness::between(EXTENT, |x, y| {
            let lit = of.contains(&x) && of.contains(&y);
            ((x, y) != (15, 9)).then(|| (grey(if lit { 200 } else { 9 }), grey(9)))
        });
        assert_eq!(
            beside,
            Some(Likeness {
                half: 0,
                hundredth: 0,
                thousandth: 0,
                farthest: 0
            })
        );
        assert_eq!(Likeness::between(EXTENT, |_, _| None), None);
        assert_eq!(
            Likeness::between((SQUARE - 1, 80), |_, _| Some((grey(1), grey(1)))),
            None
        );
    }
}
