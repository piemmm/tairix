//! The grain of what the land and the tower are made of: a square of each, tiling without
//! a seam, as it tilts, how light it is and how deep.

use alloc::vec::Vec;

use tairix_noise::{cells2_tiled, noise2_tiled, smoothstep};
use tairix_parallel::{for_each_band, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{byte, clamp, fmin, real, round_i32, sin};

use crate::halved::{halvings, mean_bytes, Halved};
use crate::Refused;

/// What each layer is the grain of.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Of {
    /// Turf, seen from above.
    Turf,
    /// The cliffs' rock.
    Rock,
    /// Sand, rippled by the tide.
    Sand,
    /// Limewash over rough stone.
    Limewash,
    /// The lace foam leaves on water.
    Foam,
    /// The face of a stone, a stride across.
    Stone,
}

impl Of {
    /// The layer it is kept in.
    pub(crate) const fn layer(self) -> f32 {
        self as u8 as f32
    }
}

/// Every layer, in order.
pub const LAYERS: [Of; 6] = [
    Of::Turf,
    Of::Rock,
    Of::Sand,
    Of::Limewash,
    Of::Foam,
    Of::Stone,
];

const _: () = {
    let mut at = 0;
    while at < LAYERS.len() {
        assert!(
            LAYERS[at] as usize == at,
            "each is kept in the order it is told in"
        );
        at += 1;
    }
};

/// The texels a side of a layer.
pub const SIDE: usize = 512;

/// One of them, as a share of its side.
#[allow(
    clippy::cast_precision_loss,
    reason = "a layer's side, which a single counts exactly"
)]
pub(crate) const TEXEL: f32 = 1.0 / SIDE as f32;

/// A layer's texel: how far its surface tilts along each side, half of 255 where it does
/// not; how light it is; and how high it stands.
pub type Texel = [u8; 4];

/// Octaves of tiling noise from `period` cells a side on, each half the last's size and
/// strength, each of them `shaped`.
pub(crate) fn octaves(
    at: (f64, f64),
    (period, count, seed): (u32, u32, u32),
    shaped: impl Fn(f64) -> f64,
) -> f64 {
    drawn_out(at, ((period, period), count, seed), shaped)
}

/// The same, drawn out one way: from so many cells across and so many down.
pub(crate) fn drawn_out(
    (u, v): (f64, f64),
    (mut period, count, seed): ((u32, u32), u32, u32),
    shaped: impl Fn(f64) -> f64,
) -> f64 {
    let (mut sum, mut total, mut weight) = (0.0, 0.0, 1.0);
    for octave in 0..count {
        let (x, z) = (u * f64::from(period.0), v * f64::from(period.1));
        sum += weight * shaped(noise2_tiled(x, z, period, seed + octave));
        total += weight;
        weight *= 0.5;
        period = (2 * period.0, 2 * period.1);
    }
    sum / total
}

/// Turf and rock as the wallpaper has them, [`SIDE`] texels a side: `cargo xtask surfaces`
/// learns them from it.
const TURF: &[u8; SIDE * SIDE] = include_bytes!("../surfaces/turf.grey");
const ROCK: &[u8; SIDE * SIDE] = include_bytes!("../surfaces/rock.grey");

/// How high and how light a learnt surface is at `(u, v)`: what is lighter stands higher,
/// near enough, where the light came from beside whoever looked.
fn learnt(surface: &[u8; SIDE * SIDE], (u, v): (f64, f64)) -> (f64, f64) {
    let side = real(SIDE);
    let place = |at: f64| round_i32(at * side).unsigned_abs() as usize % SIDE;
    let (x, y) = (place(u), place(v));
    let at = |dx: usize, dy: usize| {
        f64::from(surface[((y + dy) % SIDE) * SIDE + (x + dx) % SIDE]) / 255.0
    };
    // Its heights are smoother than its light, or every speck would be a pit.
    let last = SIDE - 1;
    let beside = at(1, 0) + at(last, 0) + at(0, 1) + at(0, last);
    let across = at(1, 1) + at(last, 1) + at(1, last) + at(last, last);
    let light = at(0, 0);
    (0.25 * light + 0.125 * beside + 0.0625 * across, light)
}

