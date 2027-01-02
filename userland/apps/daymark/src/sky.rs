//! The sky: sunlight and moonlight scattered by the air, worked out once for every height
//! of the light and read back for each frame.
//!
//! The light one scattering turns toward the eye is summed along each line of sight, and
//! what later scatterings add is taken as Hillaire does ("A Scalable and Production Ready
//! Sky and Atmosphere Rendering Technique", 2020): even in every direction, and every order
//! of it at once. Distances are kilometres, and a light's strength above the air is that
//! which leaves a white surface it falls square upon one bright.

use alloc::vec::Vec;
use core::f64::consts::PI;

use tairix_parallel::{fold_bands, for_each_band, JobRunner};
use tairix_util::mathf::{self, clamp, exp, fmax, fmin, half_within, real, single, sqrt};
use tairix_util::space::Vec3;
use tairix_util::{earth, fallible};

use crate::Refused;

/// The ground's height and the top of the air's, from the Earth's middle.
const GROUND: f64 = earth::RADIUS;
const TOP: f64 = 6440.0;

/// What the sea's haze scatters and takes, the height it thins over, and how far forward it
/// throws light.
const HAZE: Vec3 = Vec3::new(7.4e-3, 8.0e-3, 8.8e-3);
const HAZE_KEPT: f64 = 0.92;
const HAZE_HEIGHT: f64 = 1.1;
const FORWARD: f64 = 0.78;

/// How high the eye is, and how high the ice clouds drift.
const EYE: f64 = 0.05;
const CLOUDS: f64 = ICE.high / 1000.0;

/// What of the light on it the sea and land throw back up.
const BOUNCED: Vec3 = Vec3::new(0.055, 0.085, 0.075);

/// The tables' sizes: how much light comes through, by height and by how high the light
/// stands; what later scatterings add, by the same; and the sky, by how high the light
/// stands, how high the eye looks and how far round from the light.
const THROUGH: (usize, usize) = (32, 96);
const LATER: (usize, usize) = (12, 24);
const SKY: (usize, usize, usize) = (56, 40, 17);

/// What a camera makes of the sky's colour: a little bluer than it is, as the wallpaper has
/// it.
const TINT: Vec3 = Vec3::new(0.84, 0.95, 1.10);

/// The last of the sky's table's places round from a light.
#[allow(clippy::cast_precision_loss, reason = "one of the table's few turns")]
const LAST_TURN: f32 = (SKY.2 - 1) as f32;

/// The texels a side of the picture of the sky a frame is given.
pub const DOME: usize = 96;

/// Where the picture of the ice clouds lies over the land, in metres.
#[derive(Copy, Clone, Debug)]
pub struct CloudPlane {
    /// How high it is, and how much nearer than over flat ground what is at the horizon is, as
    /// a share of that.
    pub high: f64,
    /// The same.
    pub round: f64,
    /// How far off it starts, and how much it covers across and away.
    pub from: f64,
    /// The same.
    pub covers: (f64, f64),
}

/// The scene's.
pub const ICE: CloudPlane = CloudPlane {
    high: 7_000.0,
    round: 0.035,
    from: 26_000.0,
    covers: (88_000.0, 44_000.0),
};

/// The air at a height: what its molecules and its haze scatter, and all it takes.
struct Air {
    molecules: Vec3,
    haze: Vec3,
    taken: Vec3,
}

fn air(height: f64) -> Air {
    let height = fmax(height, 0.0);
    let molecules = earth::RAYLEIGH * exp(-height / earth::RAYLEIGH_HEIGHT);
    let thinned = exp(-height / HAZE_HEIGHT);
    Air {
        molecules,
        haze: HAZE * (thinned * HAZE_KEPT),
        taken: molecules + HAZE * thinned + earth::OZONE * earth::ozone(height),
    }
}

