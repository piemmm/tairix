//! What is worked out once, as the demo starts: the land and what it is made of, the sea's
//! waves and the sky's light; and what is worked out of it for each frame.

use alloc::vec::Vec;
use core::f64::consts::TAU;

use tairix_noise::{fbm2, noise2, smoothstep};
use tairix_parallel::{for_each_band, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{self, byte, clamp, real, share, single};
use tairix_util::space::Vec3;

use crate::cast::{Cast, NOWHERE};
use crate::crag::{self, Crags, Lying, Rock, Seen, CUTS, SHAPES};
use crate::frame::{Camera, TALL};
use crate::grade::{Grades, Mixed};
use crate::grain::{self, Grain};
use crate::halved::{halvings, mean_bytes, Halved};
use crate::journey::{Moment, LENGTH};
use crate::land::{Land, SIDE, TOWER, TOWER_GROUND};
use crate::lit::Lit;
use crate::mesh::{self, Bounds, Laid, Patches, Rings};
use crate::sea::{Sea, Surface, Wind};
use crate::shaders::{View, GRAIN, HIGHEST, LOWEST};
use crate::sky::{Dome, Sky};
use crate::solid::{tower, Mesh};
use crate::stars::{self, Star};
use crate::turf::{self, Blades};
use crate::{far, Refused};

/// The wind the sea runs before.
const WIND: Wind = Wind {
    speed: 6.2,
    fetch: 55_000.0,
    heading: 0.55,
};

/// How finely the scene is made.
#[derive(Copy, Clone, Debug)]
pub struct Fineness {
    /// The places a side the land is kept at.
    pub land: usize,
    /// The waves a side of each of the sea's squares.
    pub sea: usize,
    /// The texels a side of the grain.
    pub grain: usize,
}

impl Fineness {
    /// As it is shown.
    pub const SHOWN: Self = Self {
        land: 1024,
        sea: 256,
        grain: grain::SIDE,
    };
}

/// The ice clouds of the wallpaper's sky as they lie in the plane they drift in, and their
/// texels across and away: `cargo xtask surfaces` lifts them from it.
pub const CLOUDS: (usize, usize) = (1024, 512);
const CLOUD: &[u8; CLOUDS.0 * CLOUDS.1] = include_bytes!("../surfaces/cloud.grey");

/// What frames of the scene are worked out of.
#[derive(Debug)]
pub struct Scene {
    land: Land,
    bounds: Bounds,
    crags: Crags,
    sea: Sea,
    sky: Sky,
    grades: Grades,
    /// How rough the waves too short to be seen are a metre away, and what more each
    /// doubling hides.
    rough: [f32; 2],
}

/// What a device keeps of the scene: an engine is made of it, and it is let go.
#[derive(Debug)]
pub struct Stock {
    /// The texels a side of the land's images.
    pub(crate) side: usize,
    /// The land's height, a sixteen-bit share of the way from its lowest to its highest.
    pub(crate) heights: Halved<[u8; 2]>,
    /// Which way it faces, and how open to the sky it lies.
    pub(crate) ground: Halved<[u8; 4]>,
    /// What covers it, and how dry its turf is.
    pub(crate) cover: Halved<[u8; 4]>,
    /// When the lights reach it.
    pub(crate) lit: Lit,
    pub(crate) grain: Grain,
    pub(crate) clouds: Halved<[u8; 1]>,
    pub(crate) tower: Mesh,
    /// Each shape of rock, its finest cut first.
    pub(crate) rocks: [[Rock; CUTS]; SHAPES],
    pub(crate) far: Mesh,
    /// The blades of a square of turf, cut for each distance.
    pub(crate) blades: [Blades; turf::COUNT],
    pub(crate) stars: Vec<Star>,
}

/// The ways a place is looked about from for how open it lies, and how many times each, ever
/// farther off.
const WAYS: usize = 12;
const LOOKS: usize = 7;

/// A look at the land from a place on it: which of the places it is kept at the look falls
/// between, from that one's own, how much each of the four counts, and one over how far it is.
#[derive(Copy, Clone, Default)]
struct Look {
    over: (isize, isize),
    shares: [f32; 4],
    near: f32,
}

/// What the place looked from is itself, in the middle of the four about it.
const HERE: Look = Look {
    over: (0, 0),
    shares: [0.25; 4],
    near: 0.0,
};

/// Every look from there, the places `cell` metres apart.
fn looks(cell: f64) -> [[Look; LOOKS]; WAYS] {
    core::array::from_fn(|way| {
        let angle = core::f64::consts::TAU * (real(way) + 0.5) / real(WAYS);
        let (dx, dz) = (mathf::cos(angle), mathf::sin(angle));
        let mut far = 1.4 / 1.75;
        core::array::from_fn(|_| {
            far *= 1.75;
            let place = |along: f64| {
                let at = along * far / cell + 0.5;
                let whole = mathf::floor(at);
                (mathf::round_i32(whole) as isize, at - whole)
            };
            let ((column, x), (row, z)) = (place(dx), place(dz));
            let shares = [(1.0 - x) * (1.0 - z), x * (1.0 - z), (1.0 - x) * z, x * z];
            Look {
                over: (column, row),
                shares: shares.map(single),
                near: single(1.0 / far),
            }
        })
    })
}

/// How open all of `land` lies to the sky, at every other place along each side of it: how
/// much of that the land about each leaves.
fn openness(land: &Land, runner: &dyn JobRunner) -> Result<Vec<f32>, Refused> {
    let side = (land.side() / 2).max(1);
    let looks = looks(land.cell());
    let heights = land.heights();
    // The land goes on past its edge as it is there.
    let held = |at: usize, over: isize| (2 * at).saturating_add_signed(over).min(land.side() - 1);
    let mut lies = fallible::filled(side * side, 0.0).ok_or(Refused::Memory)?;
    for_each_band(runner, &mut lies, (0, side), &|row, lies| {
        for (column, lies) in lies.iter_mut().enumerate() {
            let seen = |look: &Look| {
                let (x, z) = look.over;
                let (low, high) = (held(row, z) * land.side(), held(row, z + 1) * land.side());
                let (left, right) = (held(column, x), held(column, x + 1));
                let four = [low + left, low + right, high + left, high + right];
                let four = four.map(|at| heights.get(at).copied().unwrap_or_default());
                let mut sum = 0.0;
                for (height, share) in four.into_iter().zip(look.shares) {
                    sum += height * share;
                }
                sum
            };
            let height = seen(&HERE);
            let mut sum = 0.0;
            for way in &looks {
                let mut steepest = 0.0f32;
                for look in way {
                    steepest = steepest.max((seen(look).max(0.0) - height) * look.near);
                }
                // The sine of the horizon's height: what is over it is open.
                let steepest = f64::from(steepest);
                sum += 1.0 - steepest / mathf::sqrt(1.0 + steepest * steepest);
            }
            *lies = single(sum / real(WAYS));
        }
    });
    Ok(lies)
}

/// What `lies`, every other of `side` places a side, is at `(column, row)` of them all: a
/// share of each of the four about it.
fn between(lies: &[f32], side: usize, (column, row): (usize, usize)) -> f64 {
    let half = (side / 2).max(1);
    // Of the two it lies between, the nearer and the farther.
    let about = |at: usize| {
        let near = (at / 2).min(half - 1);
        let far = if at.is_multiple_of(2) {
            near.saturating_sub(1)
        } else {
            (near + 1).min(half - 1)
        };
        [(near, 0.75), (far, 0.25)]
    };
    let mut sum = 0.0;
    for (row, down) in about(row) {
        for (column, across) in about(column) {
            sum += down * across * f64::from(lies[row * half + column]);
        }
    }
    sum
}

/// The land's height as its image holds it, and every halving of it.
fn heights(land: &Land) -> Result<Halved<[u8; 2]>, Refused> {
    let side = land.side();
    let of = |height: f32| {
        let share = (f64::from(height) - LOWEST) / (HIGHEST - LOWEST);
        let whole = mathf::round_i32(clamp(share, 0.0, 1.0) * 65535.0);
        u16::try_from(whole).unwrap_or(u16::MAX)
    };
    let whole = land.heights().iter().map(|&at| of(at));
    let whole = fallible::collected(side * side, whole).ok_or(Refused::Memory)?;
    let levels = halvings(whole, (side, side), |four| {
        let sum: u32 = four.iter().map(|&height| u32::from(height)).sum();
        u16::try_from((sum + 2) / 4).unwrap_or(u16::MAX)
    })?;
    let mut held = Vec::new();
    for level in levels {
        let bytes = level.iter().map(|height| height.to_le_bytes());
        let bytes = fallible::collected(level.len(), bytes).ok_or(Refused::Memory)?;
        fallible::try_push(&mut held, bytes)?;
    }
    Ok(held)
}

/// Which way the land faces and how open it lies, and every halving of it.
fn ground(land: &Land, runner: &dyn JobRunner) -> Result<Halved<[u8; 4]>, Refused> {
    let side = land.side();
    let lies = openness(land, runner)?;
    let mut ground = fallible::filled(side * side, [0; 4]).ok_or(Refused::Memory)?;
    for_each_band(runner, &mut ground, (0, side), &|row, texels| {
        for (column, texel) in texels.iter_mut().enumerate() {
            let facing = land.facing((column, row));
            *texel = [
                0.5 + 0.5 * facing.x,
                0.5 + 0.5 * facing.y,
                0.5 + 0.5 * facing.z,
                between(&lies, side, (column, row)),
            ]
            .map(byte);
        }
    });
    halvings(ground, (side, side), mean_bytes)
}

/// What covers the land and how dry its turf is, and every halving of it.
fn cover(land: &Land, runner: &dyn JobRunner) -> Result<Halved<[u8; 4]>, Refused> {
    let side = land.side();
    let mut cover = fallible::filled(side * side, [0; 4]).ok_or(Refused::Memory)?;
    for_each_band(runner, &mut cover, (0, side), &|row, texels| {
        for (column, texel) in texels.iter_mut().enumerate() {
            let [rock, sand, road] = land.covers()[row * side + column];
            let (x, z) = (SIDE * share(column, side), SIDE * share(row, side));
            let dry = 0.52
                + 0.42 * fbm2(x / 34.0, z / 34.0, 81, (3, 0.55, 2.1))
                + 0.25 * noise2(x / 4.5, z / 4.5, 82);
            *texel = [rock, sand, road, byte(dry)];
        }
    });
    halvings(cover, (side, side), mean_bytes)
}

/// How a frame is to be drawn.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Wanted {
    /// The pixels it is drawn in, across and down.
    pub extent: (u32, u32),
    /// Those of the window it is laid over, whose shape it takes.
    pub window: (u32, u32),
    /// Whether by the hours' colours, or the scene's own.
    pub graded: bool,
}

