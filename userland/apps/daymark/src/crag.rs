//! The rock of the shore: angular slabs broken along their beds, stacked into crags where the
//! cliffs are and lying loose at their feet.
//!
//! A slab is the space a few planes shut in, so its faces are flat and its edges sharp
//! however few triangles it is drawn by. The planes run mostly along and across the beds,
//! which slant the same way over all of the land, as beds do.

use alloc::vec::Vec;
use core::f64::consts::TAU;

use tairix_inline::ArrayVec;
use tairix_mix::{mix32, next_key, unit};
use tairix_parallel::{for_each, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{self, clamp, cos, fmax, fmin, hypot, sin, single, sqrt};
use tairix_util::space::{Frame, Vec3};

use crate::land::{Land, CORNER, OUTCROPS, ROAD, SIDE, TOWER};
use crate::Refused;

/// A corner of a face: where it is, how open to the sky it lies, which way its face looks,
/// and where on the rock's grain it is.
pub(crate) type Corner = [f32; 9];

/// The bytes one takes.
pub(crate) const CORNER_BYTES: u32 = 36;

/// How many crags are cut, and how many loose rocks after them, each laid many times.
pub(crate) const CRAGS: usize = 6;
pub(crate) const LOOSE: usize = 4;
pub(crate) const SHAPES: usize = CRAGS + LOOSE;

/// How finely each is cut: for beside the eye, for near by, twice for farther, and for what
/// is a few pixels across or cast as a shadow.
pub(crate) const CUTS: usize = 5;

/// The least a rock is drawn at by each, its size by how far off it is.
pub(crate) const LEAST: [f64; CUTS] = [0.16, 0.045, 0.016, 0.009, 0.0035];

/// The ways round a rock the eye may be, for each of which its faces have an order: the
/// nearest first, so what one hides of another costs nothing.
pub(crate) const WAYS: u32 = 8;

/// A rock where it lies: its place and size, and how it is turned.
pub(crate) type Lying = [f32; 8];

/// A shape of rock, a cut of it and the way it is seen from: what are alike in all three are
/// drawn at once.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Kind {
    pub(crate) cut: usize,
    pub(crate) shape: usize,
    pub(crate) way: u32,
}

/// So many of a kind laid one after another.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Run {
    pub(crate) kind: Kind,
    pub(crate) count: u32,
}

/// A rock picked out to be laid: how far off it is, in steps that tell what may hide another
/// and by itself, its kind, and which it is.
#[derive(Copy, Clone, Debug)]
struct Picked {
    step: i32,
    kind: Kind,
    off: f64,
    rock: usize,
}

/// What rocks are laid for: an eye, which sees the nearest first, or the light, which shades
/// nothing it draws.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Seen {
    ByEye,
    ByLight,
}

/// The rocks some view has of them, in the order they are drawn: what lies behind another
/// is found hidden before it costs anything.
#[derive(Debug, Default)]
pub(crate) struct Laid {
    pub(crate) lying: Vec<Lying>,
    pub(crate) runs: Vec<Run>,
    picked: Vec<Picked>,
}

/// A plane that shuts in a rock: which way it faces and how far out it is.
type Plane = (Vec3, f64);

/// The most of them that shut in a solid: a loose rock's sides, and the cuts off its corners.
const PLANES: usize = SIDES + ROUNDED;
type Planes = ArrayVec<Plane, PLANES>;

/// The most corners a piece of a face has: four, one more for each plane that cuts it, and
/// those it is trimmed by.
const CORNERS: usize = PLANES + 12;

/// The corners of a face, in turn.
type Ring = ArrayVec<Vec3, CORNERS>;

/// The faces of the space `planes` shut in: the way each looks, and its corners in turn.
fn faces(planes: &[Plane]) -> impl Iterator<Item = Result<(Vec3, Ring), Refused>> + '_ {
    let all = planes.iter().enumerate();
    all.map(|(at, &(facing, _))| Ok((facing, face(planes, at)?)))
        .filter(|face| !matches!(face, Ok((_, corners)) if corners.len() < 3))
}

/// The face `at` of the space `planes` shut in: its corners in turn, or none.
fn face(planes: &[Plane], at: usize) -> Result<Ring, Refused> {
    const WIDE: f64 = 8.0;
    let (facing, off) = planes[at];
    let frame = Frame::around(facing);
    let mut corners = Ring::new();
    for (x, y) in [(-WIDE, -WIDE), (WIDE, -WIDE), (WIDE, WIDE), (-WIDE, WIDE)] {
        corners.try_push(facing * off + frame.x * x + frame.y * y)?;
    }
    for (other, &(away, far)) in planes.iter().enumerate() {
        if other == at || corners.is_empty() {
            continue;
        }
        let mut kept = Ring::new();
        for (index, &from) in corners.iter().enumerate() {
            let to = corners[(index + 1) % corners.len()];
            let (one, two) = (from.dot(away) - far, to.dot(away) - far);
            if one <= 0.0 {
                kept.try_push(from)?;
            }
            if (one < 0.0) != (two < 0.0) && (one - two).abs() > 1e-9 {
                kept.try_push(from.lerp(to, one / (one - two)))?;
            }
        }
        corners = kept;
    }
    Ok(corners)
}