/// How far a ray from `height` that rises at `sine` goes before it leaves the air, and
/// whether the ground stops it.
fn reach(height: f64, sine: f64) -> (f64, bool) {
    let from = GROUND + height;
    let level = from * from * (sine * sine - 1.0);
    let ground = level + GROUND * GROUND;
    if sine < 0.0 && ground > 0.0 {
        return (fmax(-from * sine - sqrt(ground), 0.0), true);
    }
    (-from * sine + sqrt(fmax(level + TOP * TOP, 0.0)), false)
}

/// The height `along` a ray from `height` that rises at `sine`.
fn height_along(height: f64, sine: f64, along: f64) -> f64 {
    let from = GROUND + height;
    sqrt(from * from + along * along + 2.0 * from * along * sine) - GROUND
}

/// A signed square: most of its steps near nought.
fn steepened(x: f64) -> f64 {
    x * x.abs()
}

/// What [`steepened`] took to make `x`.
fn eased(x: f64) -> f64 {
    if x < 0.0 {
        -sqrt(-x)
    } else {
        sqrt(x)
    }
}

/// The place of `at`, from nought to one, among `count`, and how far on to the next.
fn place(at: f64, count: usize) -> (usize, f64) {
    let along = clamp(at, 0.0, 1.0) * real(count - 1);
    let whole =
        mathf::round_i32(fmin(mathf::floor(along), real(count - 2))).unsigned_abs() as usize;
    (whole, along - real(whole))
}

/// A table of light over two measures of the unit interval.
#[derive(Debug)]
struct Table {
    columns: usize,
    rows: usize,
    held: Vec<Vec3>,
}

impl Table {
    fn new(
        (rows, columns): (usize, usize),
        runner: &dyn JobRunner,
        cell: &(dyn Fn(f64, f64) -> Vec3 + Sync),
    ) -> Result<Self, Refused> {
        let mut held = fallible::filled(rows * columns, Vec3::splat(0.0)).ok_or(Refused::Memory)?;
        for_each_band(runner, &mut held, (0, columns), &|row, held| {
            for (column, held) in held.iter_mut().enumerate() {
                *held = cell(
                    mathf::share(row, rows - 1),
                    mathf::share(column, columns - 1),
                );
            }
        });
        Ok(Self {
            columns,
            rows,
            held,
        })
    }

    fn at(&self, down: f64, across: f64) -> Vec3 {
        let ((row, fy), (column, fx)) = (place(down, self.rows), place(across, self.columns));
        let at = |row: usize, column: usize| self.held[row * self.columns + column];
        let near = at(row, column).lerp(at(row, column + 1), fx);
        let far = at(row + 1, column).lerp(at(row + 1, column + 1), fx);
        near.lerp(far, fy)
    }
}

/// How much of a light's reaches a height, by the height and the sine it stands at.
#[derive(Debug)]
struct Through(Table);

/// The sine of the least a light in the table stands at: well past where the ground hides it
/// from the highest air.
const LOWEST: f64 = -0.2;

impl Through {
    fn new(runner: &dyn JobRunner) -> Result<Self, Refused> {
        const STEPS: usize = 40;
        Table::new(THROUGH, runner, &|down, across| {
            let height = down * down * (TOP - GROUND);
            let sine = steepened(eased(LOWEST) + across * (1.0 - eased(LOWEST)));
            let (far, stopped) = reach(height, sine);
            if stopped {
                return Vec3::splat(0.0);
            }
            let mut depth = Vec3::splat(0.0);
            for step in 0..STEPS {
                let along = far * (real(step) + 0.5) / real(STEPS);
                depth += air(height_along(height, sine, along)).taken;
            }
            (depth * (-far / real(STEPS))).exp()
        })
        .map(Self)
    }

    fn at(&self, height: f64, sine: f64) -> Vec3 {
        let across = (eased(fmax(sine, LOWEST)) - eased(LOWEST)) / (1.0 - eased(LOWEST));
        self.0.at(sqrt(fmax(height, 0.0) / (TOP - GROUND)), across)
    }
}

/// How molecules spread what they scatter, `cosine` from the way it went.
fn molecular(cosine: f64) -> f64 {
    3.0 / (16.0 * PI) * (1.0 + cosine * cosine)
}

