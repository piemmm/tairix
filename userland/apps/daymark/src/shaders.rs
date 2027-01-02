//! The programs the scene is drawn with, each a module written in Rust and committed under
//! `spv/` as the SPIR-V it builds: `cargo xtask shaders` builds them all and fails closed
//! where one has drifted, so the demo carries no compiler.

mod beam;
pub(crate) mod finish;
pub(crate) mod glow;
pub(crate) mod grass;
mod gull;
pub(crate) mod land;
pub(crate) mod rock;
pub(crate) mod sea;
mod sky;
pub(crate) mod solid;
pub(crate) mod stars;
pub(crate) mod words;

use tairix_shaders::draws::Drawn;
use tairix_shaders::Committed;
use tairix_spirv::write::{
    Code, Depths, Flat, Layers, Real, Shader, Slot, Switch, Texture, B, F, V2, V3, V4,
};
use tairix_spirv::{block, Admitted, BuildError};

use crate::cast::SIDE;
use crate::frame::TALL;
use crate::land::{CORNER, SIDE as LAND_SIDE, TOWER, TOWER_GROUND};
use crate::sky::RIM;
use crate::solid::LAMP;

macro_rules! drawn {
    ($($(#[$doc:meta])* $name:ident = $build:path, $file:literal;)*) => {
        $(
            $(#[$doc])*
            pub(crate) const $name: Drawn = Drawn {
                name: $file,
                build: $build,
                spirv: include_bytes!(concat!("../spv/", $file, ".spv")),
            };
        )*

        /// Every module committed under `spv/`.
        pub fn committed() -> impl Iterator<Item = Committed> {
            [$($name),*]
                .into_iter()
                .map(|drawn: Drawn| (drawn.name, drawn.spirv, (drawn.build)()))
        }
    };
}

drawn! {
    /// The land's vertices, a patch of it an instance.
    LAND_VERTEX = land::vertex, "land_vertex";
    /// The land's surface.
    LAND_FRAGMENT = land::fragment, "land_fragment";
    /// The sea's vertices, rings about the eye.
    SEA_VERTEX = sea::vertex, "sea_vertex";
    /// The sea's surface.
    SEA_FRAGMENT = sea::fragment, "sea_fragment";
    /// A floor under the sea, which hides what the water does.
    SEA_FLOOR = sea::floor, "sea_floor";
    /// The triangle that covers the view, each corner the way it looks.
    SKY_VERTEX = sky::vertex, "sky_vertex";
    /// The sky, wherever nothing stands before it.
    SKY_FRAGMENT = sky::fragment, "sky_fragment";
    /// What is built and strewn: a shape's corners, where each of it stands.
    SOLID_VERTEX = solid::vertex, "solid_vertex";
    /// The tower's paint.
    PAINTED = solid::painted, "painted";
    /// The rocks: a face's corners, where each of them lies.
    ROCK_VERTEX = rock::vertex, "rock_vertex";
    /// Their faces.
    ROCK = rock::fragment, "rock";
    /// The rocks as the light sees them.
    ROCK_CAST = rock::cast, "rock_cast";
    /// The far coast, its corners as they are seen.
    FAR_VERTEX = solid::far_vertex, "far_vertex";
    /// Blades of grass near the eye, a square of turf an instance.
    GRASS_VERTEX = grass::vertex, "grass_vertex";
    /// The gulls, each a few triangles.
    GULL_VERTEX = gull::vertex, "gull_vertex";
    /// What is as its corners are.
    SHOWN = shown, "shown";
    /// The tower as the light sees it.
    CAST = solid::cast, "cast";
    /// The stars, a square each.
    STAR_VERTEX = stars::vertex, "star_vertex";
    /// One star.
    STAR = stars::fragment, "star";
    /// The moon's square.
    MOON_VERTEX = stars::moon_vertex, "moon_vertex";
    /// The moon.
    MOON = stars::moon, "moon";
    /// The lamp's beams.
    BEAM_VERTEX = beam::vertex, "beam_vertex";
    /// The haze they light.
    BEAM = beam::fragment, "beam";
    /// The light about the lamp itself.
    FLARE_VERTEX = beam::flare_vertex, "flare_vertex";
    /// The same.
    FLARE = beam::flare, "flare";
    /// What the sea mirrors at half its size.
    HALVED = glow::halved, "halved";
    /// What is brightest of the scene, gathered at a quarter of its size.
    BRIGHTEST = glow::brightest, "brightest";
    /// An image gathered at half its size.
    GATHER = glow::gather, "gather";
    /// An image spread over one twice its size.
    SPREAD = glow::spread, "spread";
    /// The light streaming from the sun past what stands before it.
    SHAFTS = glow::shafts, "shafts";
    /// The scene as the window shows it.
    FINISH = finish::fragment, "finish";
    /// A plate of words over the window.
    WORDS = words::fragment, "words";
}

block! {
    /// What every program of the scene is told of the moment.
    pub(crate) struct View, ViewIn {
        /// The columns that take a place to where it is seen.
        clip: [[f32; 4]; 4],
        /// Where the eye is.
        eye: [f32; 3],
        /// The seconds gone by, and how far the picture's own grain has moved by them.
        seconds: f32,
        stirred: f32,
        /// The way to the light that casts shadows.
        toward: [f32; 3],
        /// That light's colour as it reaches the sea.
        light: [f32; 3],
        /// What of when the lights reach a place is weighed for how much of this one does.
        reached: [f32; 4],
        /// The sky's light on a surface, evenly and by its facing along each axis.
        around: [[f32; 3]; 4],
        /// The way the lamp's first beam points, level, and how bright it burns.
        beam: [f32; 3],
        /// The sun's colour among the ice clouds, and how far they have drifted.
        high: [f32; 3],
        drift: [f32; 2],
        /// How high over the ground beneath it the eye is.
        above: f32,
        /// The level way the view's right lies.
        side: [f32; 2],
        /// One over the width and the height of the picture, in pixels.
        over: [f32; 2],
        /// The middle of what is drawn as the light sees it, and one over how far about it
        /// that reaches.
        cast: [f32; 4],
        /// What takes a place as it is seen so to where it is seen in the finer square about
        /// the eye: how many times farther from the middle, and how much farther each way.
        near: [f32; 4],
    }
}

/// One over how far the air hides a third of what is seen through it.
const HAZE: f32 = 1.0 / 14_000.0;

/// How wide a pixel is a metre away.
fn pixel_wide(view: ViewIn<'_>) -> F<'_> {
    view.over().y() * single(2.0 * TALL)
}

impl View {
    /// How bright the lamp burns.
    pub(crate) const fn burning(&self) -> f32 {
        self.beam[2]
    }
}

/// What a pipeline is made knowing, each a switch of its programs: which pass it is for,
/// and what none of its work need do. A frame's parts are sorted by them, so none asks a
/// pixel what all about it answer alike.
pub(crate) mod switch {
    /// What the sea mirrors is drawn.
    pub(crate) const MIRRORED: u32 = 0;
    /// Rock, sand or road shows in it beside turf.
    pub(crate) const VARIED: u32 = 1;
    /// A shadow something casts may fall on it.
    pub(crate) const CLOSE: u32 = 2;
    /// The lamp burns.
    pub(crate) const NIGHT: u32 = 3;
    /// The sea's bed shows, and waves break on it.
    pub(crate) const SHORE: u32 = 4;
    /// It stands beside the eye, where its very face shows.
    pub(crate) const BESIDE: u32 = 5;
    /// It lies a little under itself, to hide what is behind it.
    pub(crate) const SUNK: u32 = 6;
    /// Light streams from the sun past what stands before it.
    pub(crate) const STREAMED: u32 = 7;
}

/// How many gulls there are, and the corners of each.
pub(crate) const GULLS: u32 = gull::COUNT;
/// The same.
pub(crate) const GULL_CORNERS: u32 = gull::CORNERS;

/// The corners of a beam's strip.
pub(crate) const BEAM_CORNERS: u32 = 2 * beam::STEPS as u32;

/// Where each image the scene's programs read is bound.
pub(crate) mod bound {
    /// The land's height.
    pub(crate) const HEIGHTS: u32 = 0;
    /// Which way the land faces, how open it lies to the sky, and its hue.
    pub(crate) const GROUND: u32 = 1;
    /// What covers it.
    pub(crate) const COVER: u32 = 2;
    /// The grain of everything.
    pub(crate) const GRAIN: u32 = 3;
    /// The sky.
    pub(crate) const DOME: u32 = 4;
    /// How each of the sea's first squares moves it.
    pub(crate) const LIFTS: [u32; 2] = [5, 6];
    /// How each of them tilts it.
    pub(crate) const TILTS: [u32; 3] = [7, 8, 9];
    /// The ice clouds.
    pub(crate) const CLOUDS: u32 = 10;
    /// When the lights reach the land.
    pub(crate) const LIT: u32 = 11;
    /// The tower as the light sees it.
    pub(crate) const CAST: u32 = 12;
    /// What the sea mirrors.
    pub(crate) const MIRROR: u32 = 13;
    /// The image a program that makes one of another reads.
    pub(crate) const SEEN: u32 = 0;
    /// The scene's glow, and the light streaming through it.
    pub(crate) const GLOW: u32 = 1;
    pub(crate) const STREAMS: u32 = 2;
    /// What each colour of light is shown as.
    pub(crate) const GRADE: u32 = 3;
}

/// The heights the land's image holds, from black to white.
pub(crate) const LOWEST: f64 = -40.0;
pub(crate) const HIGHEST: f64 = 90.0;

/// A constant as a stage is given it.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a constant of the scene, near enough as a single"
)]
const fn single(value: f64) -> f32 {
    value as f32
}

/// Where `place`, on the land's square, is on its images.
fn on_land<'c>(s: Code<'c>, place: V2<'c>) -> V2<'c> {
    let corner = s.reals([CORNER.0, CORNER.1].map(single));
    (place - corner) * single(1.0 / LAND_SIDE)
}

/// Where the eye sees `place`.
fn seen_at<'c>(view: ViewIn<'c>, place: V3<'c>) -> V4<'c> {
    let [across, up, away, from] = view.clip();
    across * place.x() + up * place.y() + away * place.z() + from
}

/// How much of its height is taken from a mirrored place's nearness: less than what would
/// leave any without one, whichever way the eye looks.
const CUT: f32 = 0.9;
const _: () = assert!((CUT as f64) * (CUT as f64) * (1.0 + TALL * TALL) < 1.0);

/// Where the eye sees `place`, or where it is `mirrored`, sees the sea throw it back: as far
/// under the sea as it stands over it, and no nearer than the sea's own level, which cuts
/// away what lies under that before any of it is drawn.
fn seen_or<'c>(s: Code<'c>, view: ViewIn<'c>, mirrored: B<'c>, place: V3<'c>) -> V4<'c> {
    let height = place.y();
    let under = s.vec3(place.x(), -height, place.z());
    let seen = seen_at(view, mirrored.pick(under, place));
    let near = mirrored.either(seen.w() - height * CUT, seen.z());
    s.vec2(seen.x(), seen.y()).with(near).with(seen.w())
}

/// The sky's colour the way `dir`, one long, looks: the horizon's below it.
fn sky_seen<'c>(s: Code<'c>, dome: Texture<Flat>, dir: V3<'c>) -> V3<'c> {
    let level = dir.xz();
    let round = level * level.dot(level).max(1e-8).inverse_root();
    let out = 1.0 - dir.y().max(0.0).root();
    let place = round * (out * (0.5 * single(1.0 / RIM))) + 0.5;
    s.sample_level(dome, place, 0.0).xyz()
}

/// The grain of layer `layer` on a surface facing `facing` that is seen from the side, `over`
/// to the metre: its texel, and which way that tilts the surface. It is read `level` halvings
/// down where that is told, as it has to be wherever a pixel's neighbours may not read it.
///
/// It is laid by two upright planes, each across the other's blind side and both running the
/// same way along `x`, so beds of rock slant alike on either side of a ridge.
fn grain_beside<'c>(
    s: Code<'c>,
    grain: Texture<Layers>,
    (at, facing): (V3<'c>, V3<'c>),
    (layer, over): (f32, f32),
    level: Option<F<'c>>,
) -> (V4<'c>, V3<'c>) {
    const HALF: f32 = core::f32::consts::FRAC_1_SQRT_2;
    let down = at.y() * -over;
    let (x, z) = (at.x() * (HALF * over), at.z() * (HALF * over));
    let of = |across: F<'c>| {
        let place = s.vec3(across, down, layer);
        match level {
            Some(level) => s.sample_level(grain, place, level),
            None => s.sample(grain, place),
        }
    };
    let (first, second) = (of(x + z), of(x - z));
    let toward = facing.x() + facing.z();
    let level = facing.xz();
    let share = (toward * toward / (level.dot(level) * 2.0 + 1e-4)).eased(0.32, 0.68);
    let texel = first.mix(second, share);
    let tilt = texel.xy() * 2.0 - 1.0;
    let across = tilt.x() * HALF;
    let turned = across * (1.0 - share * 2.0);
    (texel, s.vec3(across, -tilt.y(), turned))
}

