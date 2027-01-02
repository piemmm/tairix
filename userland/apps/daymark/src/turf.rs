//! The turf near the eye, drawn a blade at a time: a square of it worked out once and laid
//! over the ground again and again, turned and turned over so none is seen to come round.

use alloc::vec::Vec;

use tairix_mix::{mix32, next_key, unit};
use tairix_util::fallible;
use tairix_util::mathf::{self, byte, hypot, real, single};
use tairix_util::space::Vec3;

use crate::frame::Camera;
use crate::land::Land;
use crate::Refused;

/// The metres a side of a square of turf.
pub(crate) const SQUARE: f64 = 5.0;

/// The metres past which no blade is drawn.
pub(crate) const REACH: f32 = 42.0;

/// The tallest a blade stands, in metres.
pub(crate) const TALLEST: f64 = 0.62;

/// The blades of a tuft, and the metres about its middle they stand in.
const BLADES: usize = 5;
const ROUND: f64 = 0.085;

/// A cut of the square for one distance: how far off it is laid to, its tufts, the corners
/// of each of its blades and how many times as wide as they are they are drawn.
struct Cut {
    far: f64,
    tufts: usize,
    corners: usize,
    wide: f64,
}

/// The cuts, the nearest first. Each is the first tufts of the last.
const CUTS: [Cut; COUNT] = [
    Cut {
        far: 9.0,
        tufts: 760,
        corners: 5,
        wide: 1.0,
    },
    Cut {
        far: 21.0,
        tufts: 400,
        corners: 3,
        wide: 1.5,
    },
    Cut {
        far: REACH as f64,
        tufts: 170,
        corners: 3,
        wide: 2.3,
    },
];
pub(crate) const COUNT: usize = 3;

/// One corner of a blade: where the blade stands in its square, each side a sixteen-bit
/// share; which way it leans, how tall it stands and how far off it is seen; how far up and
/// to which side of it the corner is, its hue and its flower.
pub(crate) type Corner = [u8; 12];

/// The blades of the square, by [`CUTS`]' corners and order.
#[derive(Debug)]
pub(crate) struct Blades {
    pub(crate) corners: Vec<Corner>,
    pub(crate) order: Vec<u16>,
}

/// A blade as it grows.
#[derive(Copy, Clone)]
struct Blade {
    at: (f64, f64),
    leans: (f64, f64),
    tall: f64,
    hue: f64,
    flower: f64,
}

/// The tufts of the square, each its blades.
fn tufts() -> impl Iterator<Item = (usize, [Blade; BLADES])> {
    let mut key = mix32(0x6ea5_5e5d);
    let mut draw = move || {
        key = next_key(key);
        unit(mix32(key))
    };
    (0..CUTS[0].tufts).map(move |tuft| {
        let middle = (draw(), draw());
        let (flowers, tall) = (draw() < 0.045, draw());
        let blades = core::array::from_fn(|_| {
            let round = core::f64::consts::TAU * draw();
            let off = ROUND / SQUARE;
            let flower = if flowers && draw() < 0.4 {
                0.1 + 0.9 * draw()
            } else {
                0.0
            };
            let more = if flower > 0.0 { 1.35 } else { 1.0 };
            Blade {
                at: (
                    wrapped(middle.0 + (draw() - 0.5) * 2.0 * off),
                    wrapped(middle.1 + (draw() - 0.5) * 2.0 * off),
                ),
                leans: (mathf::cos(round), mathf::sin(round)),
                tall: (0.10 + 0.17 * draw() + 0.15 * tall) * more,
                hue: draw(),
                flower,
            }
        });
        (tuft, blades)
    })
}

/// `at` within a square whose far side is its near one.
fn wrapped(at: f64) -> f64 {
    at - mathf::floor(at)
}

/// How far off tuft `tuft` is drawn: to where the cuts that hold it end, each a little
/// nearer than the last so a square never thins all at once.
fn gone(tuft: usize) -> f64 {
    let cut = CUTS
        .iter()
        .rposition(|cut| tuft < cut.tufts)
        .unwrap_or_default();
    let next = CUTS.get(cut + 1).map_or(0, |next| next.tufts);
    let share = real(tuft - next) / real(CUTS[cut].tufts - next);
    let near = if cut == 0 { 4.5 } else { CUTS[cut - 1].far };
    CUTS[cut].far + (near - CUTS[cut].far) * share
}