/// How haze does: Cornette and Shanks's.
fn hazy(cosine: f32) -> f32 {
    const AHEAD: f64 = FORWARD * FORWARD;
    const SCALE: f32 = single(3.0 / (8.0 * PI) * (1.0 - AHEAD) / (2.0 + AHEAD));
    let by = single(1.0 + AHEAD) - single(2.0 * FORWARD) * cosine;
    SCALE * (1.0 + cosine * cosine) / (by * single(sqrt(f64::from(by))))
}

/// The light scattered along one ray: what molecules turn to the eye, and later scatterings
/// with it; and then the haze's, before how it spreads it.
type Along = [[f32; 3]; 2];

fn singles(of: Vec3) -> [f32; 3] {
    [of.x, of.y, of.z].map(single)
}

/// What the scattering tables are read by: along a ray from `height` that rises at `sine`,
/// `cosine` the cosine between it and the light, which stands at `light`.
fn along(
    (through, later): (&Through, Option<&Table>),
    (height, sine): (f64, f64),
    (light, cosine): (f64, f64),
    steps: usize,
) -> (Vec3, Vec3, Vec3) {
    let (far, stopped) = reach(height, sine);
    let mut kept = Vec3::splat(1.0);
    let (mut smooth, mut haze, mut turned) = (Vec3::splat(0.0), Vec3::splat(0.0), Vec3::splat(0.0));
    let mut before = 0.0;
    for step in 0..steps {
        // The nearest air is the thickest, so the steps lengthen.
        let share = mathf::share(step + 1, steps);
        let to = far * share * share;
        let (long, middle) = (to - before, f64::midpoint(to, before));
        before = to;
        let from = GROUND + height;
        let high = height_along(height, sine, middle);
        let stands = (from * light + middle * cosine) / (GROUND + high);
        let air = air(high);
        let over = (air.taken * -long).exp();
        let share = Vec3::new(
            (1.0 - over.x) / fmax(air.taken.x, 1e-9),
            (1.0 - over.y) / fmax(air.taken.y, 1e-9),
            (1.0 - over.z) / fmax(air.taken.z, 1e-9),
        );
        let here = kept * share;
        let lit = through.at(high, stands);
        let scattered = air.molecules + air.haze;
        smooth += here * lit * air.molecules * molecular(cosine);
        haze += here * lit * air.haze;
        if let Some(later) = later {
            smooth += here * scattered * later_at(later, high, stands);
        }
        turned += here * scattered;
        kept = kept * over;
    }
    if stopped {
        // What the ground throws back, the light on it spread evenly.
        let lit = through.at(0.0, light) * fmax(light, 0.0);
        smooth += kept * lit * BOUNCED * (1.0 / PI);
    }
    (smooth, haze, turned)
}

fn later_at(table: &Table, height: f64, sine: f64) -> Vec3 {
    let across = (eased(fmax(sine, LOWEST)) - eased(LOWEST)) / (1.0 - eased(LOWEST));
    table.at(sqrt(fmax(height, 0.0) / (TOP - GROUND)), across)
}

/// What every scattering after the first adds at a height, for each share scattered there.
fn later(through: &Through, runner: &dyn JobRunner) -> Result<Table, Refused> {
    const AROUND: usize = 6;
    const UP: usize = 6;
    Table::new(LATER, runner, &|down, across| {
        let height = fmax(down * down * (TOP - GROUND), 0.01);
        let light = steepened(eased(LOWEST) + across * (1.0 - eased(LOWEST)));
        let level = sqrt(fmax(1.0 - light * light, 0.0));
        let (mut second, mut passed) = (Vec3::splat(0.0), Vec3::splat(0.0));
        for up in 0..UP {
            let sine = -1.0 + 2.0 * (real(up) + 0.5) / real(UP);
            let flat = sqrt(1.0 - sine * sine);
            for around in 0..AROUND {
                let angle = PI * (real(around) + 0.5) / real(AROUND);
                let cosine = sine * light + flat * level * mathf::cos(angle);
                let ray = along((through, None), (height, sine), (light, cosine), 12);
                second += ray.0 + ray.1 * f64::from(hazy(single(cosine)));
                passed += ray.2;
            }
        }
        let even = 1.0 / real(UP * AROUND);
        // Each order is the last's share again: a series, summed.
        let share = passed * even;
        let whole = |second: f64, share: f64| second * even / fmax(1.0 - fmin(share, 0.95), 0.05);
        Vec3::new(
            whole(second.x, share.x),
            whole(second.y, share.y),
            whole(second.z, share.z),
        )
    })
}