impl Wanted {
    /// A frame by the hours' colours, a pixel for each of a window of `size`.
    #[must_use]
    pub const fn whole(size: (u32, u32)) -> Self {
        Self {
            extent: size,
            window: size,
            graded: true,
        }
    }

    fn aspect(&self) -> f64 {
        f64::from(self.window.0) / f64::from(self.window.1.max(1))
    }
}

/// How much of making the scene is behind, as [`Scene::new`] tells it: a share of one.
pub type Along<'a> = &'a mut dyn FnMut(f32);

impl Scene {
    /// The scene and what a device is to keep of it, made on every core of `runner`, `told`
    /// how far along that is.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub fn new(
        fineness: Fineness,
        runner: &dyn JobRunner,
        told: Along<'_>,
    ) -> Result<(Self, Stock), Refused> {
        let side = fineness.land;
        let land = Land::new(side, runner)?;
        let bounds = Bounds::new(&land)?;
        told(0.26);

        let heights = heights(&land)?;
        let ground = ground(&land, runner)?;
        told(0.37);
        let cover = cover(&land, runner)?;
        let clouds = CLOUD.iter().map(|&held| [held]);
        let clouds = fallible::collected(CLOUD.len(), clouds).ok_or(Refused::Memory)?;
        let clouds = halvings(clouds, CLOUDS, mean_bytes)?;
        told(0.42);

        let crags = Crags::new(&land)?;
        let sea = Sea::new(fineness.sea, &WIND, runner)?;
        // What a pixel cannot show of the slopes, about where most of the sea is seen.
        let (near, far) = (sea.rough(0.25), sea.rough(4.0));
        let more = (far - near) / 4.0;
        let rough = [single(near + 2.0 * more), single(more)];
        let grain = Grain::new(fineness.grain, runner)?;
        told(0.64);
        let lit = Lit::new(&land, side / 2, runner)?;
        told(0.74);
        let stock = Stock {
            side,
            heights,
            ground,
            cover,
            lit,
            grain,
            clouds,
            tower: tower(Vec3::new(TOWER.0, TOWER_GROUND, TOWER.1))?,
            rocks: crag::shapes(runner)?,
            far: far::coast()?,
            blades: [Blades::new(0)?, Blades::new(1)?, Blades::new(2)?],
            stars: stars::all()?,
        };
        let scene = Self {
            land,
            bounds,
            crags,
            sea,
            sky: Sky::new(runner)?,
            grades: Grades::new(runner)?,
            rough,
        };
        told(1.0);
        Ok((scene, stock))
    }

    /// The scene at `moment` as `wanted`, into `frame`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub fn work_out(
        &self,
        moment: &Moment,
        wanted: &Wanted,
        frame: &mut Frame,
        runner: &dyn JobRunner,
    ) -> Result<(), Refused> {
        let size = wanted.extent;
        let camera = Camera::new(moment.eye, moment.ahead, wanted.aspect());
        self.sea.at(moment.seconds, &mut frame.surface, runner)?;
        let mut lights = moment.lights;
        for light in &mut lights {
            light.strength = light.strength * moment.shown;
        }
        let glow = Vec3::new(0.000_022, 0.000_032, 0.000_054) * moment.shown;
        self.sky.lay(&lights, glow, &mut frame.dome, runner)?;
        frame.sea_side = self.sea.side();

        // Whichever of the two gives more light at the sea casts the shadows.
        let [sun, moon] = lights.map(|light| self.sky.reaching(&light));
        let by_moon = moon[0].luminance() > sun[0].luminance();
        let (key, reaching) = if by_moon {
            (lights[1].toward, moon)
        } else {
            (lights[0].toward, sun)
        };
        let casts = [
            Cast::near(camera.eye, camera.ahead, key),
            Cast::far((moment.about, moment.off), key),
        ];
        let under = self.land.height((camera.eye.x, camera.eye.z)).max(0.0);
        let above = (camera.eye.y - under).max(0.0);
        let pixel = 2.0 * TALL / f64::from(size.1.max(1));
        self.laid((&camera, above, pixel), &casts, frame)?;
        // Where nothing close by throws a shadow, the finer square is left out.
        let [near, far] = casts;
        let close = !frame.casting[0].runs.is_empty() || near.sees(TOWER_MIDDLE, TOWER_HALF);
        let [sun_light, moon_light] = lights;
        let night = moment.lamp;
        let mixed = if wanted.graded {
            Mixed::at(sun_light.toward.y)
        } else {
            Mixed::PLAIN
        };
        if frame.mixed != Some(mixed) {
            self.grades.lay(mixed, &mut frame.grade)?;
            frame.mixed = Some(mixed);
        }
        // An eye used to the dark makes out what the moon does not reach, by all the light
        // that is thrown about and that no table here follows.
        let mut around = frame.dome.around;
        for (part, fill) in around[0].iter_mut().zip(DARK) {
            *part += single(fill * night);
        }
        let (moon, sun) = (moon_light.toward, sun_light.toward);
        let shine = 1.15 * night;
        let lies = [
            moon.x, moon.y, moon.z, MOON_WIDE, sun.x, sun.y, sun.z, shine,
        ];
        fallible::try_push(&mut frame.standing, lies.map(single))?;
        let singles = |of: Vec3| [of.x, of.y, of.z].map(single);
        let view = View {
            clip: camera.clip(),
            eye: singles(camera.eye),
            seconds: single(moment.seconds),
            stirred: stirred(moment.seconds),
            toward: singles(key),
            light: singles(reaching[0]),
            reached: Lit::weighed(moment.seconds, by_moon).map(single),
            around,
            beam: [mathf::cos(moment.beam), mathf::sin(moment.beam), night].map(single),
            high: singles(reaching[1]),
            drift: drifted(moment.seconds),
            above: single(above),
            side: {
                let right = camera.across.normalized();
                [right.x, right.z].map(single)
            },
            over: over(size),
            cast: far.told(),
            near: if close { far.onto(&near) } else { NOWHERE },
        };
        let [come_x, come_y, come_z] = singles(moment.come);
        let [rough, hides] = self.rough;
        frame.told = Some(Told {
            view,
            sea: [come_x, come_y, come_z, rough, hides],
            near: close.then(|| near.told()),
            far: far::seen(camera.ahead, camera.across),
            night: night > 0.0,
            moon: night > 0.0 && moon.y > -0.01,
            streams: streams(&camera, key, if by_moon { 0.0 } else { 0.045 }),
            glows: 0.9,
        });
        Ok(())
    }

    /// Lay in `frame` what of the land, what stands on it and the sea `camera` sees, its eye
    /// `above` the ground and a pixel `pixel` wide a metre away, and what the light of `casts`
    /// does.
    fn laid(
        &self,
        (camera, above, pixel): (&Camera, f64, f64),
        casts: &[Cast; 2],
        frame: &mut Frame,
    ) -> Result<(), Refused> {
        let reached = |at, half| casts.iter().any(|cast| cast.reaches(at, half));
        frame.standing.clear();
        // The tower, which stands where it was made.
        let stands = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        fallible::try_push(&mut frame.standing, stands)?;
        let seen = |at: Vec3, half| camera.sees(at - Vec3::splat(half), at + Vec3::splat(half));
        let crags = &self.crags;
        crags.laid((camera.eye, Seen::ByEye), seen, &mut frame.rocks)?;
        for (cast, casting) in casts.iter().zip(&mut frame.casting) {
            let lit = |at, half| cast.sees(at, half);
            crags.laid((camera.eye, Seen::ByLight), lit, casting)?;
        }
        Rings::lay((camera, pixel), &self.bounds, &mut frame.rings)?;
        for list in frame.patches.iter_mut().flatten() {
            list.clear();
        }
        let patches = &mut frame.patches;
        let lay = |laid, (middle, half): (Vec3, f64), varied| {
            let close = reached(middle, half);
            let list = &mut patches[usize::from(varied)][usize::from(close)];
            Ok(fallible::try_push(list, laid)?)
        };
        self.bounds.seen((camera, above), 0, lay)?;
        frame.mirrored.clear();
        let mirrored = &mut frame.mirrored;
        let lay = |laid, _, _| Ok(fallible::try_push(mirrored, laid)?);
        self.bounds.seen((&camera.mirrored(), above), 2, lay)?;
        frame.turf.lay(&self.land, camera, reached)
    }
}