/// A rock being cut.
#[derive(Debug, Default)]
pub(crate) struct Rock {
    pub(crate) corners: Vec<Corner>,
    /// The corners of its triangles, for each of [`WAYS`] after the last's.
    pub(crate) order: Vec<u16>,
}

/// A face of a rock: its first corner, how many it has, and where its middle is.
struct Face {
    first: u16,
    count: u16,
    middle: Vec3,
}

/// A solid a rock is built of: the space `planes` shut in of the slab `whole` does, moved to
/// `at` and turned to `frame`, its grain drawn from about `from`.
struct Piece<'s> {
    planes: Planes,
    whole: &'s [Plane],
    at: Vec3,
    frame: Frame,
    from: (f64, f64),
}

impl Piece<'_> {
    /// Where the corners `ring` of one of its faces stand on the rock.
    fn stood(&self, ring: &[Vec3]) -> Result<Ring, Refused> {
        let mut stood = Ring::new();
        for &corner in ring {
            stood.try_push(self.at + self.frame.to_world(corner))?;
        }
        Ok(stood)
    }
}

/// A place on a face: how far along each of two ways square to each other.
type Spot = [f64; 2];

/// Half of a face's plane: what lies no farther the way it goes than it says.
type Half = (Spot, f64);

/// Those a solid lies within.
type Halves = ArrayVec<Half, PLANES>;

/// A convex piece of a face, its corners in turn.
type Outline = ArrayVec<Spot, CORNERS>;

/// What is smaller than this, of a rock about two across, is not seen.
const SMALL: f64 = 1e-5;

fn past((way, far): Half, spot: Spot) -> f64 {
    way[0] * spot[0] + way[1] * spot[1] - far
}

/// `outline` parted by `half` into what lies past it and what does not, or none where a part
/// has more corners than an outline holds.
fn split(outline: &Outline, half: Half) -> Option<[Outline; 2]> {
    let mut sides = [const { Outline::new() }; 2];
    let [out, within] = &mut sides;
    let &last = outline.last()?;
    let (mut from, mut one) = (last, past(half, last));
    for &to in outline {
        let two = past(half, to);
        if (one > 0.0) != (two > 0.0) {
            let share = one / (one - two);
            let between = core::array::from_fn(|way| from[way] + (to[way] - from[way]) * share);
            out.try_push(between).ok()?;
            within.try_push(between).ok()?;
        }
        let side = if two > 0.0 { &mut *out } else { &mut *within };
        side.try_push(to).ok()?;
        (from, one) = (to, two);
    }
    Some(sides)
}

/// How large `outline` is.
fn area(outline: &[Spot]) -> f64 {
    let ends = outline.iter().zip(outline.iter().cycle().skip(1));
    let twice: f64 = ends.map(|(a, b)| a[0] * b[1] - a[1] * b[0]).sum();
    0.5 * twice.abs()
}

/// The least convex outline about `spots`, its corners in turn.
fn about(spots: &mut [Spot]) -> Result<Vec<Spot>, Refused> {
    spots.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    let mut outline: Vec<Spot> = Vec::new();
    // Each is gone through once on the way there and once on the way back.
    outline.try_reserve(2 * spots.len())?;
    let mut side = |spots: &mut dyn Iterator<Item = &Spot>| {
        let start = outline.len();
        for &spot in spots {
            while let [.., one, two] = outline[start..] {
                let turn =
                    (two[0] - one[0]) * (spot[1] - one[1]) - (two[1] - one[1]) * (spot[0] - one[0]);
                if turn > 0.0 {
                    break;
                }
                outline.pop();
            }
            outline.push(spot);
        }
        outline.pop();
    };
    side(&mut spots.iter());
    side(&mut spots.iter().rev());
    Ok(outline)
}

/// `whole` cut back toward what of it `left` is, by no more than three straight cuts that
/// take off the most.
fn trimmed(whole: Outline, left: &[Outline]) -> Result<Outline, Refused> {
    const CUTS: usize = 3;
    /// What a cut has to take off to be worth the corner it adds.
    const WORTH: f64 = 0.10;
    let count = left.iter().map(Outline::len).sum();
    let spots = fallible::collected(count, left.iter().flatten().copied());
    let least = about(&mut spots.ok_or(Refused::Memory)?)?;
    let ends = least.iter().zip(least.iter().cycle().skip(1));
    let halves = ends.filter_map(|(from, to)| {
        let (x, y) = (to[0] - from[0], to[1] - from[1]);
        let long = hypot(x, y);
        let way = [y / long, -x / long];
        (long > 1e-4).then(|| (way, past((way, 0.0), *from)))
    });
    let halves = fallible::collected(least.len(), halves).ok_or(Refused::Memory)?;
    let mut trimmed = whole;
    for _ in 0..CUTS {
        let mut size = area(&trimmed) * (1.0 - WORTH);
        let mut best = None;
        for &half in &halves {
            let within = split(&trimmed, half).map(|[_, within]| within);
            if let Some(within) = within.filter(|within| area(within) < size) {
                size = area(&within);
                best = Some(within);
            }
        }
        let Some(within) = best else {
            break;
        };
        trimmed = within;
    }
    Ok(trimmed)
}

