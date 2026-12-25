//! Which texels a sample reads: the texel a coordinate falls in, how an
//! address mode wraps it, the layer an arrayed coordinate names, what its
//! derivatives make it cover, the levels a level of detail reads, and where a
//! direction meets a cube — its face, its place there, and the face a texel
//! past an edge lies on. The software device samples by these rules, and a
//! device's model reads its hardware's lookups by them, so the two pick the
//! same texels.

use tairix_util::mathf;

use crate::sampler::{AddressMode, MAX_LOD_BIAS};

/// The texel the texel-space coordinate `x` falls in: its floor, held well
/// within an `i64`, so a wild coordinate wraps or clamps like any other.
#[must_use]
pub fn texel_index(x: f64) -> i64 {
    let floored = mathf::floor(x);
    if floored >= 9.0e18 {
        i64::MAX / 4
    } else if floored <= -9.0e18 {
        i64::MIN / 4
    } else {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a whole number within an i64, held there above"
        )]
        let index = floored as i64;
        index
    }
}

/// `i` wrapped into `0..n` as `mode` addresses it; `None` for the border.
#[must_use]
pub fn wrap(i: i64, n: u32, mode: AddressMode) -> Option<u32> {
    let n = i64::from(n.max(1));
    let mirror = |a: i64| if a >= 0 { a } else { -(1 + a) };
    let wrapped = match mode {
        AddressMode::Repeat => i.rem_euclid(n),
        AddressMode::MirroredRepeat => (n - 1) - mirror(i.rem_euclid(2 * n) - n),
        AddressMode::ClampToEdge => i.clamp(0, n - 1),
        AddressMode::MirrorClampToEdge => mirror(i).clamp(0, n - 1),
        AddressMode::ClampToBorder => {
            if (0..n).contains(&i) {
                i
            } else {
                return None;
            }
        }
    };
    u32::try_from(wrapped).ok()
}

/// `x`, a whole number, as a `u32`: zero below one or for `NaN`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is held within a u32 first"
)]
fn whole(x: f64) -> u32 {
    if x.is_nan() || x <= 0.0 {
        0
    } else if x >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        x as u32
    }
}

/// The layer of `layers` an arrayed coordinate names: rounded to even and
/// held to them.
#[must_use]
pub fn layer(coordinate: f64, layers: u32) -> u32 {
    whole(mathf::round_even(coordinate).clamp(0.0, f64::from(layers.max(1) - 1)))
}

/// The levels past a view's base a sample reads.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Levels {
    /// One.
    One(u32),
    /// Two, the second weighted `toward`.
    Two {
        /// The finer.
        low: u32,
        /// The coarser: the finer where it is the last.
        high: u32,
        /// The second's weight.
        toward: f64,
    },
}

impl Levels {
    /// The level read, one between the two where they are blended: what a
    /// query of a sample's level answers.
    #[must_use]
    pub fn read(self) -> f64 {
        match self {
            Self::One(level) => f64::from(level),
            Self::Two { low, toward, .. } => f64::from(low) + toward,
        }
    }
}

/// The level of detail of a sample whose coordinate does not change from one
/// pixel to the next: the least a shader can hold.
const STILL: f64 = f32::MIN as f64;

/// What a sample covers of the first level its view sees.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Footprint {
    /// The level of detail it is read at, before its sampler's bias.
    pub level: f64,
    /// The places along its longer side it averages: more than one for a
    /// sampler that filters anisotropically alone.
    pub probes: u32,
    /// Whether its longer side is the change along a row of pixels, not down
    /// a column.
    pub along_row: bool,
}

impl Footprint {
    /// That of a sample given its level of detail.
    #[must_use]
    pub const fn at(level: f64) -> Self {
        Self {
            level,
            probes: 1,
            along_row: false,
        }
    }

    /// That of a sample whose coordinate changes by `rates` from one pixel to
    /// the next along a row and down a column, of a level `size` texels along
    /// each axis: as many places along its longer side as it is times as long
    /// as its shorter, up to `anisotropy` and to the texels it covers, each
    /// read at the level that share of the side covers a texel of.
    #[must_use]
    pub fn of([row, column]: [[f64; 3]; 2], size: [u32; 3], anisotropy: u32) -> Self {
        let length = |rates: [f64; 3]| {
            let squares = rates.iter().zip(size).fold(0.0, |sum, (rate, side)| {
                let texels = rate * f64::from(side);
                sum + texels * texels
            });
            mathf::sqrt(squares)
        };
        let (row, column) = (length(row), length(column));
        let along_row = row > column;
        let (most, least) = if along_row {
            (row, column)
        } else {
            (column, row)
        };
        if most.is_nan() || most <= 0.0 {
            return Self::at(STILL);
        }
        let probes = whole(mathf::ceil(mathf::fmin(most / least, most)))
            .min(anisotropy)
            .max(1);
        Self {
            level: mathf::log2(most / f64::from(probes)),
            probes,
            along_row,
        }
    }

