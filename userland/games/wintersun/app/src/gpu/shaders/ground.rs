//! The ground: its meshes carried through the view, and each fragment splatted from
//! its quad's grounds and lit, all in the one pass.
//!
//! What the software engine does a fragment at a time and by the integer, these do
//! where it costs a GPU least. What changes evenly over a triangle is found at its
//! corners: how far the ground lies apart a pixel on, which picks the level its
//! materials are read at, and how far the mist and the fog close over it. A tile is
//! wrapped and its level clamped by its sampler. And a quad's fragments are drawn by
//! the least of three stages that draws it whole ([`Kind`]), none of which branches:
//! a ground too light to show takes no share of its pixel however it is read.

use core::f64::consts::LN_2;

use tairix_raster::view::Perspective;
use tairix_spirv::write::{Code, Flat, Layers, Real, Shader, Slot, Texture, Whole, Word};
use tairix_spirv::write::{Value, B, F, I2, U, V2, V3, V4};
use tairix_spirv::{block, Admitted, BuildError};
use tairix_util::mathf;
use tairix_wintersun_art::material::TILE_SIDE;
use tairix_wintersun_art::splat::{BLEND_DEPTH, HEIGHT_SHIFT};
use tairix_wintersun_world::blend::BLEND_SLOTS;
use tairix_wintersun_world::geom::CELL_SUB_UNITS;

use super::channels;
use crate::light::{Sky, FOG_DEPTH, MIST_CEILING};
use crate::mesh::WORLD_PER_ELEVATION;
use crate::raster::BAYER;

/// The quads a pair of stages draws.
#[derive(Copy, Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Kind {
    /// Of one ground, no corner of them steep.
    Plain,
    /// Of any grounds, no corner of them steep.
    Blended,
    /// Any: a steep one reads its materials in the plane it most nearly faces.
    Upright,
}

/// Where each attribute is read, each four words: where a vertex lies and how it
/// faces; how it is displaced and where in its mesh it lies, and the grounds of the
/// quad it is the first corner of; and those grounds' weights at its corners.
pub(crate) const PLACE: u32 = 0;
pub(crate) const QUAD: u32 = 1;
pub(crate) const WEIGHTS: u32 = 2;

/// Where each image is bound with its sampler: the grounds' tiles, a ground to a
/// layer, and the sun's gain by where a normal falls.
pub(crate) const TILES: u32 = 0;
pub(crate) const TINTS: u32 = 1;

/// The fields of a vertex's place in its mesh, as `(first bit, bits)`: its column and
/// row in its quad's terms — the quad it is the first corner of, and how far past that
/// it lies — how many doublings of [`COARSER`] sub-units lie between two vertices, and
/// how many grounds its quad draws.
pub(crate) const COLUMN: (u32, u32) = (0, 7);
pub(crate) const ROW: (u32, u32) = (7, 7);
pub(crate) const PAST_COLUMN: (u32, u32) = (14, 1);
pub(crate) const PAST_ROW: (u32, u32) = (15, 1);
pub(crate) const STRIDE: (u32, u32) = (16, 4);
pub(crate) const DRAWN: (u32, u32) = (20, 3);

block! {
    /// What the ground's vertices are pushed: the eye, the view and its light.
    pub(crate) struct Push, PushView {
        /// The eye's whole sub-units east and south.
        eye: [i32; 2],
        /// What is left of them, and its height.
        beside: [f32; 3],
        /// The view's axes: across the screen, down it and into it.
        axes: [[f32; 3]; 3],
        /// What a view-space place across and down is scaled by to lie in clip space, and
        /// the near plane's distance.
        lens: [f32; 3],
        /// The octaves of ground a pixel spans a sub-unit of ground at a sub-unit's
        /// distance.
        span: f32,
        /// The mist's colour.
        mist: [f32; 3],
        /// The most of it there is.
        thickest: f32,
        /// How much it thins a sub-unit up.
        thinning: f32,
        /// The octaves the view is dimmed by a sub-unit of distance.
        closing: f32,
        /// The colour of what is left.
        horizon: [f32; 3],
    }
}