/// The level of an image whose texels are `each` metres wide that shows it pixel for pixel
/// where one is `wide` across.
fn level_at(wide: F<'_>, each: f32) -> F<'_> {
    (wide * (1.0 / each)).max(1.0).log2()
}

/// The sky's light on a surface facing `facing`, a white one's brightness.
fn sky_on<'c>(view: ViewIn<'c>, facing: V3<'c>) -> V3<'c> {
    let [even, x, y, z] = view.around();
    even + x * facing.x() + y * facing.y() + z * facing.z()
}

/// The air between the eye and what it sees `sight` from it: the light it lays over it, and
/// the share of its own it lets by. It changes so slowly that a corner tells it for all of
/// a triangle.
fn air<'c>(s: Code<'c>, dome: Texture<Flat>, sight: V3<'c>) -> V4<'c> {
    let near = sight.dot(sight).max(1e-4).inverse_root();
    let dir = sight * near;
    let kept = (sight.dot(dir) * -HAZE).exp2();
    // The air's own light is the sky's a little above where one looks.
    let up = s.vec3(dir.x(), dir.y().max(0.0) + 0.03, dir.z());
    (sky_seen(s, dome, up) * (1.0 - kept)).with(kept)
}

/// `colour` as it is seen through `air`.
fn through<'c>(air: V4<'c>, colour: V3<'c>) -> V3<'c> {
    colour * air.w() + air.xyz()
}

/// How far on each pixel across and each down is from the last in a grain no two neighbours
/// share, and how many times round a whole of that is: Jimenez's interleaved gradient noise
/// ("Next Generation Post Processing in Call of Duty: Advanced Warfare", 2014).
pub(crate) const GRAIN: [f64; 3] = [0.067_110_56, 0.005_837_15, 52.982_918];

/// How far along that grain the pixel at `place` is, and the share of one a place so far
/// `along` it has.
fn along(place: V4<'_>) -> F<'_> {
    place.x() * single(GRAIN[0]) + place.y() * single(GRAIN[1])
}
/// The same.
fn grained(along: F<'_>) -> F<'_> {
    (along.fract() * single(GRAIN[2])).fract()
}

/// A share of one for the pixel at `place`, spread evenly over its neighbours, and
/// differently from one moment to the next.
fn spread<'c>(place: V4<'c>, view: ViewIn<'c>) -> F<'c> {
    grained(along(place) + view.stirred())
}

/// What is written of `colour`: a pixel's own share of a step more or less, so the few bits
/// the scene's light is held by never show as bands.
fn unbanded<'c>(view: ViewIn<'c>, colour: V3<'c>, place: V4<'c>) -> V3<'c> {
    /// Between the step of the six bits of red and green and of blue's five.
    const STEP: f32 = 0.022;
    colour * (spread(place, view) * STEP + (1.0 - 0.5 * STEP))
}

/// Where the lamp burns.
const BURNING: [f32; 3] = [
    single(TOWER.0),
    single(TOWER_GROUND + LAMP),
    single(TOWER.1),
];

/// The colour it burns.
const WARM: [f32; 3] = [1.0, 0.74, 0.42];

/// `at` as the light sees it: across, up and toward it, one as far as its picture reaches.
fn from_light<'c>(s: Code<'c>, view: ViewIn<'c>, at: V3<'c>) -> V3<'c> {
    let (toward, cast) = (view.toward(), view.cast());
    let across = s.vec3(toward.z(), 0.0, -toward.x()).unit();
    let up = toward.cross(across);
    let off = (at - cast.xyz()) * cast.w();
    s.vec3(off.dot(across), off.dot(up), off.dot(toward))
}