impl Blades {
    /// The square's blades for the cut `which`.
    pub(crate) fn new(which: usize) -> Result<Self, Refused> {
        // A tip and a middle over its foot, or a tip alone.
        const TALL: [(f64, f64); 5] = [(0.0, 0.0), (0.0, 1.0), (0.5, 0.0), (0.5, 1.0), (1.0, 0.5)];
        const SHORT: [(f64, f64); 3] = [(0.0, 0.0), (0.0, 1.0), (1.0, 0.5)];
        let cut = &CUTS[which];
        let blades = cut.tufts * BLADES;
        let (mut corners, mut order) = (Vec::new(), Vec::new());
        let (shape, each): (&[(f64, f64)], &[u16]) = if cut.corners == TALL.len() {
            (&TALL, &[0, 1, 2, 1, 3, 2, 2, 3, 4])
        } else {
            (&SHORT, &[0, 1, 2])
        };
        if !fallible::reserve(&mut corners, blades * shape.len())
            || !fallible::reserve(&mut order, blades * each.len())
        {
            return Err(Refused::Memory);
        }
        for (tuft, blades) in tufts().take(cut.tufts) {
            let far = byte(gone(tuft) / f64::from(REACH));
            for blade in blades {
                let first = u16::try_from(corners.len()).map_err(|_| Refused::Shape)?;
                let sixteen = |share: f64| {
                    let whole = mathf::round_i32(share * 65_535.0);
                    u16::try_from(whole).unwrap_or(u16::MAX).to_le_bytes()
                };
                let (x, z) = (sixteen(blade.at.0), sixteen(blade.at.1));
                for &(up, side) in shape {
                    // A flower's head is wider than its stalk.
                    let wide = if blade.flower > 0.0 && up > 0.0 {
                        1.0
                    } else {
                        0.62
                    };
                    corners.push([
                        x[0],
                        x[1],
                        z[0],
                        z[1],
                        byte(0.5 + 0.5 * blade.leans.0),
                        byte(0.5 + 0.5 * blade.leans.1),
                        byte(blade.tall / TALLEST),
                        far,
                        byte(up),
                        byte(0.5 + (side - 0.5) * wide),
                        byte(blade.hue),
                        byte(blade.flower),
                    ]);
                }
                order.extend(each.iter().map(|corner| first + corner));
            }
        }
        Ok(Self { corners, order })
    }
}

/// A square where it is laid: its middle, how far its hue is from the ground's, how many
/// times as wide as they are its blades are drawn, and the ways its own two sides lie over
/// the ground, a square long.
pub(crate) type Square = [f32; 8];

/// The squares of turf a view draws: of each cut, those clear of every shadow cast and
/// those not.
#[derive(Debug, Default)]
pub(crate) struct Laid(pub(crate) [[Vec<Square>; 2]; COUNT]);

impl Laid {
    /// Lay the turf `camera` sees of `land`, `shaded` telling where a shadow may fall.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub(crate) fn lay(
        &mut self,
        land: &Land,
        camera: &Camera,
        shaded: impl Fn(Vec3, f64) -> bool,
    ) -> Result<(), Refused> {
        for list in self.0.iter_mut().flatten() {
            list.clear();
        }
        let eye = camera.eye;
        let reach = f64::from(REACH);
        if eye.y - land.height((eye.x, eye.z)).max(0.0) > reach {
            return Ok(());
        }
        let first = |at: f64| mathf::round_i32(mathf::floor((at - reach) / SQUARE));
        let across = mathf::round_i32(2.0 * reach / SQUARE) + 1;
        for row in first(eye.z)..first(eye.z) + across {
            for column in first(eye.x)..first(eye.x) + across {
                let middle = (
                    SQUARE * (f64::from(column) + 0.5),
                    SQUARE * (f64::from(row) + 0.5),
                );
                let ground = land.height(middle);
                let away = hypot(hypot(middle.0 - eye.x, middle.1 - eye.z), ground - eye.y);
                let near = away - 0.7 * SQUARE;
                let Some(cut) = CUTS.iter().position(|cut| near < cut.far) else {
                    continue;
                };
                if ground < 3.0 || bare(land, middle) {
                    continue;
                }
                let half = Vec3::new(0.5 * SQUARE, 4.0, 0.5 * SQUARE);
                let at = Vec3::new(middle.0, ground, middle.1);
                if !camera.sees(at - half, at + half) {
                    continue;
                }
                let key = mix32(column.cast_unsigned().wrapping_mul(0x9e37) ^ row.cast_unsigned());
                let flip = |bit: u32| if key >> bit & 1 == 0 { SQUARE } else { -SQUARE };
                // Its sides along the ground's either way round, each either way up.
                let (one, other) = (flip(0), flip(1));
                let ways = if key >> 2 & 1 == 0 {
                    [one, 0.0, 0.0, other]
                } else {
                    [0.0, one, other, 0.0]
                };
                let list = &mut self.0[cut][usize::from(shaded(at, SQUARE))];
                list.try_reserve(1)?;
                let hue = unit(key.rotate_right(8)) * 0.18 - 0.09;
                let lies = [middle.0, middle.1, hue, CUTS[cut].wide];
                let mut square = Square::default();
                square.copy_from_slice([lies, ways].map(|four| four.map(single)).as_flattened());
                list.push(square);
            }
        }
        Ok(())
    }
}

/// Whether nothing grows about `middle`.
fn bare(land: &Land, middle: (f64, f64)) -> bool {
    let off = 0.4 * SQUARE;
    (0..5).all(|at| {
        let (x, z) = [
            (0.0, 0.0),
            (off, off),
            (-off, off),
            (off, -off),
            (-off, -off),
        ][at];
        let cover = land.cover(land.nearest((middle.0 + x, middle.1 + z)));
        cover.rock * 1.5 + cover.sand + cover.road > 0.6
    })
}

const _: () = assert!(
    CUTS[0].tufts * BLADES * CUTS[0].corners <= 1 << 16,
    "sixteen bits number them"
);

#[cfg(test)]
#[path = "turf_tests.rs"]
mod tests;