impl Push {
    /// What draws the ground as `camera` sees it, under `sky`.
    pub(crate) fn of(camera: &Perspective, sky: &Sky) -> Self {
        let eye = camera.eye();
        let [east, south] = [eye[0], eye[1]].map(mathf::floor);
        let along = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
            .map(|axis| camera.direction(axis).map(mathf::single));
        let (across, below) = camera.centre();
        let focal = camera.focal();
        let thickest = f64::from(sky.mist_depth) / 255.0;
        let ceiling = f64::from(MIST_CEILING) * f64::from(WORLD_PER_ELEVATION);
        let normal = mathf::log2(f64::from(crate::mesh::NORMAL_ONE));
        Self {
            eye: [east, south].map(mathf::round_i32),
            beside: [eye[0] - east, eye[1] - south, eye[2]].map(mathf::single),
            axes: [0, 1, 2].map(|at| along.map(|seen| seen[at])),
            lens: [focal / across, focal / below, camera.near()].map(mathf::single),
            span: mathf::single(0.5 * normal - mathf::log2(focal)),
            mist: channels(sky.mist),
            thickest: mathf::single(thickest),
            thinning: mathf::single(thickest / ceiling),
            closing: mathf::single(-1.0 / (FOG_DEPTH * LN_2)),
            horizon: channels(sky.horizon),
        }
    }
}

/// A sample's coordinates count so many sub-units, so what scales them to a ground's
/// tile is a half every device holds whole.
const COARSER: f32 = 16.0;
pub(crate) const COARSER_LOG2: u32 = 4;

/// The score of a ground a quad does not draw at any of its corners: below every
/// other, so it takes no share.
const UNDRAWN: f32 = -1024.0;

/// What the vertices hand the fragments, each at its location.
#[derive(Copy, Clone, Debug)]
struct Carried {
    /// Where its materials are read, in [`COARSER`] sub-units, the octaves of ground a
    /// pixel spans there, and how much of its light reaches the eye.
    reading: Slot<Real, 4>,
    /// Its normal, and the first two channels of what veils it.
    facing: Slot<Real, 4>,
    /// The last.
    veil: Slot<Real, 1>,
    /// Where a face toward the east reads beside its own plane's, and any upright one:
    /// along it, and down.
    upright: Option<Slot<Real, 2>>,
    grounds: Grounds,
}

/// A quad's grounds, as its fragments are handed them: halves, two to a word.
#[derive(Copy, Clone, Debug)]
enum Grounds {
    /// Its only one's layer and grain, and what scales it to its tile.
    One(Slot<Word, 2>),
    /// Its every one's.
    Many(Many),
}

/// What is told of the several grounds of a quad.
#[derive(Copy, Clone, Debug)]
struct Many {
    /// The column and row a fragment lies at, in its mesh's quads.
    place: Slot<Real, 2>,
    /// Each one's layer and grain.
    layers: Slot<Word, 4>,
    /// What scales each to its tile, and the quad's own column and row.
    scales: Slot<Word, 3>,
    /// Each one's weight at the quad's first corner and how it changes across it, then
    /// down it and both ways.
    weights: [Slot<Word, 4>; 2],
}

/// Which end of what is carried a stage is: the vertices give it, and the fragments take
/// it, in perspective or as their first corner has it.
#[derive(Copy, Clone, Debug)]
enum End {
    Given,
    Taken,
}

impl End {
    fn smooth<const N: usize>(self, stage: &mut Shader, at: u32) -> Slot<Real, N> {
        match self {
            Self::Given => stage.output(at),
            Self::Taken => stage.input(at),
        }
    }

    fn flat<const N: usize>(self, stage: &mut Shader, at: u32) -> Slot<Word, N> {
        match self {
            Self::Given => stage.output(at),
            Self::Taken => stage.flat(at),
        }
    }
}

impl Carried {
    fn of(stage: &mut Shader, end: End, kind: Kind) -> Self {
        Self {
            reading: end.smooth(stage, 0),
            facing: end.smooth(stage, 1),
            veil: end.smooth(stage, 2),
            upright: match kind {
                Kind::Upright => Some(end.smooth(stage, 3)),
                Kind::Plain | Kind::Blended => None,
            },
            grounds: match kind {
                Kind::Plain => Grounds::One(end.flat(stage, 4)),
                Kind::Blended | Kind::Upright => Grounds::Many(Many {
                    place: end.smooth(stage, 5),
                    layers: end.flat(stage, 6),
                    scales: end.flat(stage, 7),
                    weights: [end.flat(stage, 8), end.flat(stage, 9)],
                }),
            },
        }
    }
}

/// A quad's grounds, and where its vertices read the weights of several.
#[derive(Copy, Clone, Debug)]
enum Told {
    One(Slot<Word, 2>),
    Many(Many, Slot<Word, 4>),
}