/// Where a place lies in what the light sees.
struct Lies<'c> {
    /// Its place on the picture of both squares, in texels.
    texels: V2<'c>,
    /// How near the light it is, a little nearer than that so nothing shades itself.
    near: F<'c>,
    /// How far within them it is: shadows fade where the wider ends, whatever stands across
    /// its edge.
    inside: F<'c>,
}

/// Where a place `seen` from the light by [`from_light`] lies: in the finer square where
/// that holds it, beside the wider on one picture.
fn lies<'c>(s: Code<'c>, view: ViewIn<'c>, seen: V3<'c>) -> Lies<'c> {
    let [times, x, y, z] = {
        let near = view.near();
        [near.x(), near.y(), near.z(), near.w()]
    };
    let fine = seen * times + s.vec3(x, y, z);
    // As far within its edge as the texels about a place reach, and no farther from the
    // light than what throws shadows is drawn in it.
    let held = fine
        .x()
        .abs()
        .max(fine.y().abs())
        .max(-fine.z())
        .below(0.99);
    let at = held.pick(fine, seen);
    let half = 0.5 * f32::from(SIDE);
    Lies {
        texels: at.xy() * half + s.vec2(held.either(half, 3.0 * half), half),
        near: (at.z() * 0.5 + 0.5).held() + 0.0022,
        inside: held.either(1.0, ((1.0 - at.x().abs().max(at.y().abs())) * 24.0).held()),
    }
}