impl Of {
    /// How high it stands and how light it is at `(u, v)` of its square.
    fn at(self, (u, v): (f64, f64)) -> (f64, f64) {
        match self {
            Self::Turf => learnt(TURF, (u, v)),
            Self::Rock => learnt(ROCK, (u, v)),
            Self::Sand => {
                // Grains, and the faintest of ripples where the wind has been over them.
                let bent = octaves((u, v), (3, 3, 161), |n| n);
                let ripple = sin((21.0 * u + 2.6 * bent) * core::f64::consts::TAU);
                let speckled = octaves((u, v), (128, 2, 171), |n| n);
                let high = 0.5 + 0.035 * ripple * (0.5 + bent) + 0.05 * bent + 0.05 * speckled;
                (high, 0.5 + 0.05 * bent + 0.11 * speckled)
            }
            Self::Limewash => {
                // Courses of stone, showing faintly through.
                let rows = 12.0;
                let row = v * rows;
                let course = row - tairix_util::mathf::floor(row);
                let shift = if tairix_util::mathf::floor(row) % 2.0 < 1.0 {
                    0.0
                } else {
                    0.5
                };
                let along = u * 6.0 + shift;
                let stone = along - tairix_util::mathf::floor(along);
                let joint = |at: f64, wide: f64| smoothstep(0.0, wide, fmin(at, 1.0 - at));
                let worn = octaves((u, v), (9, 4, 181), |n| n);
                let joints = joint(course, 0.10) * joint(stone, 0.05);
                let high = 0.45 + 0.28 * joints + 0.30 * worn;
                (high, 0.50 + 0.05 * joints + 0.14 * worn)
            }
            Self::Foam => {
                // Bubbles gathered round the clear water between them, large and small.
                let bent = |seed| 0.05 * octaves((u, v), (5, 3, seed), |n| n);
                let (x, z) = (u + bent(191), v + bent(193));
                let lace = |cells: u32, seed: u32| {
                    let of = f64::from(cells);
                    let held = cells2_tiled(x * of, z * of, cells, seed, 1.0);
                    1.0 - smoothstep(0.02, 0.26, held.wall())
                };
                let web = clamp(
                    0.62 * lace(7, 197) + 0.45 * lace(15, 199) + 0.3 * lace(33, 211),
                    0.0,
                    1.0,
                );
                let drawn = octaves((u, v), (6, 4, 223), |n| n);
                (web, clamp(web * 0.75 + 0.35 * drawn + 0.1, 0.0, 1.0))
            }
            Self::Stone => {
                // Beds run along it and have parted here and there, and it is worn into
                // hollows between, pale where it has lately broken.
                let worn = octaves((u, v), (4, 7, 229), |n| n);
                let beds = drawn_out((u, v), ((3, 14), 6, 241), |n| n);
                let broken = drawn_out((u, v), ((5, 9), 6, 251), |n| 1.0 - 2.0 * n.abs());
                let parting = drawn_out((u, v), ((2, 7), 5, 263), |n| n);
                let open = smoothstep(-0.05, 0.35, octaves((u, v), (3, 2, 269), |n| n));
                let crack = open * (1.0 - smoothstep(0.0, 0.045, parting.abs()));
                let speckled = octaves((u, v), (80, 3, 257), |n| n);
                let high = 0.24 + 0.30 * worn + 0.24 * beds + 0.40 * broken + 0.08 * speckled
                    - 0.30 * crack;
                let light = 0.12 + 0.12 * worn + 0.24 * beds + 0.44 * broken + 0.26 * speckled
                    - 0.30 * crack;
                (clamp(high, 0.0, 1.0), clamp(light, 0.0, 1.0))
            }
        }
    }

    /// How steep its height makes it.
    const fn relief(self) -> f64 {
        match self {
            Self::Turf => 2.6,
            Self::Rock => 3.4,
            Self::Sand => 7.0,
            Self::Limewash => 5.0,
            Self::Foam => 3.0,
            Self::Stone => 11.0,
        }
    }
}

/// The grain of everything: every layer and every halving of it.
#[derive(Debug)]
pub struct Grain {
    side: usize,
    /// The texels of each level, each its layers one after another.
    levels: Halved<Texel>,
}

impl Grain {
    /// Every layer, `side` texels a side: a power of two.
    ///
    /// # Errors
    ///
    /// [`Refused::Shape`] for another side, and [`Refused::Memory`] where there is no room.
    pub fn new(side: usize, runner: &dyn JobRunner) -> Result<Self, Refused> {
        if !side.is_power_of_two() || side < 2 {
            return Err(Refused::Shape);
        }
        let area = side * side;
        let mut heights =
            fallible::filled(LAYERS.len() * area, (0.0f32, 0.0f32)).ok_or(Refused::Memory)?;
        for_each_band(runner, &mut heights, (0, side), &|row, heights| {
            let of = LAYERS[row / side];
            for (column, held) in heights.iter_mut().enumerate() {
                let at = (real(column) / real(side), real(row % side) / real(side));
                let (high, light) = of.at(at);
                *held = (
                    tairix_util::mathf::single(high),
                    tairix_util::mathf::single(light),
                );
            }
        });
        let mut whole = fallible::filled(heights.len(), [0; 4]).ok_or(Refused::Memory)?;
        for_each_band(runner, &mut whole, (0, side), &|row, texels| {
            let of = LAYERS[row / side];
            let layer = &heights[(row / side) * area..][..area];
            let row = row % side;
            let relief = of.relief() * real(side) / real(SIDE);
            for (column, texel) in texels.iter_mut().enumerate() {
                let at = |column: usize, row: usize| {
                    f64::from(layer[(row % side) * side + column % side].0)
                };
                let across = relief * (at(column + side - 1, row) - at(column + 1, row));
                let away = relief * (at(column, row + side - 1) - at(column, row + 1));
                let steep = 1.0 / tairix_util::mathf::sqrt(1.0 + across * across + away * away);
                let (high, light) = layer[row * side + column];
                *texel = [
                    0.5 + 0.5 * across * steep,
                    0.5 + 0.5 * away * steep,
                    f64::from(light),
                    f64::from(high),
                ]
                .map(byte);
            }
        });
        let levels = halvings(whole, (side, side), mean_bytes)?;
        Ok(Self { side, levels })
    }

    /// The texels a side of its layers.
    #[must_use]
    pub const fn side(&self) -> usize {
        self.side
    }

    /// Its levels, each layer of one after another.
    #[must_use]
    pub fn levels(&self) -> &[Vec<Texel>] {
        &self.levels
    }
}

#[cfg(test)]
#[path = "grain_tests.rs"]
mod tests;
