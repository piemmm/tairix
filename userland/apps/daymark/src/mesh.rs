//! What the scene's vertices are: the land's patches and the sea's rings, and which of the
//! patches a view draws.

use alloc::vec::Vec;

use tairix_util::fallible;
use tairix_util::mathf::{self, cos, fmax, fmin, half_within, hypot, real, sin, single};
use tairix_util::space::Vec3;

use crate::frame::Camera;
use crate::land::{Land, CORNER, SIDE};
use crate::Refused;

/// The squares a side of one patch of the land.
const SQUARES: u16 = 16;
/// The same as a single.
pub(crate) const PATCH: f32 = SQUARES as f32;

/// How many times as far as a patch is wide it is drawn at.
pub(crate) const REACH: f32 = 4.0;

/// The metres a side of the finest patch, and how many times over one is halved: the
/// coarsest are as wide as half the land.
const FINEST: f64 = 16.0;
const HALVINGS: usize = 6;

/// How deep the ground may lie with none of it seen for the water.
const HIDDEN: f32 = -1.6;

/// A patch's grid: each vertex's place in it, and the triangles between them.
pub(crate) fn patch() -> Result<(Vec<[u16; 2]>, Vec<u16>), Refused> {
    let side = SQUARES + 1;
    let mut places = Vec::new();
    let mut corners = Vec::new();
    if !fallible::reserve(&mut places, usize::from(side * side))
        || !fallible::reserve(&mut corners, 6 * usize::from(SQUARES * SQUARES))
    {
        return Err(Refused::Memory);
    }
    let along = |at: u16| half_within(f32::from(at) / PATCH);
    for row in 0..side {
        places.extend((0..side).map(|column| [along(column), along(row)]));
    }
    for row in 0..SQUARES {
        for column in 0..SQUARES {
            let at = row * side + column;
            // Each square is cut the way that alternates, so no crease runs across it all.
            let cut = if (row + column) % 2 == 0 {
                [at, at + side, at + 1, at + 1, at + side, at + side + 1]
            } else {
                [at, at + side, at + side + 1, at, at + side + 1, at + 1]
            };
            corners.extend(cut);
        }
    }
    Ok((places, corners))
}

/// A patch as it is drawn: its corner, its side, and how many halvings coarser it is.
pub(crate) type Laid = [f32; 4];

/// What a square a patch may be holds: how low and how high it lies, and whether anything
/// but turf shows in it.
#[derive(Copy, Clone, Debug)]
struct Within {
    low: f32,
    high: f32,
    varied: bool,
}

impl Within {
    const NOTHING: Self = Self {
        low: f32::INFINITY,
        high: f32::NEG_INFINITY,
        varied: false,
    };

    fn and(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
            varied: self.varied || other.varied,
        }
    }
}

/// How much of a place rock, sand or road is before it shows, of a byte's whole.
const SHOWS: [u8; 3] = [32, 8, 8];

/// What every square a patch may be holds, the finest first.
#[derive(Debug)]
pub(crate) struct Bounds(Vec<Vec<Within>>);

/// The patches of the land a view draws: of turf alone and of more, each clear of every
/// shadow cast and not.
pub(crate) type Patches = [[Vec<Laid>; 2]; 2];

impl Bounds {
    /// The bounds of `land`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for them.
    pub(crate) fn new(land: &Land) -> Result<Self, Refused> {
        let patches = SIDE / FINEST;
        let count = mathf::round_i32(patches).unsigned_abs() as usize;
        let mut finest = fallible::filled(count * count, Within::NOTHING).ok_or(Refused::Memory)?;
        let side = land.side();
        for (at, (&height, covers)) in land.heights().iter().zip(land.covers()).enumerate() {
            let (row, column) = (at / side, at % side);
            let square =
                |row: usize, column: usize| (row * count / side) * count + column * count / side;
            let here = &mut finest[square(row, column)];
            *here = here.and(Within {
                low: height,
                high: height,
                varied: false,
            });
            if covers
                .iter()
                .zip(SHOWS)
                .any(|(&cover, shows)| cover > shows)
            {
                // Between texels it shows in the next square too.
                for (down, over) in [(0, 0), (0, 2), (2, 0), (2, 2)] {
                    let near = |at: usize, by: usize| (at + by).saturating_sub(1).min(side - 1);
                    finest[square(near(row, down), near(column, over))].varied = true;
                }
            }
        }
        let mut levels = Vec::new();
        if !fallible::reserve(&mut levels, HALVINGS) {
            return Err(Refused::Memory);
        }
        levels.push(finest);
        let mut count = count;
        while levels.len() < HALVINGS && count > 1 {
            let last = levels.last().map_or(&[][..], Vec::as_slice);
            let half = count / 2;
            let next = fallible::collected(
                half * half,
                (0..half * half).map(|at| {
                    let (row, column) = (2 * (at / half), 2 * (at % half));
                    [(0, 0), (0, 1), (1, 0), (1, 1)]
                        .map(|(down, across)| last[(row + down) * count + column + across])
                        .into_iter()
                        .fold(Within::NOTHING, Within::and)
                }),
            );
            levels.push(next.ok_or(Refused::Memory)?);
            count = half;
        }
        Ok(Self(levels))
    }