/// The ball a solid lies within.
#[derive(Copy, Clone)]
struct Ball {
    middle: Vec3,
    reach: f64,
}

impl Ball {
    fn of(corners: &[Vec3]) -> Self {
        let sum = corners.iter().fold(Vec3::splat(0.0), |sum, &at| sum + at);
        let middle = sum * (1.0 / mathf::real(corners.len().max(1)));
        let far = corners.iter().map(|&at| (at - middle).length());
        Self {
            middle,
            reach: far.fold(0.0, fmax),
        }
    }

    fn meets(&self, other: &Self) -> bool {
        (self.middle - other.middle).length() < self.reach + other.reach
    }
}

/// A piece as the rock has it: the planes that shut it in, and the ball it lies within.
struct Solid {
    planes: Planes,
    ball: Ball,
}

impl Solid {
    fn of(piece: &Piece<'_>) -> Result<Self, Refused> {
        let mut planes = Planes::new();
        for &(facing, far) in &piece.planes {
            let facing = piece.frame.to_world(facing);
            planes.try_push((facing, far + facing.dot(piece.at)))?;
        }
        let mut corners = Vec::new();
        for face in faces(&piece.planes) {
            let (_, ring) = face?;
            corners.try_reserve(ring.len())?;
            corners.extend_from_slice(&piece.stood(&ring)?);
        }
        Ok(Self {
            planes,
            ball: Ball::of(&corners),
        })
    }

    /// The halves of the plane through `from` along `ways`, its face `facing`, that it lies
    /// within, or none where it keeps clear of it. A little less than all of it, so what is
    /// trimmed by it still reaches into it; but a face laid against its own is shut up by it.
    fn across(
        &self,
        from: Vec3,
        (facing, ways): (Vec3, [Vec3; 2]),
    ) -> Result<Option<Halves>, Refused> {
        const LAID: f64 = 1e-6;
        const INTO: f64 = 0.004;
        let mut halves = Halves::new();
        for &(away, far) in &self.planes {
            let far = far - away.dot(from);
            if away.dot(facing).abs() > 1.0 - LAID {
                if far < -LAID {
                    return Ok(None);
                }
            } else {
                halves.try_push((ways.map(|way| away.dot(way)), far - INTO))?;
            }
        }
        Ok(Some(halves))
    }
}

/// What is left of `whole`, an outline on the plane through `from` along `ways` whose face
/// looks the way `facing`, outside all of `solids`: convex pieces of it, or none where they
/// are too intricate to hold.
fn outside<'s>(
    whole: &Outline,
    from: Vec3,
    (facing, ways): (Vec3, [Vec3; 2]),
    solids: impl Iterator<Item = &'s Solid>,
) -> Result<Option<Vec<Outline>>, Refused> {
    let (mut left, mut next) = (Vec::new(), Vec::new());
    fallible::try_push(&mut left, whole.clone())?;
    for solid in solids {
        let Some(halves) = solid.across(from, (facing, ways))? else {
            continue;
        };
        for outline in left.drain(..) {
            let clear = |&half: &Half| outline.iter().all(|&spot| past(half, spot) > 0.0);
            if halves.iter().any(clear) {
                fallible::try_push(&mut next, outline)?;
                continue;
            }
            let before = next.len();
            let mut within = outline.clone();
            for &half in &halves {
                let Some([past, rest]) = split(&within, half) else {
                    return Ok(None);
                };
                within = rest;
                if within.len() < 3 {
                    break;
                }
                if area(&past) > SMALL {
                    fallible::try_push(&mut next, past)?;
                }
            }
            if within.len() < 3 || area(&within) <= SMALL {
                next.truncate(before);
                fallible::try_push(&mut next, outline)?;
            }
        }
        core::mem::swap(&mut left, &mut next);
        if left.is_empty() {
            break;
        }
    }
    Ok(Some(left))
}

/// What of a face shows that `corners` go round and looks the way `facing`: an outline of few
/// corners about all of it that is not inside any of `solids`, or none where nothing of it is.
fn showing<'s>(
    facing: Vec3,
    corners: &Ring,
    solids: impl Iterator<Item = &'s Solid>,
) -> Result<Ring, Refused> {
    let (ball, from) = (Ball::of(corners), corners[0]);
    let frame = Frame::around(facing);
    let ways = [frame.x, frame.y];
    let meets = |solid: &&Solid| {
        let off = (solid.ball.middle - from).dot(facing);
        off.abs() < solid.ball.reach && solid.ball.meets(&ball)
    };
    let mut whole = Outline::new();
    for &corner in corners {
        whole.try_push(ways.map(|way| (corner - from).dot(way)))?;
    }
    let Some(left) = outside(&whole, from, (facing, ways), solids.filter(meets))? else {
        return Ok(corners.clone());
    };
    let mut shown = Ring::new();
    if !left.is_empty() {
        for spot in &trimmed(whole, &left)? {
            shown.try_push(from + ways[0] * spot[0] + ways[1] * spot[1])?;
        }
    }
    Ok(shown)
}