/// The vertex stage of `kind`: a vertex carried into the view, and what its fragments
/// are shaded from.
pub(crate) fn vertex(kind: Kind) -> Result<Admitted, BuildError> {
    let mut stage = Shader::vertex().pushed::<Push>();
    let place: Slot<Whole, 4> = stage.input(PLACE);
    let quad: Slot<Word, 4> = stage.input(QUAD);
    let position = stage.position();
    let out = Carried::of(&mut stage, End::Given, kind);
    let told = match out.grounds {
        Grounds::One(only) => Told::One(only),
        Grounds::Many(many) => Told::Many(many, stage.input(WEIGHTS)),
    };
    stage.main(|s| {
        let view = s.pushed::<Push>();
        let place = s.read(place);
        let height = place.z().to_real();
        let from_eye = from_eye(view, place.xy(), height);
        let [across, down, forward] = view.axes();
        let lens = view.lens();
        let depth = from_eye.dot(forward);
        let seen = s.vec2(from_eye.dot(across), from_eye.dot(down));
        s.write(position, (seen * lens.xy()).with(lens.z()).with(depth));

        let quad = s.read(quad);
        let (warp, at) = (quad.x(), quad.y());
        let faces = place.w().as_word();
        let own = signed_pair(s, faces, (16, 8));
        let octaves = octaves(view, (from_eye, own), depth);

        let corner = pair(s, at, [COLUMN, ROW]);
        let column = corner + pair(s, at, [PAST_COLUMN, PAST_ROW]);
        let spacing = at.field(STRIDE).to_real().exp2();
        let warp = signed_pair(s, warp, (0, 16)) * (1.0 / COARSER);
        let level = column * spacing + FIRST_CENTRE / COARSER;
        if let Some(upright) = out.upright {
            let below = warp.y() - height * (1.0 / COARSER);
            s.write(upright, s.vec2(level.y() + warp.x(), below));
        }

        let (clear, veil) = veil(view, height, depth);
        s.write(out.reading, (level + warp).with(octaves).with(clear));
        s.write(
            out.facing,
            signed_pair(s, faces, (0, 8)).with_pair(veil.xy()),
        );
        s.write(out.veil, veil.z());

        let of = (quad.z(), quad.w());
        match told {
            Told::One(only) => {
                let (layer, scale) = ground(s, of, 0);
                s.write(only, layer.with(s.vec2(scale, 0.0).as_halves()));
            }
            Told::Many(many, weights) => {
                s.write(many.place, column);
                let slots: [u32; BLEND_SLOTS] = [0, 1, 2, 3];
                let [one, two, three, four] = slots.map(|slot| ground(s, of, slot));
                s.write(many.layers, one.0.with(two.0).with(three.0).with(four.0));
                let sides = s.vec2(one.1, two.1).as_halves();
                let sides = sides.with(s.vec2(three.1, four.1).as_halves());
                s.write(many.scales, sides.with(corner.as_halves()));
                let drawn = at.field(DRAWN);
                let over = |slot, corners| over_quad(s, corners, s.word(slot).below(drawn));
                let weights = s.read(weights);
                let [near, far] = many.weights;
                s.write(near, over(0, weights.x()).with_pair(over(1, weights.y())));
                s.write(far, over(2, weights.z()).with_pair(over(3, weights.w())));
            }
        }
    })
}

/// Two fields of `word`, as singles.
fn pair<'c>(s: Code<'c>, word: U<'c>, [one, other]: [(u32, u32); 2]) -> V2<'c> {
    s.vec2(word.field(one).to_real(), word.field(other).to_real())
}

/// The `bits` of `word` from `at` on and the `bits` past them, each below nought where the
/// highest of its own is set.
fn signed_pair<'c>(s: Code<'c>, word: U<'c>, (at, bits): (i32, i32)) -> V2<'c> {
    let field = |at| word.signed_field((at, bits)).to_real();
    s.vec2(field(at), field(at + bits))
}

/// The layer and grain of the ground in `slot` of a quad's, as halves, and what scales it
/// to its tile: one over the tile's side.
fn ground<'c>(s: Code<'c>, (grounds, grains): (U<'c>, U<'c>), slot: u32) -> (U<'c>, F<'c>) {
    let held = (8 * slot, 8);
    let grain = grains.field(held).to_real();
    let layer = s.vec2(grounds.field(held).to_real(), grain);
    (layer.as_halves(), (-(grain + SIDE_OCTAVES)).exp2())
}

/// Where a chunk's first vertex, the centre of its first cell, lies past the chunk's
/// corner, where every ground's tile starts again.
#[allow(
    clippy::cast_precision_loss,
    reason = "half a cell, which a single holds exactly"
)]
const FIRST_CENTRE: f32 = (CELL_SUB_UNITS / 2) as f32;