    /// Give `out` each patch `camera`, `above` the ground beneath it, sees the land by, the
    /// nearest first and none finer than `coarser` halvings: with its middle, how far from
    /// that it reaches, and whether anything but turf shows in it.
    pub(crate) fn seen(
        &self,
        (camera, above): (&Camera, f64),
        coarser: usize,
        mut out: impl FnMut(Laid, (Vec3, f64), bool) -> Result<(), Refused>,
    ) -> Result<(), Refused> {
        let top = self.0.len() - 1;
        let count = mathf::round_i32(mathf::sqrt(real(self.0[top].len()))).unsigned_abs() as usize;
        let eye = camera.eye;
        // Nearer quarters before farther, so what is hidden is found out early.
        let split = |at: f64, low: f64, half: f64| usize::from(at > low + half);
        let mut waiting = Vec::new();
        for at in 0..count * count {
            fallible::try_push(&mut waiting, (top, at / count, at % count))?;
        }
        while let Some((level, row, column)) = waiting.pop() {
            let side = FINEST * real(1 << level);
            let corner = (CORNER.0 + side * real(column), CORNER.1 + side * real(row));
            let across = mathf::round_i32(SIDE / side).unsigned_abs() as usize;
            let Within { low, high, varied } = self.0[level][row * across + column];
            if high < HIDDEN {
                continue;
            }
            let (low, high) = (f64::from(low), f64::from(high));
            let (near, far) = (
                Vec3::new(corner.0, fmax(low, -3.0), corner.1),
                Vec3::new(corner.0 + side, high, corner.1 + side),
            );
            if !camera.sees(near, far) {
                continue;
            }
            let off = |at: f64, from: f64, to: f64| fmax(fmax(from - at, at - to), 0.0);
            // As the patch's own corners measure it, or its edges would not meet the next's.
            let level_off = (off(eye.x, near.x, far.x), off(eye.z, near.z, far.z));
            let away = hypot(hypot(level_off.0, level_off.1), above);
            // It is cut into quarters while any of it is nearer than they are drawn to.
            let quarters = 0.5 * side * f64::from(REACH);
            if level > coarser && away < quarters {
                let nearest = (
                    split(eye.z, corner.1, 0.5 * side),
                    split(eye.x, corner.0, 0.5 * side),
                );
                for order in [3usize, 2, 1, 0] {
                    let (down, over) = (nearest.0 ^ (order >> 1), nearest.1 ^ (order & 1));
                    let quarter = (level - 1, 2 * row + down, 2 * column + over);
                    fallible::try_push(&mut waiting, quarter)?;
                }
                continue;
            }
            let level = u16::try_from(level).map_err(|_| Refused::Shape)?;
            let laid = [
                single(corner.0),
                single(corner.1),
                single(side),
                f32::from(level),
            ];
            let middle = near.lerp(far, 0.5);
            out(laid, (middle, (far - middle).length()), varied)?;
        }
        Ok(())
    }

    /// Whether the ground comes within [`OPEN`] of the surface anywhere from `low` to
    /// `high`, near enough.
    fn shallow(&self, low: (f64, f64), high: (f64, f64)) -> bool {
        let wide = fmax(high.0 - low.0, high.1 - low.1);
        let level = self
            .0
            .iter()
            .enumerate()
            .position(|(level, _)| wide <= 4.0 * FINEST * real(1 << level))
            .unwrap_or(self.0.len() - 1);
        let side = FINEST * real(1 << level);
        let count = f64::from(mathf::round_i32(SIDE / side));
        let place = |at: f64, corner: f64| mathf::floor((at - corner) / side);
        let rows = (place(low.1, CORNER.1), place(high.1, CORNER.1));
        let columns = (place(low.0, CORNER.0), place(high.0, CORNER.0));
        let within = |(from, to): (f64, f64)| {
            let whole = |at: f64| mathf::round_i32(at).unsigned_abs() as usize;
            (to >= 0.0 && from < count)
                .then(|| whole(fmax(from, 0.0))..=whole(fmin(to, count - 1.0)))
        };
        let (Some(rows), Some(columns)) = (within(rows), within(columns)) else {
            return false;
        };
        let across = mathf::round_i32(count).unsigned_abs() as usize;
        rows.into_iter().any(|row| {
            columns
                .clone()
                .any(|column| self.0[level][row * across + column].high > OPEN)
        })
    }
}

