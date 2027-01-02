//! The journey: where whoever watches is and looks, and where the sun and moon stand, at
//! every moment of one evening's coming round to the next.
//!
//! It begins and ends where the wallpaper was looked at from, and is a function of the
//! seconds gone by alone: a moment asked for twice is the same twice.

use core::f64::consts::PI;

use tairix_util::mathf::{self, clamp, fmax, real};
use tairix_util::space::Vec3;

use crate::sea;
use crate::sky::Light;

/// The seconds a journey takes, the sea coming round with it.
pub const LENGTH: f64 = sea::PERIOD;

/// How strong the moon is beside the sun, and its colour.
const MOONLIGHT: Vec3 = Vec3::new(0.0031, 0.0037, 0.0044);
/// The sun's colour above the air.
const SUNLIGHT: Vec3 = Vec3::new(1.0, 0.97, 0.93);

/// The seconds the lamp takes to come round, and how many beams it throws.
pub const LAMP_TURN: f64 = 12.0;
/// How many beams.
pub(crate) const BEAMS: u32 = 2;

/// What is held at each of a few moments of the journey, and passes from one to the next.
struct Track<const PARTS: usize, const KEYS: usize> {
    /// Seconds, and what is held then.
    keys: [(f64, [f64; PARTS]); KEYS],
    /// How much more of each part there is a journey later: a whole turn of what goes round.
    round: [f64; PARTS],
}

/// A turn of a light about the land, and its height with it.
const TURN: [f64; 2] = [0.0, 360.0];

impl<const PARTS: usize, const KEYS: usize> Track<PARTS, KEYS> {
    /// The key `at`, those before the first and past the last a journey away.
    fn key(&self, at: usize) -> (f64, [f64; PARTS]) {
        // One turn on, so the keys before the first are the last's.
        let (seconds, mut parts) = self.keys[at % KEYS];
        let turns = real(at / KEYS) - 1.0;
        for (part, round) in parts.iter_mut().zip(self.round) {
            *part += round * turns;
        }
        (seconds + LENGTH * turns, parts)
    }

    /// What is held at `seconds`: through every key, as fast past it as before.
    fn at(&self, seconds: f64) -> [f64; PARTS] {
        let later = self.keys.iter().take_while(|key| key.0 <= seconds).count();
        let at = KEYS + later - 1;
        let [before, from, to, after] = [at - 1, at, at + 1, at + 2].map(|at| self.key(at));
        let long = fmax(to.0 - from.0, 1e-6);
        let t = clamp((seconds - from.0) / long, 0.0, 1.0);
        let (t2, t3) = (t * t, t * t * t);
        core::array::from_fn(|part| {
            let steep = |one: &(f64, [f64; PARTS]), other: &(f64, [f64; PARTS])| {
                (other.1[part] - one.1[part]) / fmax(other.0 - one.0, 1e-6)
            };
            let (out, back) = (steep(&before, &to) * long, steep(&from, &after) * long);
            (2.0 * t3 - 3.0 * t2 + 1.0) * from.1[part]
                + (t3 - 2.0 * t2 + t) * out
                + (3.0 * t2 - 2.0 * t3) * to.1[part]
                + (t3 - t2) * back
        })
    }
}

/// Where the eye is, and the place it looks at.
const WAY: Track<6, 18> = Track {
    round: [0.0; 6],
    keys: [
        (0.0, [0.0, 60.0, 0.0, 0.0, 24.6, -400.0]),
        (6.0, [-14.0, 52.0, -40.0, 2.0, 22.0, -420.0]),
        (14.0, [-52.0, 12.0, -190.0, -10.0, 14.0, -440.0]),
        (21.0, [-84.0, 3.4, -330.0, -60.0, 8.0, -460.0]),
        (28.0, [-142.0, 3.2, -420.0, -60.0, 15.0, -470.0]),
        (34.0, [-108.0, 12.0, -516.0, 10.0, 26.0, -446.0]),
        (39.5, [-16.0, 35.0, -484.0, 74.0, 45.0, -404.0]),
        (43.5, [30.0, 38.6, -455.0, 80.0, 49.0, -401.0]),
        (47.0, [84.0, 43.0, -458.0, 81.0, 51.0, -400.0]),
        (50.5, [130.0, 45.0, -430.0, 80.0, 50.0, -402.0]),
        (54.0, [137.0, 45.0, -381.0, 72.0, 49.0, -410.0]),
        (58.5, [130.0, 50.0, -362.0, 60.0, 49.0, -414.0]),
        (64.0, [152.0, 60.0, -330.0, 40.0, 46.0, -430.0]),
        (73.0, [152.0, 24.0, -268.0, 84.0, 40.0, -390.0]),
        (82.0, [112.0, 5.0, -262.0, 84.0, 38.0, -396.0]),
        (92.0, [52.0, 22.0, -150.0, 70.0, 26.0, -380.0]),
        (102.0, [0.0, 60.0, 0.0, 0.0, 24.6, -400.0]),
        (112.0, [0.0, 60.0, 0.0, 0.0, 24.6, -400.0]),
    ],
};

/// How high the sun stands and which way it is, in degrees, from where the wallpaper looks
/// round to the right.
const SUN: Track<2, 17> = Track {
    round: TURN,
    keys: [
        (0.0, [21.0, -106.0]),
        (14.0, [15.0, -90.0]),
        (28.0, [9.0, -70.0]),
        (40.0, [5.0, -65.0]),
        (50.0, [2.2, -61.0]),
        (56.0, [0.4, -58.0]),
        (62.0, [-2.6, -55.0]),
        (70.0, [-7.5, -50.0]),
        (80.0, [-14.0, -40.0]),
        (92.0, [-20.0, 0.0]),
        (101.0, [-13.0, 50.0]),
        (106.0, [-3.0, 76.0]),
        (109.0, [9.0, 92.0]),
        (112.0, [30.0, 118.0]),
        (114.5, [46.0, 160.0]),
        (117.0, [42.0, 214.0]),
        (118.8, [30.0, 242.0]),
    ],
};