/// A texel of the picture of both squares the light sees, as a share of its sides.
const CAST_TEXEL: [f32; 2] = [0.5 / SIDE as f32, 1.0 / SIDE as f32];

/// What stands about as the light sees it, and whether any of it reaches what is drawn.
type Others<'c> = (ViewIn<'c>, Depths, Switch);

/// How much of its light what stands about spares a place `seen` from it by [`from_light`].
fn spared<'c>(s: Code<'c>, (view, cast, close): Others<'c>, seen: V3<'c>) -> F<'c> {
    let spared = s.var(s.real(1.0));
    s.when(s.on(close), || {
        // The sun is wide, so an edge of shadow is soft: the sixteen depths about the place,
        // each by how much of a square two of them wide lies over it. Whole texels apart,
        // the four squares' shares of theirs are the same.
        let lies = lies(s, view, seen);
        let four = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)].map(|(x, y)| {
            let place = (lies.texels + s.reals([x, y])) * s.reals(CAST_TEXEL);
            s.compare_four(cast, place, lies.near)
        });
        let four = four[0] + four[1] + four[2] + four[3];
        let on = (lies.texels - 0.5).fract();
        let (below, above) = (
            four.w().mix(four.z(), on.x()),
            four.x().mix(four.y(), on.x()),
        );
        let passed = below.mix(above, on.y()) * 0.25;
        spared.set(1.0 - (1.0 - passed) * lies.inside);
    });
    spared.get()
}