/// The doublings from a texel's side to its tile's, of [`COARSER`] sub-units each, past
/// its grain.
const SIDE_OCTAVES: f32 = 4.0;
const _: () = assert!(TILE_SIDE == 256 && 1 << COARSER_LOG2 == 16);

/// Where the vertex at `place` and `height` lies from the eye.
fn from_eye<'c>(view: PushView<'c>, place: I2<'c>, height: F<'c>) -> V3<'c> {
    let beside = view.beside();
    let level = (place - view.eye()).to_real() - beside.xy();
    level.with(height - beside.z())
}

/// The octaves of ground a pixel spans where a surface facing `own`, its mesh's own
/// normal there, lies `from_eye` and `depth` into the view.
///
/// A pixel's share of a plane is the cube of its depth over its distance from the eye,
/// which is the same all over it, and the square of the focal length.
fn octaves<'c>(view: PushView<'c>, (from_eye, own): (V3<'c>, V2<'c>), depth: F<'c>) -> F<'c> {
    let up = (NORMAL_ONE * NORMAL_ONE - own.dot(own)).max(0.0).root();
    // A plane seen edge on: as far on as any level lies.
    let off = from_eye.dot(own.with(up)).abs().max(NORMAL_ONE);
    let depth = depth.max(view.lens().z());
    depth.log2() * 1.5 + view.span() + off.log2() * -0.5
}

/// A whole normal's length.
#[allow(
    clippy::cast_precision_loss,
    reason = "a hundred and twenty-seven, which a single holds exactly"
)]
const NORMAL_ONE: f32 = crate::mesh::NORMAL_ONE as f32;

/// How much of the light of a surface at `height`, `depth` into the view, reaches the
/// eye, and what the mist and the fog add to it.
fn veil<'c>(view: PushView<'c>, height: F<'c>, depth: F<'c>) -> (F<'c>, V3<'c>) {
    let thickest = view.thickest();
    let mist = (thickest - height * view.thinning()).clamp(0.0, thickest);
    let open = (depth.max(0.0) * view.closing()).exp2();
    let misted = mist * open;
    let added = view.mist() * misted + view.horizon() * (1.0 - open);
    (open - misted, added)
}

/// A ground's weight over its quad as halves two to a word, from its bytes at the
/// quad's corners: at the first, and how it changes across it; down it, and both. One that
/// is not `drawn` has the score of none.
fn over_quad<'c>(s: Code<'c>, corners: U<'c>, drawn: B<'c>) -> Value<'c, Word, 2> {
    let at = |corner: u32| corners.field((8 * corner, 8)).to_real();
    let (north_west, north_east, south_west, south_east) = (at(0), at(1), at(2), at(3));
    let across = north_east - north_west;
    let both = south_east - south_west - across;
    let first = s.vec2(drawn.either(north_west, UNDRAWN), across);
    first
        .as_halves()
        .with(s.vec2(south_west - north_west, both).as_halves())
}

/// The fragment stage of `kind`: the ground's colour where a fragment lies, lit.
pub(crate) fn fragment(kind: Kind) -> Result<Admitted, BuildError> {
    let mut stage = Shader::fragment();
    let at = stage.place();
    let taken = Carried::of(&mut stage, End::Taken, kind);
    let colour: Slot<Real, 4> = stage.output(0);
    let tiles = stage.texture::<Layers>(TILES).by_halves();
    let tints = stage.texture::<Flat>(TINTS).by_halves();
    stage.main(|s| {
        let given = s.read(taken.reading);
        let (octaves, clear) = (given.z(), given.w());
        let facing = s.read(taken.facing);
        let normal = facing.xy();
        let dither = dither(s.read(at).xy().to_whole());
        let octave = (octaves + dither).floor();
        let place = match taken.upright {
            None => given.xy(),
            Some(upright) => reading(s, normal, (given.xy(), s.read(upright)), dither),
        };
        let texel = |layer, scale| texel(s, tiles, (layer, place * scale), octave);
        let albedo = match taken.grounds {
            Grounds::One(only) => {
                let only = s.read(only);
                texel(only.x(), only.y().halves().x()).xyz()
            }
            Grounds::Many(many) => {
                let (layers, scales) = (s.read(many.layers), s.read(many.scales));
                let (near, far) = (scales.x().halves(), scales.y().halves());
                let texels: [_; BLEND_SLOTS] = [
                    texel(layers.x(), near.x()),
                    texel(layers.y(), near.y()),
                    texel(layers.z(), far.x()),
                    texel(layers.w(), far.y()),
                ];
                let within = s.read(many.place) - scales.z().halves();
                blend(texels, many.weights.map(|weights| s.read(weights)), within)
            }
        };
        let gain = s.sample_level(tints, normal * (1.0 / 256.0) + 0.5, 0.0);
        let lit = (albedo * gain.xyz()).min(1.0);
        let veil = facing.zw().with(s.read(taken.veil));
        s.write(colour, (lit * clear + veil).with(1.0));
    })
}