/// The same of the moon.
const MOON: Track<2, 9> = Track {
    round: TURN,
    keys: [
        (0.0, [-30.0, -230.0]),
        (30.0, [10.0, -200.0]),
        (56.0, [34.0, -160.0]),
        (70.0, [42.0, -130.0]),
        (84.0, [40.0, -98.0]),
        (95.0, [31.0, -64.0]),
        (102.0, [25.0, -46.0]),
        (112.0, [2.0, -34.0]),
        (118.0, [-20.0, -30.0]),
    ],
};

/// How much brighter than by day all is shown, in doublings.
const SHOWN: Track<1, 10> = Track {
    round: [0.0],
    keys: [
        (0.0, [1.75]),
        (30.0, [2.1]),
        (46.0, [2.9]),
        (57.0, [3.7]),
        (68.0, [5.3]),
        (80.0, [6.8]),
        (101.0, [7.1]),
        (106.0, [3.8]),
        (110.0, [1.7]),
        (115.0, [1.2]),
    ],
};

/// One moment of the journey.
#[derive(Copy, Clone, Debug)]
pub struct Moment {
    /// The seconds since it began.
    pub seconds: f64,
    /// Where the eye is.
    pub eye: Vec3,
    /// How far it has come since the frame before this one.
    pub come: Vec3,
    /// The way it looks.
    pub ahead: Vec3,
    /// The place it looks at, and how far off that is.
    pub about: Vec3,
    /// The same.
    pub off: f64,
    /// The sun, then the moon.
    pub lights: [Light; 2],
    /// How many times brighter than it is all is shown.
    pub shown: f64,
    /// How bright the lamp burns, from nought to one.
    pub lamp: f64,
    /// The way its first beam points, in radians from `x` towards `z`.
    pub beam: f64,
}

/// The way that stands `degrees[0]` high, `degrees[1]` round to the right of `-z`.
fn toward([high, round]: [f64; 2]) -> Vec3 {
    let (high, round) = (high * PI / 180.0, round * PI / 180.0);
    let level = mathf::cos(high);
    Vec3::new(
        level * mathf::sin(round),
        mathf::sin(high),
        -level * mathf::cos(round),
    )
}

/// `at` within the journey, however often it has come round.
pub(crate) fn around(at: f64) -> f64 {
    let into = at - LENGTH * mathf::floor(at / LENGTH);
    if into < LENGTH {
        into
    } else {
        0.0
    }
}

/// Where the eye is `into` the journey, and the place it looks at.
fn looks(into: f64) -> (Vec3, Vec3) {
    let [x, y, z, at_x, at_y, at_z] = WAY.at(into);
    (Vec3::new(x, y, z), Vec3::new(at_x, at_y, at_z))
}

impl Moment {
    /// The journey as it is after `seconds`, however often it has come round, with no frame
    /// before it.
    #[must_use]
    pub fn at(seconds: f64) -> Self {
        let into = around(seconds);
        let (eye, about) = looks(into);
        let sun = toward(SUN.at(into));
        let [shown] = SHOWN.at(into);
        // It is lit as the sun goes and put out as it comes.
        let lamp = 1.0 - mathf::smoothstep(clamp((sun.y + 0.045) / 0.075, 0.0, 1.0));
        Self {
            seconds: into,
            eye,
            come: Vec3::splat(0.0),
            ahead: (about - eye).normalized(),
            about,
            off: (about - eye).length(),
            lights: [
                Light {
                    toward: sun,
                    strength: SUNLIGHT,
                },
                Light {
                    toward: toward(MOON.at(into)),
                    strength: MOONLIGHT,
                },
            ],
            shown: mathf::exp2(shown),
            lamp,
            beam: 2.0 * PI * into / LAMP_TURN,
        }
    }

    /// The same moment, the frame before it having shown `seconds` earlier.
    #[must_use]
    pub fn since(self, seconds: f64) -> Self {
        let (before, _) = looks(around(self.seconds - seconds));
        Self {
            come: self.eye - before,
            ..self
        }
    }

    /// The same moment as it is seen looking so far `round` to the right and `up` from the way
    /// ahead, in radians.
    #[must_use]
    pub fn aside(self, (round, up): (f64, f64)) -> Self {
        /// As near as one may look to straight up or down.
        const STEEPEST: f64 = 0.49 * PI;
        let ahead = self.ahead;
        let high = clamp(mathf::asin(ahead.y) + up, -STEEPEST, STEEPEST);
        let level = mathf::hypot(ahead.x, ahead.z);
        if (round, up) == (0.0, 0.0) || level < 1e-6 {
            return self;
        }
        let (sine, cosine) = (mathf::sin(round), mathf::cos(round));
        let wide = mathf::cos(high) / level;
        let ahead = Vec3::new(
            wide * (ahead.x * cosine - ahead.z * sine),
            mathf::sin(high),
            wide * (ahead.x * sine + ahead.z * cosine),
        );
        Self {
            ahead,
            about: self.eye + ahead * self.off,
            ..self
        }
    }
}

#[cfg(test)]
#[path = "journey_tests.rs"]
mod tests;