/// A light above the air.
#[derive(Copy, Clone, Debug)]
pub struct Light {
    /// The way to it.
    pub toward: Vec3,
    /// How strong it is.
    pub strength: Vec3,
}

/// The sky's light for one frame.
#[derive(Debug, Default)]
pub struct Dome {
    /// Its picture, [`DOME`] texels a side, the zenith in the middle and the horizon round
    /// the rim: a place `1 - √y` of the way out looks up at the sine `y`.
    pub texels: Vec<[[u8; 2]; 4]>,
    /// The light on a surface facing any way, for each part of its facing: evenly, then by
    /// how far it faces along `x`, `y` and `z`.
    pub around: [[f32; 3]; 4],
    /// Each light's table, as high as it stands.
    slices: [Vec<Along>; 2],
}

/// The sky, tabulated for every height of a light.
#[derive(Debug)]
pub struct Sky {
    through: Through,
    held: Vec<Along>,
    /// The way each texel of the dome looks.
    looks: Vec<Look>,
}

/// The sines a light stands at in the table run from its lowest, below the horizon, to the
/// zenith.
const DUSK: f64 = -0.32;

impl Sky {
    /// The sky's tables.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for them.
    pub fn new(runner: &dyn JobRunner) -> Result<Self, Refused> {
        let through = Through::new(runner)?;
        let later = later(&through, runner)?;
        let (lights, ups, turns) = SKY;
        let mut held =
            fallible::filled(lights * ups * turns, Along::default()).ok_or(Refused::Memory)?;
        for_each_band(runner, &mut held, (0, ups * turns), &|light, held| {
            let share = mathf::share(light, lights - 1);
            let light = steepened(eased(DUSK) + share * (1.0 - eased(DUSK)));
            let level = sqrt(fmax(1.0 - light * light, 0.0));
            for (at, held) in held.iter_mut().enumerate() {
                let up = mathf::share(at / turns, ups - 1);
                let half = mathf::share(at % turns, turns - 1);
                let sine = fmax(up * up, 1e-4);
                let flat = sqrt(1.0 - sine * sine);
                let cosine = sine * light + flat * level * (1.0 - 2.0 * half * half);
                let ray = along((&through, Some(&later)), (EYE, sine), (light, cosine), 28);
                *held = [singles(ray.0), singles(ray.1)];
            }
        });
        let mut looks = Vec::new();
        if !fallible::reserve(&mut looks, DOME * DOME) {
            return Err(Refused::Memory);
        }
        looks.extend((0..DOME * DOME).map(|at| Look::of((at % DOME, at / DOME))));
        Ok(Self {
            through,
            held,
            looks,
        })
    }

    /// What of `light` reaches the sea, and the ice clouds.
    #[must_use]
    pub fn reaching(&self, light: &Light) -> [Vec3; 2] {
        let sine = light.toward.y;
        // Its disc sinks into the sea a little at a time.
        let shown = mathf::smoothstep(clamp((sine + 0.006) / 0.012, 0.0, 1.0));
        // From up there the horizon lies lower.
        let dip = sqrt(1.0 - (GROUND / (GROUND + CLOUDS)) * (GROUND / (GROUND + CLOUDS)));
        let high = mathf::smoothstep(clamp((sine + dip + 0.012) / 0.03, 0.0, 1.0));
        [
            self.through.at(EYE, fmax(sine, 0.0)) * light.strength * shown,
            self.through.at(CLOUDS, sine) * light.strength * high,
        ]
    }