    /// How far along its longer side, of one, its place `probe` lies from its
    /// middle.
    #[must_use]
    pub fn shift(self, probe: u32) -> f64 {
        f64::from(probe + 1) / f64::from(self.probes + 1) - 0.5
    }
}

/// The level of detail `level` moved by `bias`, itself held to
/// [`MAX_LOD_BIAS`] either way, before and after it is held to `range`; one
/// that is no number is nought.
#[must_use]
pub fn level_of_detail(level: f64, bias: f64, range: [f32; 2]) -> (f64, f64) {
    let most = f64::from(MAX_LOD_BIAS);
    let moved = level + bias.clamp(-most, most);
    let moved = if moved.is_nan() { 0.0 } else { moved };
    let [least, most] = range.map(f64::from);
    (moved, mathf::fmin(mathf::fmax(moved, least), most))
}

/// The levels of `levels` a sample of level of detail `lambda` reads: two
/// blended where `linear`, else the nearest, a tie going to the finer.
#[must_use]
pub fn levels(lambda: f64, levels: u32, linear: bool) -> Levels {
    let last = levels.max(1) - 1;
    let d = lambda.clamp(0.0, f64::from(last));
    if linear && last > 0 {
        let low = mathf::floor(d);
        let finer = whole(low);
        Levels::Two {
            low: finer,
            high: (finer + 1).min(last),
            toward: d - low,
        }
    } else {
        Levels::One(whole(mathf::ceil(d + 0.5) - 1.0))
    }
}

/// The face of a cube the direction `(x, y, z)` meets: its major axis and
/// that axis's sign, a tie going to the earlier axis.
fn major_face(x: f64, y: f64, z: f64) -> u32 {
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (axis, value) = if ax >= ay && ax >= az {
        (0, x)
    } else if ay >= az {
        (2, y)
    } else {
        (4, z)
    };
    if value >= 0.0 {
        axis
    } else {
        axis + 1
    }
}

/// A direction's components on cube face `face`: along the face's `s` and
/// `t`, and along its major axis, signed so a direction meeting the face is
/// positive there.
fn on_face(face: u32, [x, y, z]: [f64; 3]) -> [f64; 3] {
    match face {
        0 => [-z, -y, x],
        1 => [z, -y, -x],
        2 => [x, z, y],
        3 => [x, -z, -y],
        4 => [x, -y, z],
        _ => [-x, -y, -z],
    }
}

/// A cube's face for the direction `(x, y, z)`, and the direction's place
/// on it in `0..=1` along each of its axes.
#[must_use]
pub fn cube_face(x: f64, y: f64, z: f64) -> (u32, f64, f64) {
    let face = major_face(x, y, z);
    let [sc, tc, ma] = on_face(face, [x, y, z]);
    let ma = if ma > 0.0 { ma } else { 1.0 };
    (
        face,
        f64::midpoint(sc / ma, 1.0),
        f64::midpoint(tc / ma, 1.0),
    )
}

/// The derivatives `d` of the cube direction `r` carried onto the face `r`
/// meets, along its `s` and `t`: the place on a face is a quotient of the
/// direction's components, and changes as both of them do.
#[must_use]
pub fn face_derivatives(r: [f64; 3], d: [f64; 3]) -> [f64; 2] {
    let face = major_face(r[0], r[1], r[2]);
    let [sc, tc, ma] = on_face(face, r);
    let [dsc, dtc, dma] = on_face(face, d);
    if ma <= 0.0 || ma.is_nan() {
        return [0.0; 2];
    }
    let along = |c: f64, dc: f64| 0.5 * (dc * ma - c * dma) / (ma * ma);
    [along(sc, dsc), along(tc, dtc)]
}

/// The texel `(i, j)` of `face`, a face `side` square, carried onto the
/// face its centre's direction meets where it lies past an edge: the face it
/// is on, and its place there.
#[must_use]
pub fn cube_texel(face: u32, i: i64, j: i64, side: u32) -> (u32, u32, u32) {
    let last = i64::from(side.max(1)) - 1;
    let within = |index: i64| u32::try_from(index.clamp(0, last)).unwrap_or(0);
    if (0..=last).contains(&i) && (0..=last).contains(&j) {
        return (face, within(i), within(j));
    }
    let width = f64::from(side.max(1));
    // A footprint reaches one texel past the face at most.
    let axis = |index: i64| {
        let index = i32::try_from(index.clamp(-1, last + 1)).unwrap_or(0);
        (2.0 * (f64::from(index) + 0.5)) / width - 1.0
    };
    let (sc, tc) = (axis(i), axis(j));
    let direction = match face {
        0 => [1.0, -tc, -sc],
        1 => [-1.0, -tc, sc],
        2 => [sc, 1.0, tc],
        3 => [sc, -1.0, -tc],
        4 => [sc, -tc, 1.0],
        _ => [-sc, -tc, -1.0],
    };
    let (beside, across, down) = cube_face(direction[0], direction[1], direction[2]);
    (
        beside,
        within(texel_index(across * width)),
        within(texel_index(down * width)),
    )
}

#[cfg(test)]
#[path = "addressing_tests.rs"]
mod tests;