/// How low the ground lies with the sea over it as it is anywhere, nothing of the shore in
/// it.
const OPEN: f32 = -15.5;

/// How many ways round the eye the sea's rings are cut, and how many rings there are.
const WAYS: u16 = 288;
const RINGS: u16 = 13 * TOGETHER + 1;

/// The nearest ring, and how much farther each next is, in metres and as a share.
const NEAREST: f64 = 0.6;
const FARTHEST: f64 = 260_000.0;

/// The sea's rings: each vertex the way it lies, how far, and the doublings of a metre to
/// the next; and the triangles of one wedge of the way round after another.
#[derive(Debug)]
pub(crate) struct Rings {
    pub(crate) vertices: Vec<[f32; 4]>,
    pub(crate) corners: Vec<u32>,
}

/// How many wedges the rings are drawn in, and how many rings at a time.
const WEDGES: u16 = 24;
const TOGETHER: u16 = 16;

/// How many rings on each next one drawn is, by turns twice as many: far off, neighbours are
/// less than a pixel apart.
const STRIDES: u16 = 4;

/// How high a wave stands at the most, or near enough: where that is less than two pixels,
/// what a ring left out would show of one is not missed.
const WAVE: f64 = 0.9;

/// The rings of the sea a view draws: where they are open water, and where the shore shows
/// in them; each a run of their indices.
pub(crate) type Drawn = [Vec<(u32, u32)>; 2];

/// How far off ring `ring` is.
fn ring_at(ring: u16) -> f64 {
    // Near the eye they widen slowly, so a wave is met by several of them; past the land by
    // as large a share again each time.
    let share = f64::from(ring) / f64::from(RINGS - 1);
    let bent = 0.55 * share + 0.45 * share * share * share;
    NEAREST * mathf::power(FARTHEST / NEAREST, bent)
}

impl Rings {
    /// The rings.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for them.
    pub(crate) fn new() -> Result<Self, Refused> {
        let mut vertices = Vec::new();
        let mut corners = Vec::new();
        let (ways, rings) = (usize::from(WAYS), usize::from(RINGS));
        if !fallible::reserve(&mut vertices, ways * rings)
            || !fallible::reserve(&mut corners, 12 * ways * (rings - 1))
        {
            return Err(Refused::Memory);
        }
        let round = |way: u16| core::f64::consts::TAU * f64::from(way) / f64::from(WAYS);
        for ring in 0..RINGS {
            let here = ring_at(ring);
            let apart = if ring + 1 < RINGS {
                ring_at(ring + 1) - here
            } else {
                here
            };
            let wide = here * core::f64::consts::TAU / f64::from(WAYS);
            let apart = single(mathf::log2(fmax(apart, wide)));
            vertices.extend((0..WAYS).map(|way| {
                let angle = round(way);
                [single(cos(angle)), single(sin(angle)), single(here), apart]
            }));
        }
        for stride in (0..STRIDES).map(|stride| 1 << stride) {
            for wedge in 0..WEDGES {
                let each = WAYS / WEDGES;
                for ring in (0..RINGS - 1).step_by(usize::from(stride)) {
                    for way in wedge * each..(wedge + 1) * each {
                        let at = |ring: u16, way: u16| {
                            u32::from(ring) * u32::from(WAYS) + u32::from(way % WAYS)
                        };
                        let [a, b] = [at(ring, way), at(ring, way + 1)];
                        let [c, d] = [at(ring + stride, way), at(ring + stride, way + 1)];
                        corners.extend([a, c, b, b, c, d]);
                    }
                }
            }
        }
        Ok(Self { vertices, corners })
    }

    /// The indices of a ring of a wedge, and of all there are.
    const PER_RING: u32 = 6 * (WAYS / WEDGES) as u32;
    const WHOLE: u32 = Self::PER_RING * (RINGS as u32 - 1) * WEDGES as u32;