    /// The table's two measures of `light`'s sky, between the two heights it was worked
    /// out for on either side.
    fn standing(&self, light: &Light, slice: &mut [Along]) {
        let (lights, ups, turns) = SKY;
        let sine = fmax(light.toward.y, DUSK);
        let (at, on) = place((eased(sine) - eased(DUSK)) / (1.0 - eased(DUSK)), lights);
        let on = single(on);
        let (low, high) = (
            &self.held[at * ups * turns..],
            &self.held[(at + 1) * ups * turns..],
        );
        let strength = singles(light.strength * PI);
        for ((slice, low), high) in slice.iter_mut().zip(low).zip(high) {
            for ((slice, low), high) in slice.iter_mut().zip(low).zip(high) {
                *slice = core::array::from_fn(|part| {
                    (low[part] + (high[part] - low[part]) * on) * strength[part]
                });
            }
        }
    }

    /// Lay the sky `lights` make, and `glow` everywhere besides, into `dome`.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub fn lay(
        &self,
        lights: &[Light; 2],
        glow: Vec3,
        dome: &mut Dome,
        runner: &dyn JobRunner,
    ) -> Result<(), Refused> {
        let (_, ups, turns) = SKY;
        for (slice, light) in dome.slices.iter_mut().zip(lights) {
            if slice.len() != ups * turns {
                *slice = fallible::filled(ups * turns, Along::default()).ok_or(Refused::Memory)?;
            }
            self.standing(light, slice);
        }
        let brightest = dome.slices.each_ref().map(|slice| {
            let parts = slice.as_flattened().as_flattened().iter();
            parts.fold(0.0f32, |most, &part| most.max(part))
        });
        let shown = |which: usize| brightest[which] >= brightest[1 - which] * UNSEEN;
        let standing = [0, 1].map(|which| {
            let slice = &dome.slices[which];
            shown(which).then(|| Standing::new(&lights[which], slice))
        });
        if dome.texels.len() != DOME * DOME {
            dome.texels = fallible::filled(DOME * DOME, [[0; 2]; 4]).ok_or(Refused::Memory)?;
        }
        let (glow, tint) = (singles(glow), singles(TINT));
        let sums = fold_bands(
            runner,
            &mut dome.texels,
            (0, DOME),
            [Vec3::splat(0.0); 5],
            &|row, texels| {
                let mut sums = [[0.0f32; 3]; 5];
                for (texel, look) in texels.iter_mut().zip(&self.looks[row * DOME..]) {
                    let mut colour = glow;
                    for light in standing.iter().flatten() {
                        for (colour, seen) in colour.iter_mut().zip(light.seen(look)) {
                            *colour += seen;
                        }
                    }
                    let [red, green, blue] = core::array::from_fn(|part| colour[part] * tint[part]);
                    *texel = [red, green, blue, 1.0].map(|part| half_within(part).to_le_bytes());
                    let [x, y, z] = look.dir;
                    for (sum, by) in sums.iter_mut().zip([1.0, x, y, z]) {
                        let wide = look.wide * by;
                        *sum = [
                            sum[0] + red * wide,
                            sum[1] + green * wide,
                            sum[2] + blue * wide,
                        ];
                    }
                    sums[4] = sums[4].map(|sum| sum + look.wide);
                }
                sums.map(|[x, y, z]| Vec3::new(f64::from(x), f64::from(y), f64::from(z)))
            },
            &|one, other| core::array::from_fn(|at| one[at] + other[at]),
        );
        // The sums are over half of all directions; the other half is what lies below.
        let half = 0.5 / fmax(sums[4].x, 1e-9);
        let [even, x, y, z, _] = sums.map(|sum| sum * half);
        let lit = lights.iter().fold(Vec3::splat(0.0), |lit, light| {
            lit + self.reaching(light)[0] * fmax(light.toward.y, 0.0)
        });
        let below = (even + y * 2.0 + lit) * BOUNCED * 0.5;
        dome.around = [
            singles(even + below),
            singles(x * 2.0),
            singles((y - below * 0.5) * 2.0),
            singles(z * 2.0),
        ];
        Ok(())
    }
}