impl Rock {
    /// What shows of the faces of `pieces`: most of each is inside another.
    fn of(pieces: &[Piece<'_>]) -> Result<Self, Refused> {
        let mut rock = Self::default();
        let mut solids = Vec::new();
        for piece in pieces {
            fallible::try_push(&mut solids, Solid::of(piece)?)?;
        }
        let mut shows = Vec::new();
        for (number, piece) in pieces.iter().enumerate() {
            for face in faces(&piece.planes) {
                let (facing, corners) = face?;
                let others = solids.iter().enumerate();
                let others = others.filter(|&(other, _)| other != number);
                let others = others.map(|(_, solid)| solid);
                let stood = piece.stood(&corners)?;
                let left = showing(piece.frame.to_world(facing), &stood, others)?;
                if left.len() >= 3 {
                    let face = rock.face(piece, (facing, &corners), &left)?;
                    fallible::try_push(&mut shows, face)?;
                }
            }
        }
        rock.ordered(&mut shows)?;
        Ok(rock)
    }

    /// Lay its triangles for each way it is seen from, those of `faces` nearest that way first.
    fn ordered(&mut self, faces: &mut [Face]) -> Result<(), Refused> {
        let corners: usize = faces.iter().map(|face| usize::from(face.count) - 2).sum();
        self.order.try_reserve(3 * corners * WAYS as usize)?;
        for way in 0..WAYS {
            let round = TAU * f64::from(way) / f64::from(WAYS);
            // The eye is mostly a little over what it sees.
            let toward = Vec3::new(cos(round), 0.35, sin(round));
            let near = |face: &Face| face.middle.dot(toward);
            faces.sort_unstable_by(|one, other| {
                let nearer = near(other).total_cmp(&near(one));
                nearer.then(one.first.cmp(&other.first))
            });
            for face in &*faces {
                let fan = face.first + 1..face.first + face.count - 1;
                self.order
                    .extend(fan.flat_map(|at| [face.first, at, at + 1]));
            }
        }
        Ok(())
    }

    /// Add what is `shown` of the face of `piece` that looks the way `facing` and `corners`
    /// go round.
    fn face(
        &mut self,
        piece: &Piece<'_>,
        (facing, corners): (Vec3, &[Vec3]),
        shown: &[Vec3],
    ) -> Result<Face, Refused> {
        // Its grain runs along the bed whichever way the face looks.
        let along = Vec3::new(1.0, 0.0, 0.0) - facing * facing.x;
        let along = if along.length() > 0.2 {
            along.normalized()
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        let over = facing.cross(along);
        let middle = Ball::of(corners).middle;
        let first = self.corners.len();
        self.corners.try_reserve(shown.len())?;
        for &place in shown {
            let corner = piece.frame.to_local(place - piece.at);
            // Worn at the edges: a corner looks a little past its own face.
            let worn = (facing + (corner - middle) * 0.22).normalized();
            let looks = piece.frame.to_world(worn);
            let grain = (
                corner.dot(along) + piece.from.0,
                corner.dot(over) + piece.from.1,
            );
            // Dark where it lies deep in a crack of the slab.
            let ahead = corner + facing * 0.03;
            let deep = piece.whole.iter();
            let deep = deep
                .map(|&(away, far)| far - away.dot(ahead))
                .fold(f64::INFINITY, fmin);
            let open = 1.0 - clamp(6.0 * deep, 0.0, 0.8);
            self.corners.push(
                [
                    place.x, place.y, place.z, open, looks.x, looks.y, looks.z, grain.0, grain.1,
                ]
                .map(single),
            );
        }
        // Every corner of the face has a number its triangles name.
        u16::try_from(self.corners.len()).map_err(|_| Refused::Shape)?;
        let small = |of: usize| u16::try_from(of).map_err(|_| Refused::Shape);
        Ok(Face {
            first: small(first)?,
            count: small(shown.len())?,
            middle: Ball::of(shown).middle,
        })
    }

    /// Darken each corner by how much of the rock stands about and over it.
    fn shade(&mut self, slabs: &[(Vec3, f64)]) {
        for corner in &mut self.corners {
            let at = Vec3::new(corner[0].into(), corner[1].into(), corner[2].into());
            let looks = Vec3::new(corner[4].into(), corner[5].into(), corner[6].into());
            let ahead = at + looks * 0.16;
            let near = slabs.iter().map(|&(middle, wide)| {
                let far = (ahead - middle).length() / wide;
                fmax(1.0 - far, 0.0)
            });
            let crowded: f64 = near.sum::<f64>() - 0.35;
            let low = clamp(0.5 + 0.9 * at.y, 0.0, 1.0);
            corner[3] *=
                single(clamp(1.05 - 0.75 * fmax(crowded, 0.0), 0.25, 1.0) * (0.55 + 0.45 * low));
        }
    }
}

/// Draws from a key, one after another.
struct Draws(u32);

impl Draws {
    fn next(&mut self) -> f64 {
        self.0 = next_key(self.0);
        unit(mix32(self.0))
    }

    /// Between `from` and `to`.
    fn within(&mut self, from: f64, to: f64) -> f64 {
        from + (to - from) * self.next()
    }

    /// Any way at all.
    fn way(&mut self) -> Vec3 {
        let high = self.within(-1.0, 1.0);
        let round = TAU * self.next();
        let level = sqrt(1.0 - high * high);
        Vec3::new(level * cos(round), high, level * sin(round))
    }
}

/// The sides of a slab, and the cuts a loose rock has off its corners.
const SIDES: usize = 6;
const ROUNDED: usize = 30;

/// The planes of a slab `half` as long, thick and wide as it is: two each way, each a little
/// off true, and `cuts` more off its corners.
fn slab(draws: &mut Draws, half: Vec3, cuts: usize) -> Result<Planes, Refused> {
    let mut planes = Planes::new();
    for (axis, far) in [half.x, half.y, half.z].into_iter().enumerate() {
        for side in [-1.0, 1.0] {
            let mut facing = [0.0; 3];
            facing[axis] = side;
            // Beds part cleanly; what breaks across them is ragged.
            let off = if axis == 1 { 0.10 } else { 0.34 };
            let facing = Vec3::new(facing[0], facing[1], facing[2]) + draws.way() * off;
            planes.try_push((facing.normalized(), far * draws.within(0.82, 1.0)))?;
        }
    }
    for _ in 0..cuts {
        let way = draws.way();
        // Where it would meet the slab's corner, and a share of that.
        let reach = (way.x * half.x).abs() + (way.y * half.y).abs() + (way.z * half.z).abs();
        planes.try_push((way, reach * draws.within(0.60, 0.86)))?;
    }
    Ok(planes)
}

/// The blocks a slab that `planes` shut in, `half` as large as it is, has parted into: along
/// its beds, and each of those across, every one worn back by its own amount.
fn parted(draws: &mut Draws, planes: &[Plane], half: Vec3) -> Result<Vec<Planes>, Refused> {
    const BEDS: usize = 4;
    const UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);
    const ALONG: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    /// Where it has parted in `count` the way `way`, `far` from its middle at the most, by
    /// planes up to `off` off square to it.
    fn breaks(
        draws: &mut Draws,
        (way, far): (Vec3, f64),
        (off, count): (f64, usize),
    ) -> Result<ArrayVec<Plane, BEDS>, Refused> {
        let mut breaks = ArrayVec::new();
        for at in 1..count {
            let share = (mathf::real(at) + draws.within(-0.3, 0.3)) / mathf::real(count);
            let facing = (way + draws.way() * off).normalized();
            breaks.try_push((facing, far * (2.0 * share - 1.0)))?;
        }
        Ok(breaks)
    }
    /// The planes the piece `at` lies between, and how far along its middle and its half are.
    fn between(
        breaks: &[Plane],
        at: usize,
        far: f64,
    ) -> (impl Iterator<Item = Plane> + Clone, (f64, f64)) {
        let over = breaks.get(at).copied();
        let under = at.checked_sub(1).and_then(|at| breaks.get(at)).copied();
        let (low, high) = (
            under.map_or(-far, |one| one.1),
            over.map_or(far, |one| one.1),
        );
        let under = under.map(|(facing, far)| (facing * -1.0, -far));
        let planes = over.into_iter().chain(under);
        (planes, (f64::midpoint(low, high), 0.5 * (high - low)))
    }
    let mut blocks = Vec::new();
    let beds = breaks(draws, (UP, half.y), (0.06, BEDS))?;
    for bed in 0..BEDS {
        let (bed, (up, thick)) = between(&beds, bed, half.y);
        let pieces = if draws.next() < 0.45 { 2 } else { 3 };
        let cracks = breaks(draws, (ALONG, half.x), (0.30, pieces))?;
        for piece in 0..pieces {
            let (sides, (on, long)) = between(&cracks, piece, half.x);
            let mut block = Planes::new();
            for &(facing, far) in planes {
                let worn = draws.next();
                block.try_push((facing, far - 0.22 * half.z * worn * worn * worn))?;
            }
            for plane in bed.clone().chain(sides) {
                block.try_push(plane)?;
            }
            for _ in 0..3 {
                let way = draws.way();
                let reach = (way.x * long).abs() + (way.y * thick).abs() + (way.z * half.z).abs();
                let middle = way.x * on + way.y * up;
                block.try_push((way, middle + reach * draws.within(0.66, 0.92)))?;
            }
            fallible::try_push(&mut blocks, block)?;
        }
    }
    Ok(blocks)
}

/// The way the beds lie: along them, square to them and across, the same over all the land.
fn beds() -> Frame {
    let along = Vec3::new(0.74, 0.60, -0.31).normalized();
    let square = along.cross(Vec3::new(0.35, 0.10, 0.93)).normalized();
    Frame {
        x: along,
        y: square,
        z: along.cross(square),
    }
}

/// A crag, about two across: slabs lying on one another up the beds, worn down together to
/// one rough top.
fn crag(seed: u32) -> Result<[Rock; CUTS], Refused> {
    const SLABS: usize = 13;
    /// The slabs each coarser cut keeps, and the planes of each.
    const KEPT: [(usize, usize); CUTS - 1] = [(SLABS, 12), (6, 9), (2, 7), (1, 8)];
    let mut draws = Draws(mix32(seed));
    let mut broken = Draws(mix32(seed ^ 0x3c3c));
    let beds = beds();
    let mut stood = ArrayVec::<_, SLABS>::new();
    let mut slabs = Vec::new();
    slabs.try_reserve(SLABS)?;
    for number in 0..SLABS {
        // The first are the greatest and stand in the middle.
        let share = mathf::share(number, SLABS);
        let long = draws.within(0.62, 0.95) * (1.0 - 0.36 * share);
        let half = Vec3::new(
            long,
            long * draws.within(0.24, 0.40),
            long * draws.within(0.46, 0.72),
        );
        let spread = 0.30 + 0.62 * share;
        let at = beds.y * (draws.within(-0.85, 0.85) * spread)
            + beds.z * (draws.within(-0.90, 0.90) * spread)
            + beds.x * (draws.within(-0.42, 0.30) * spread);
        let turn = Frame::about(draws.way(), draws.within(-0.17, 0.17));
        let frame = beds.rotated_by(turn);
        let mut planes = slab(&mut draws, half, 5)?;
        // Weather and sea have taken off whatever stood far above the rest.
        let up = (Vec3::new(0.0, 1.0, 0.0) + draws.way() * 0.42).normalized();
        let high = draws.within(0.42, 0.78);
        planes.try_insert(SIDES, (frame.to_local(up), high - up.dot(at)))?;
        let from = (draws.within(0.0, 9.0), draws.within(0.0, 9.0));
        stood.try_push((at, 0.62 * long))?;
        slabs.push((planes, half, at, frame, from));
    }
    let mut blocks = Vec::new();
    for (planes, half, at, frame, _) in &slabs {
        for block in parted(&mut broken, planes, *half)? {
            let piece = Piece {
                planes: block,
                whole: planes,
                at: *at,
                frame: *frame,
                from: (broken.within(0.0, 9.0), broken.within(0.0, 9.0)),
            };
            fallible::try_push(&mut blocks, piece)?;
        }
    }
    let coarser = |(kept, sides): (usize, usize)| {
        let mut pieces = Vec::new();
        for (planes, _, at, frame, from) in &slabs[..kept] {
            let whole = &planes[..sides];
            let piece = Piece {
                planes: whole.try_into()?,
                whole,
                at: *at,
                frame: *frame,
                from: *from,
            };
            fallible::try_push(&mut pieces, piece)?;
        }
        Rock::of(&pieces)
    };
    let [one, two, three, four] = KEPT;
    let mut cuts = [
        Rock::of(&blocks)?,
        coarser(one)?,
        coarser(two)?,
        coarser(three)?,
        coarser(four)?,
    ];
    for rock in &mut cuts {
        rock.shade(&stood);
    }
    Ok(cuts)
}

/// A loose rock, about one across: a block broken from the beds and rolled about.
fn loose(seed: u32) -> Result<[Rock; CUTS], Refused> {
    let mut draws = Draws(mix32(seed ^ 0x5a5a));
    let half = Vec3::new(0.54, draws.within(0.27, 0.40), draws.within(0.36, 0.48));
    let planes = slab(&mut draws, half, ROUNDED)?;
    let from = (draws.within(0.0, 9.0), draws.within(0.0, 9.0));
    let cut = |count: usize| {
        let whole = &planes[..count];
        let mut rock = Rock::of(&[Piece {
            planes: whole.try_into()?,
            whole,
            at: Vec3::splat(0.0),
            frame: Frame::WORLD,
            from,
        }])?;
        rock.shade(&[]);
        Ok::<_, Refused>(rock)
    };
    Ok([cut(PLANES)?, cut(15)?, cut(10)?, cut(7)?, cut(SIDES)?])
}

/// Every shape, its finest cut first: the crags, then the loose rocks.
pub(crate) fn shapes(runner: &dyn JobRunner) -> Result<[[Rock; CUTS]; SHAPES], Refused> {
    let mut shapes = core::array::from_fn::<_, SHAPES, _>(|at| (at, Err(Refused::Shape)));
    for_each(runner, &mut shapes, &|(at, shape)| {
        let seed = u32::try_from(700 + *at).map_err(|_| Refused::Shape);
        *shape = seed.and_then(if *at < CRAGS { crag } else { loose });
    });
    let mut refused = None;
    let made = shapes.map(|(_, shape)| {
        shape.unwrap_or_else(|why| {
            refused = Some(why);
            Default::default()
        })
    });
    refused.map_or(Ok(made), Err)
}

/// The great rocks off the point: where, how large, and how far under they stand.
const STACKS: [(f64, f64, f64, f64); 9] = [
    (-116.0, -456.0, 7.6, 1.0),
    (-126.0, -449.0, 6.0, 1.4),
    (-113.0, -440.0, 5.2, 1.2),
    (-141.0, -459.0, 4.6, 1.6),
    (-108.0, -468.0, 6.4, 1.0),
    (-152.0, -452.0, 3.4, 1.3),
    (-12.0, -374.0, 4.6, 1.2),
    (22.0, -362.0, 3.8, 1.0),
    (-70.0, -412.0, 4.4, 1.0),
];

/// The rocks where they lie.
#[derive(Debug)]
pub(crate) struct Crags {
    lying: Vec<(usize, Lying)>,
}

/// The rotation that turns the world by `yaw` about the upright and then tips it by `tip`
/// about the level way `about`, as four parts.
fn turned(yaw: f64, (tip, about): (f64, f64)) -> [f32; 4] {
    let (sy, cy) = (sin(0.5 * yaw), cos(0.5 * yaw));
    let (st, ct) = (sin(0.5 * tip), cos(0.5 * tip));
    let (ax, az) = (st * cos(about), st * sin(about));
    [ax * cy - az * sy, ct * sy, az * cy + ax * sy, ct * cy].map(single)
}

impl Crags {
    /// The rocks about `land`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for them.
    pub(crate) fn new(land: &Land) -> Result<Self, Refused> {
        let mut crags = Self { lying: Vec::new() };
        let mut draws = Draws(mix32(0x0da7_3a6b));
        for (x, z, size, sunk) in STACKS {
            crags.stand(&mut draws, Vec3::new(x, size * 0.34 - sunk, z), size)?;
        }
        for &(x, z, wide, thick) in &OUTCROPS {
            // A ledge breaking the turf: a few crags sunk most of the way along it.
            for step in -2i32..=2 {
                let off = f64::from(step) * 0.34 * wide;
                let at = (
                    x + off * 0.93 + draws.within(-0.6, 0.6),
                    z + off * 0.37 + draws.within(-0.6, 0.6),
                );
                let size =
                    wide * thick * draws.within(0.26, 0.44) * (1.0 - 0.13 * f64::from(step.abs()));
                let sunk = size * draws.within(0.30, 0.52);
                crags.stand(
                    &mut draws,
                    Vec3::new(at.0, land.height(at) - sunk, at.1),
                    size,
                )?;
            }
        }
        crags.shore(land, &mut draws)?;
        Ok(crags)
    }