/// What that leaves of `light`, not asked of what has none: for what much of is turned from
/// the sun.
fn past_others<'c>(s: Code<'c>, others: Others<'c>, (light, seen): (F<'c>, V3<'c>)) -> F<'c> {
    let (_, _, close) = others;
    let lit = s.var(light);
    s.when(s.on(close).and(light.above(0.0)), || {
        lit.set(light * spared(s, others, seen));
    });
    lit.get()
}

/// [`spared`] by one look, for what is too small to show an edge.
fn in_shadow<'c>(s: Code<'c>, (view, cast): (ViewIn<'c>, Depths), seen: V3<'c>) -> F<'c> {
    let lies = lies(s, view, seen);
    let lit = s.compare(cast, lies.texels * s.reals(CAST_TEXEL), lies.near);
    1.0 - (1.0 - lit) * lies.inside
}

/// How much of the light the land lets by to a place whose texel of when it does is `when`.
fn past_land<'c>(view: ViewIn<'c>, when: V4<'c>) -> F<'c> {
    let weighed = view.reached();
    (when.xyz().dot(weighed.xyz()) + weighed.w()).held()
}

/// The lamp's light on a surface at `at` facing `facing`, where `night` has it burn: its
/// beams as they pass, and what the lantern sheds about it. Turf stands up into what passes
/// over it, so `least` of it is caught whichever way the ground faces.
fn lamp_on<'c>(
    s: Code<'c>,
    (view, night): (ViewIn<'c>, Switch),
    (at, facing): (V3<'c>, V3<'c>),
    least: f32,
) -> V3<'c> {
    let lit = s.var(s.reals([0.0; 3]));
    let burns = view.beam().z();
    s.when(s.on(night), || {
        let from = at - s.reals(BURNING);
        let square = from.dot(from) + 4.0;
        let back = facing.dot(from) * square.inverse_root() * -1.0;
        let [x, z] = [view.beam().x(), view.beam().y()];
        let along = (from.x() * x + from.z() * z).abs();
        let across = from.x() * z - from.z() * x;
        // As wide as it has spread, and far taller, so it sweeps the slopes.
        let aside = across / (along * 0.045 + 0.8);
        let under = from.y() / (along * 0.20 + 2.0);
        let within = ((aside * aside + under * under) * -1.0).exp2();
        let beam = within * 26.0 / (square * 0.000_16 + 1.0);
        let shed = 260.0 / (square + 60.0);
        // The gallery stands in the way of whatever lies steeply under it: the tower's own
        // wall, and the ground about its foot.
        let level = from.xz();
        let steep = from.y() * level.dot(level).max(0.01).inverse_root() * -1.0;
        let clear = 1.0 - steep.eased(0.50, 0.64);
        let falls = back.max(0.0) * (1.0 - least) + least;
        lit.set(s.reals(WARM) * ((beam + shed) * falls * burns * clear));
    });
    lit.get()
}

/// What is as its corners are, and no more.
fn shown() -> Result<Admitted, BuildError> {
    let mut stage = fragments();
    let pixel = stage.place();
    let shown: Slot<Real, 3> = stage.input(0);
    let colour = stage.output(0);
    stage.main(|s| {
        let view = s.pushed::<View>();
        s.write(
            colour,
            unbanded(view, s.read(shown), s.read(pixel)).with(1.0),
        );
    })
}

/// A stage of vertices told of the moment.
fn vertices() -> Shader {
    Shader::vertex().pushed::<View>()
}

/// A stage of fragments told of it.
fn fragments() -> Shader {
    Shader::fragment().pushed::<View>()
}