/// The way a texel of the dome looks, and how wide a share of the sky it is.
#[derive(Copy, Clone, Debug)]
struct Look {
    dir: [f32; 3],
    /// The unit vector the way it looks, level.
    round: [f32; 2],
    /// Which row of a light's table how far up it is comes after, and how far on from it.
    row: usize,
    on: f32,
    wide: f32,
}

impl Look {
    fn of((column, row): (usize, usize)) -> Self {
        let from = |at: usize| (2.0 * (real(at) + 0.5) / real(DOME) - 1.0) * RIM;
        let (x, z) = (from(column), from(row));
        let out = fmax(mathf::hypot(x, z), 1e-6);
        // How far up, eased as the table's is.
        let up = clamp(1.0 - out, 0.0, 1.0);
        let round = (x / out, z / out);
        let sine = up * up;
        let level = sqrt(1.0 - sine * sine);
        let (row, on) = place(up, SKY.1);
        Self {
            dir: singles(Vec3::new(round.0 * level, sine, round.1 * level)),
            round: [single(round.0), single(round.1)],
            row,
            on: single(on),
            wide: single(if out < 1.0 { 2.0 * up / out } else { 0.0 }),
        }
    }
}

/// How far out the picture's edge is, the horizon at one: past it by a texel and a half, so
/// what is read at the horizon is all sky.
pub const RIM: f64 = 1.03125;

const _: () = assert!(
    3 * 1000 == 3125 * DOME / 100,
    "three texels of the picture's width"
);

/// The share of a brighter light's sky under which another's is not seen beside it.
const UNSEEN: f32 = 0.005;

/// A light as the sky it makes is seen: its table, and the way to it and that way level.
struct Standing<'a> {
    slice: &'a [Along],
    toward: [f32; 3],
    level: [f32; 2],
}

impl<'a> Standing<'a> {
    fn new(light: &Light, slice: &'a [Along]) -> Self {
        let toward = light.toward;
        let over = 1.0 / sqrt(fmax(1.0 - toward.y * toward.y, 1e-9));
        Self {
            slice,
            toward: singles(toward),
            level: [toward.x, toward.z].map(|part| single(part * over)),
        }
    }

    /// What `look` sees of its sky.
    #[inline]
    fn seen(&self, look: &Look) -> [f32; 3] {
        let (_, _, turns) = SKY;
        let cosine = look.round[0] * self.level[0] + look.round[1] * self.level[1];
        let half = single(sqrt(f64::from((0.5 - 0.5 * cosine).clamp(0.0, 1.0))));
        let along = half * LAST_TURN;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "from nought to the table's few turns, rounded down"
        )]
        let turn = (along as usize).min(turns - 2);
        #[allow(clippy::cast_precision_loss, reason = "one of the table's few turns")]
        let across = along - turn as f32;
        let near = look.row * turns + turn;
        let four = [near, near + 1, near + turns, near + turns + 1].map(|at| &self.slice[at]);
        let [under, over] = [1.0 - look.on, look.on];
        let by = [
            under * (1.0 - across),
            under * across,
            over * (1.0 - across),
            over * across,
        ];
        let between = |which: usize| -> [f32; 3] {
            core::array::from_fn(|part| {
                let parts = four.iter().zip(by);
                parts.map(|(held, by)| held[which][part] * by).sum()
            })
        };
        let [x, y, z] = look.dir;
        let [to_x, to_y, to_z] = self.toward;
        let phase = hazy(x * to_x + y * to_y + z * to_z);
        let (smooth, haze) = (between(0), between(1));
        core::array::from_fn(|part| smooth[part] + phase * haze[part])
    }
}

#[cfg(test)]
#[path = "sky_tests.rs"]
mod tests;