    /// Stand a crag `size` large at `at`, its beds as they lie everywhere, near enough.
    fn stand(&mut self, draws: &mut Draws, at: Vec3, size: f64) -> Result<(), Refused> {
        let shape = draws.next();
        let turn = turned(
            draws.within(-0.34, 0.34),
            (draws.within(-0.13, 0.13), TAU * draws.next()),
        );
        self.lay(shape * mathf::real(CRAGS), (at, size), turn)
    }

    fn lay(&mut self, shape: f64, (at, size): (Vec3, f64), turn: [f32; 4]) -> Result<(), Refused> {
        let shape = mathf::round_i32(mathf::floor(shape)).unsigned_abs() as usize;
        let mut lying = [0.0; 8];
        lying[..4].copy_from_slice(&[at.x, at.y, at.z, size].map(single));
        lying[4..].copy_from_slice(&turn);
        fallible::try_push(&mut self.lying, (shape.min(SHAPES - 1), lying))?;
        Ok(())
    }

    /// Build the cliffs up of crags, and strew what has fallen from them.
    fn shore(&mut self, land: &Land, draws: &mut Draws) -> Result<(), Refused> {
        const APART: f64 = 3.0;
        let count = mathf::round_i32(SIDE / APART);
        for row in 0..count {
            for column in 0..count {
                let x = CORNER.0 + APART * (f64::from(column) + draws.next());
                let z = CORNER.1 + APART * (f64::from(row) + draws.next());
                let (chance, size) = (draws.next(), draws.next());
                let height = land.height((x, z));
                if !(-2.2..34.0).contains(&height) {
                    continue;
                }
                let place = land.nearest((x, z));
                let (facing, cover) = (land.facing(place), land.cover(place));
                let steep = 1.0 - facing.y;
                // A crag wherever a cliff is, the greater the more it has to hold up.
                let cliff = cover.rock > 0.55 && steep > 0.14 || steep > 0.36 && height < 15.0;
                if cliff && height > -1.6 {
                    if chance < 0.86 {
                        let large = 1.9 + 2.5 * size * size + 0.05 * fmin(height, 16.0);
                        // Set back into the face, more of it the larger it is.
                        let at = Vec3::new(x, height, z) - facing * (0.40 * large);
                        // None hangs out over a drop.
                        let round = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)];
                        let least = round
                            .iter()
                            .map(|(dx, dz)| {
                                let off = 0.5 * large;
                                land.height((at.x + dx * off, at.z + dz * off))
                            })
                            .fold(f64::INFINITY, fmin);
                        let at = Vec3::new(at.x, fmin(at.y, least + 0.34 * large), at.z);
                        self.stand(draws, at, large)?;
                    }
                    continue;
                }
                let tide =
                    1.0 - mathf::smoothstep(clamp(((height - 0.2).abs() - 1.0) / 2.2, 0.0, 1.0));
                let fallen = tide * (cover.rock * 0.55 + cover.sand * 0.035);
                let field = if height > 8.0 && facing.y > 0.86 && off_road(x, z) > 13.0 {
                    0.006
                } else {
                    0.0
                };
                if chance < fmax(fallen, field) {
                    let large = 0.55 / fmax(sqrt(size), 0.20);
                    let at = Vec3::new(x, height + large * draws.within(-0.16, 0.06), z);
                    let turn = turned(
                        TAU * draws.next(),
                        (draws.within(-0.5, 0.5), TAU * draws.next()),
                    );
                    let shape = mathf::real(CRAGS) + draws.next() * mathf::real(LOOSE);
                    self.lay(shape, (at, large), turn)?;
                }
            }
        }
        Ok(())
    }

    /// Lay in `out` those `wanted` picks out by the middle and the half of each, as they are
    /// `seen`. Each is cut as an eye at `eye` sees it: a shadow is thrown by the very faces it
    /// falls among, or they would lie in it.
    pub(crate) fn laid(
        &self,
        (eye, seen): (Vec3, Seen),
        wanted: impl Fn(Vec3, f64) -> bool,
        out: &mut Laid,
    ) -> Result<(), Refused> {
        out.picked.clear();
        for (rock, (shape, lying)) in self.lying.iter().enumerate() {
            let [x, y, z, size] = [lying[0], lying[1], lying[2], lying[3]].map(f64::from);
            let from = eye - Vec3::new(x, y, z);
            let off = fmax(from.length(), 0.1);
            let Some(cut) = LEAST.iter().position(|&least| size / off >= least) else {
                continue;
            };
            if !wanted(Vec3::new(x, y, z), 1.3 * size) {
                continue;
            }
            let (shape, by_eye) = (*shape, seen == Seen::ByEye);
            let way = if by_eye && cut < ORDERED {
                way(lying, from)
            } else {
                0
            };
            let step = if by_eye {
                mathf::round_i32(mathf::log2(off) * STEPS)
            } else {
                0
            };
            let picked = Picked {
                step,
                kind: Kind { cut, shape, way },
                off,
                rock,
            };
            fallible::try_push(&mut out.picked, picked)?;
        }
        out.picked.sort_unstable_by(|one, other| {
            let order = (one.step, one.kind).cmp(&(other.step, other.kind));
            order.then(one.off.total_cmp(&other.off))
        });
        out.lying.clear();
        out.runs.clear();
        out.lying.try_reserve(out.picked.len())?;
        for &Picked { kind, rock, .. } in &out.picked {
            out.lying.push(self.lying[rock].1);
            match out.runs.last_mut() {
                Some(run) if run.kind == kind => run.count += 1,
                _ => fallible::try_push(&mut out.runs, Run { kind, count: 1 })?,
            }
        }
        Ok(())
    }
}