/// How far the picture's grain has moved by `seconds`: a shift of it each way, as the
/// programs add one to a place's share.
fn stirred(seconds: f64) -> f32 {
    let moved = seconds * 61.7;
    let [across, down, _] = GRAIN;
    single((moved - mathf::floor(moved)) * 64.0 * (across + down))
}

/// How far across and down the ice clouds have drifted by `seconds`, in metres: round a
/// circle, once in the time all else comes round in.
fn drifted(seconds: f64) -> [f32; 2] {
    /// How fast, in metres a second.
    const SPEED: f64 = 22.0;
    let (round, wide) = (TAU * seconds / LENGTH, SPEED * LENGTH / TAU);
    [mathf::sin(round), 1.0 - mathf::cos(round)].map(|part| single(wide * part))
}

/// The least light there is on anything by night, a white surface's brightness as it is
/// shown.
const DARK: [f64; 3] = [0.095, 0.118, 0.150];

/// One over a width and a height.
#[allow(
    clippy::cast_precision_loss,
    reason = "a picture's sides, which a single counts exactly"
)]
pub(crate) fn over((width, height): (u32, u32)) -> [f32; 2] {
    [1.0 / width as f32, 1.0 / height as f32]
}

/// The middle of the tower and how far from it any of it stands.
const TOWER_MIDDLE: Vec3 = Vec3::new(TOWER.0, TOWER_GROUND + 11.0, TOWER.1);
const TOWER_HALF: f64 = 14.5;