/// What the ground whose layer and grain `layer` holds is at `place` of its tile, where a
/// pixel spans `octave` octaves of ground.
fn texel<'c>(
    s: Code<'c>,
    tiles: Texture<Layers>,
    (layer, place): (U<'c>, V2<'c>),
    octave: F<'c>,
) -> V4<'c> {
    let layer = layer.halves();
    s.sample_level(tiles, place.with(layer.x()), octave - layer.y())
}

// What `dither` makes of a pixel's bits is what the software engine looks up.
const _: () = {
    let mut at = 0;
    while at < BAYER.len() {
        let (x, y) = (at % 4, at / 4);
        let crossed = x ^ y;
        let sixteenths = (crossed & 1) << 3 | (y & 1) << 2 | crossed & 2 | y >> 1 & 1;
        assert!(BAYER[at] as usize == sixteenths);
        at += 1;
    }
};

/// Pixel `at`'s place in the four-by-four ordered dither, of one: [`BAYER`]'s sixteenths,
/// from its place's bits.
fn dither(at: I2<'_>) -> F<'_> {
    let (x, y) = (at.x(), at.y());
    let crossed = x ^ y;
    // The bits of the two, nearest first, each a half of what the one before is.
    let upper = ((crossed & 1) << 3) + ((y & 1) << 2);
    let lower = (crossed & 2) + ((y >> 1) & 1);
    (upper + lower).to_real() * (1.0 / 16.0)
}

/// Where in its materials a fragment facing `normal` reads: its own place in the ground's
/// plane, `level`, or on a steep face the upright one it most nearly faces, `upright` how
/// far along one toward the east it lies and how far down either, as
/// `crate::raster::Reading` picks one.
fn reading<'c>(
    s: Code<'c>,
    normal: V2<'c>,
    (level, upright): (V2<'c>, V2<'c>),
    dither: F<'c>,
) -> V2<'c> {
    let square = normal * normal;
    let flat = square.x() + square.y();
    let up = (NORMAL_ONE * NORMAL_ONE - flat).max(0.0);
    let share = |square: F<'c>| {
        let fourth = square * square;
        fourth * fourth
    };
    let (ground, meridian, parallel) = (share(up), share(square.x()), share(square.y()));
    let past = ground + meridian;
    let pick = (past + parallel) * (dither + 1.0 / 32.0);
    let along = pick.below(past).either(upright.x(), level.x());
    flat.below(GENTLE)
        .or(pick.below(ground))
        .pick(level, s.vec2(along, upright.y()))
}

/// [`crate::raster::GENTLE`], a single.
#[allow(
    clippy::cast_precision_loss,
    reason = "the square of less than a hundred and twenty-seven"
)]
const GENTLE: f32 = crate::raster::GENTLE as f32;

/// The colour `texels` blend to `within` their quad: each ground standing by its weight
/// there, as `near` and `far` have it, and its own relief, and the highest sharing the
/// pixel by how far they stand above the rest, as `tairix_wintersun_art::splat::fragment`
/// blends them.
fn blend<'c>(
    texels: [V4<'c>; BLEND_SLOTS],
    [near, far]: [Value<'c, Word, 4>; 2],
    within: V2<'c>,
) -> V3<'c> {
    let relief = 255.0 / f32::from(1u8 << HEIGHT_SHIFT);
    let (across, down) = (within.x(), within.y());
    let both = across * down;
    let stand = |texel: V4<'c>, first: U<'c>, below: U<'c>| {
        let (first, below) = (first.halves(), below.halves());
        let weight = across * first.y() + first.x() + down * below.x() + both * below.y();
        texel.w() * relief + weight
    };
    let [one, two, three, four] = texels;
    let stands = [
        stand(one, near.x(), near.y()),
        stand(two, near.z(), near.w()),
        stand(three, far.x(), far.y()),
        stand(four, far.z(), far.w()),
    ];
    let [first, second, third, last] = stands;
    let floor = first.max(second).max(third.max(last)) - f32::from(BLEND_DEPTH);
    let share = |texel: V4<'c>, stand: F<'c>| {
        let share = (stand - floor).max(0.0);
        (texel.xyz() * share).with(share)
    };
    let sum = share(one, first) + share(two, second) + share(three, third) + share(four, last);
    sum.xyz() / sum.w()
}