    /// The indices of the rings from `from` to `to` of `wedge`, of those that step `stride`
    /// doublings of a ring.
    fn run(wedge: u16, (from, to): (u16, u16), stride: u16) -> (u32, u32) {
        // Each list is half as long as the one before it.
        let before = 2 * (Self::WHOLE - (Self::WHOLE >> stride));
        let at = |ring: u16| {
            let ring = u32::from(wedge) * u32::from(RINGS - 1) + u32::from(ring);
            before + Self::PER_RING * (ring >> stride)
        };
        (at(from), at(to))
    }

    /// How many doublings of a ring those from `ring` on are stepped by, seen from `high` over
    /// the water where a pixel is `pixel` wide a metre away.
    fn stride(ring: u16, (high, pixel): (f64, f64)) -> u16 {
        /// How many pixels high a square of the sea is at the least, where it may be.
        const TALL: f64 = 3.0;
        let off = ring_at(ring);
        if WAVE / (off * pixel) > 2.0 {
            return 0;
        }
        let apart = ring_at(ring + 1) - off;
        let tall = fmax(high, 0.5) * apart / (off * off * pixel);
        let stride = (0..STRIDES - 1).take_while(|&stride| tall * real(1 << stride) < TALL);
        u16::try_from(stride.count()).unwrap_or(0)
    }

    /// Lay in `out` the runs of rings `camera` may see over `bounds`, the nearest first, where
    /// a pixel is `pixel` wide a metre away.
    pub(crate) fn lay(
        (camera, pixel): (&Camera, f64),
        bounds: &Bounds,
        out: &mut Drawn,
    ) -> Result<(), Refused> {
        for runs in out.iter_mut() {
            runs.clear();
        }
        let (first, count) = Self::seen(camera);
        let eye = (camera.eye.x, camera.eye.z);
        let each = core::f64::consts::TAU / f64::from(WEDGES);
        for wedge in (first..first + count).map(|wedge| wedge % WEDGES) {
            let sides = [wedge, wedge + 1].map(|at| {
                let round = each * f64::from(at);
                (cos(round), sin(round))
            });
            for ring in (0..RINGS - 1).step_by(usize::from(TOGETHER)) {
                let past = (ring + TOGETHER).min(RINGS - 1);
                let corners = [ring, past]
                    .map(ring_at)
                    .into_iter()
                    .flat_map(|far| sides.map(|(x, z)| (eye.0 + far * x, eye.1 + far * z)));
                let (low, high) = corners.fold(
                    (
                        (f64::INFINITY, f64::INFINITY),
                        (f64::NEG_INFINITY, f64::NEG_INFINITY),
                    ),
                    |(low, high), (x, z)| {
                        (
                            (fmin(low.0, x), fmin(low.1, z)),
                            (fmax(high.0, x), fmax(high.1, z)),
                        )
                    },
                );
                let runs = &mut out[usize::from(bounds.shallow(low, high))];
                let stride = Self::stride(ring, (camera.eye.y, pixel));
                let (from, to) = Self::run(wedge, (ring, past), stride);
                match runs.last_mut() {
                    Some(last) if last.1 == from => last.1 = to,
                    _ => fallible::try_push(runs, (from, to))?,
                }
            }
        }
        Ok(())
    }

    /// The wedges `camera` may see: the first, and how many on from it.
    fn seen(camera: &Camera) -> (u16, u16) {
        // Looking steeply down, any of them.
        let level = hypot(camera.ahead.x, camera.ahead.z);
        let wide = mathf::atan(camera.across.length() / fmax(level, 0.05)) + 0.12;
        let steep = camera.ahead.y < -0.75;
        if steep {
            return (0, WEDGES);
        }
        let toward = mathf::atan2(camera.ahead.z, camera.ahead.x);
        let each = core::f64::consts::TAU / f64::from(WEDGES);
        let first = mathf::floor((toward - wide) / each);
        let last = mathf::floor((toward + wide) / each);
        let count = fmin(last - first + 1.0, f64::from(WEDGES));
        let first = first - f64::from(WEDGES) * mathf::floor(first / f64::from(WEDGES));
        let whole = |of: f64| u16::try_from(mathf::round_i32(of)).unwrap_or(0);
        (whole(first) % WEDGES, whole(count).min(WEDGES))
    }
}

#[cfg(test)]
#[path = "mesh_tests.rs"]
mod tests;