/// The cuts whose faces are drawn in the order of the way they are seen from: the rest are
/// too small for one to hide much of another.
const ORDERED: usize = 2;

/// The steps rocks are told nearer from farther by, to each doubling of how far off they are:
/// those within one are drawn kind by kind.
const STEPS: f64 = 1.7;

/// Which of [`WAYS`] the rock `lying` is seen from, an eye `from` its middle.
fn way(lying: &Lying, from: Vec3) -> u32 {
    let [x, y, z, w] = [lying[4], lying[5], lying[6], lying[7]].map(f64::from);
    let axis = Vec3::new(-x, -y, -z);
    let twice = axis.cross(from) * 2.0;
    let here = from + twice * w + axis.cross(twice);
    // A whole turn on, so the nearest is never below the first.
    let round = (mathf::atan2(here.z, here.x) / TAU + 1.0) * f64::from(WAYS);
    mathf::round_i32(round).unsigned_abs() % WAYS
}

/// How far `(x, z)` is from the road and the tower.
fn off_road(x: f64, z: f64) -> f64 {
    ROAD.iter()
        .map(|&(at_x, at_z, _)| hypot(x - at_x, z - at_z))
        .fold(hypot(x - TOWER.0, z - TOWER.1), fmin)
}

#[cfg(test)]
#[path = "crag_tests.rs"]
mod tests;