/// Half as wide as the moon is seen, in radians: twice what it is, as a painter has it.
const MOON_WIDE: f64 = 0.0105;

/// Where on the picture `camera` makes the light `toward` is seen, and how strong the
/// shafts it throws are, `strength` at the most.
fn streams(camera: &Camera, toward: Vec3, strength: f64) -> [f32; 3] {
    let ahead = toward.dot(camera.ahead);
    if ahead < 0.15 {
        return [0.0; 3];
    }
    let on = |edge: Vec3| 0.5 + 0.5 * toward.dot(edge) / (edge.dot(edge) * ahead);
    let (x, y) = (on(camera.across), on(camera.down));
    // They fade as it leaves the picture, and as it stands high enough to be small.
    let past = |at: f64| mathf::fmax((at - 0.5).abs() - 0.5, 0.0);
    let near = 1.0 - smoothstep(0.0, 0.45, past(x) + past(y));
    let low = 1.0 - smoothstep(0.20, 0.42, toward.y);
    [x, y, strength * near * low].map(single)
}

/// What a frame's passes are told.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Told {
    pub(crate) view: View,
    /// What the sea alone is told: how far the eye has come since the frame before, then the
    /// share of its slopes too short to be seen a metre off, and how much more each doubling
    /// of the distance hides.
    pub(crate) sea: [f32; 5],
    /// Where the finer square the light sees is, while anything throws a shadow in it.
    pub(crate) near: Option<[f32; 4]>,
    /// Whether the far coast is in sight, whether the lamp burns, and whether the moon is up.
    pub(crate) far: bool,
    pub(crate) night: bool,
    pub(crate) moon: bool,
    /// Where the sun is seen, and how strong its shafts are.
    pub(crate) streams: [f32; 3],
    /// How bright a thing is before it glows.
    pub(crate) glows: f32,
}

/// One frame of the scene, worked out for the device to draw.
#[derive(Debug, Default)]
pub struct Frame {
    pub(crate) surface: Surface,
    pub(crate) dome: Dome,
    /// The texels a side of the sea's images.
    pub(crate) sea_side: usize,
    /// The patches the land is drawn in, and those the sea mirrors it by; and the rings the
    /// sea is.
    pub(crate) patches: Patches,
    pub(crate) mirrored: Vec<Laid>,
    pub(crate) rings: mesh::Drawn,
    /// Where the tower stands, and the moon.
    pub(crate) standing: Vec<Lying>,
    /// The rocks in view, and those that throw a shadow into the finer of the squares the
    /// light sees and into the other.
    pub(crate) rocks: crag::Laid,
    pub(crate) casting: [crag::Laid; 2],
    /// The squares of turf drawn a blade at a time.
    pub(crate) turf: turf::Laid,
    /// What each colour of light is shown as, and what that was mixed of.
    pub(crate) grade: Vec<[u8; 4]>,
    pub(crate) mixed: Option<Mixed>,
    pub(crate) told: Option<Told>,
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
