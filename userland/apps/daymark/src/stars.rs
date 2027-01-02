//! The stars: the brightest where they truly are, and the rest strewn as they are, a few
//! bright and many faint, thickest along the Milky Way.

use alloc::vec::Vec;
use core::f64::consts::TAU;

use tairix_mix::{mix32, next_key, unit};
use tairix_util::fallible;
use tairix_util::mathf::{cos, fmin, power, real, sin, single, sqrt};
use tairix_util::space::{Frame, Vec3};

use crate::Refused;

/// A star: the way to it and how bright it is, its colour, and how it twinkles.
pub(crate) type Star = [f32; 8];

/// How many are strewn over all of the sky, and how many more along the Milky Way.
const STREWN: usize = 2_400;
const MILKY: usize = 2_600;

/// The brightest: how far round the sky each is from the spring point, in hours, how far it
/// is from the equator, in degrees, how bright, in magnitudes, and how red.
const BRIGHTEST: [(f64, f64, f64, f64); 40] = [
    (6.752, -16.72, -1.46, 0.00),
    (14.261, 19.18, -0.05, 1.23),
    (18.616, 38.78, 0.03, 0.00),
    (5.278, 46.00, 0.08, 0.80),
    (5.242, -8.20, 0.13, -0.03),
    (7.655, 5.22, 0.34, 0.42),
    (5.919, 7.41, 0.50, 1.85),
    (19.846, 8.87, 0.76, 0.22),
    (4.599, 16.51, 0.86, 1.54),
    (13.420, -11.16, 0.97, -0.23),
    (16.490, -26.43, 1.06, 1.83),
    (7.755, 28.03, 1.14, 1.00),
    (20.690, 45.28, 1.25, 0.09),
    (10.139, 11.97, 1.40, -0.11),
    (7.577, 31.89, 1.58, 0.03),
    (5.418, 6.35, 1.64, -0.22),
    (5.438, 28.61, 1.65, -0.13),
    (5.603, -1.20, 1.69, -0.18),
    (5.679, -1.94, 1.77, -0.21),
    // The Plough.
    (11.062, 61.75, 1.79, 1.07),
    (11.031, 56.38, 2.37, -0.02),
    (11.897, 53.69, 2.44, 0.00),
    (12.257, 57.03, 3.31, 0.08),
    (12.900, 55.96, 1.77, -0.02),
    (13.399, 54.93, 2.27, 0.02),
    (13.792, 49.31, 1.86, -0.10),
    // The Pole Star, and Cassiopeia's five.
    (2.530, 89.26, 1.98, 0.60),
    (0.153, 59.15, 2.27, 0.34),
    (0.675, 56.54, 2.23, 1.17),
    (0.945, 60.72, 2.47, -0.15),
    (1.430, 60.24, 2.68, 0.13),
    (1.907, 63.67, 3.38, -0.15),
    // The Swan's cross and the Square of Pegasus.
    (20.371, 40.26, 2.20, 0.68),
    (19.512, 27.96, 3.18, 1.13),
    (19.749, 45.13, 2.87, -0.03),
    (20.770, 33.97, 2.46, 1.03),
    (23.079, 15.21, 2.49, -0.04),
    (23.063, 28.08, 2.42, 1.67),
    (0.220, 15.18, 2.83, -0.23),
    (0.140, 29.09, 2.06, -0.11),
];

/// How far round the sky has come when the night is deepest, in hours.
const HOUR: f64 = 20.2;

/// The colour of a star so red: hot and blue to cool and orange.
fn colour(red: f64) -> Vec3 {
    let hot = Vec3::new(0.68, 0.80, 1.0);
    let even = Vec3::new(1.0, 0.98, 0.94);
    let cool = Vec3::new(1.0, 0.70, 0.44);
    if red < 0.5 {
        hot.lerp(even, (red + 0.3) / 0.8)
    } else {
        even.lerp(cool, fmin((red - 0.5) / 1.2, 1.0))
    }
}

/// The way to the pole the stars turn about: as high as the place is far north, over the
/// middle of the view.
pub(crate) const POLE: [f64; 3] = [0.0, 0.82, -0.572_363_5];

/// The way to a place `round` hours round the sky and `up` degrees from its equator, as it
/// stands over where the wallpaper looks.
fn way(round: f64, up: f64) -> Vec3 {
    let pole = Vec3::new(POLE[0], POLE[1], POLE[2]);
    let level = Vec3::new(1.0, 0.0, 0.0);
    let frame = Frame {
        x: level,
        y: pole,
        z: level.cross(pole),
    };
    let angle = TAU * (round - HOUR) / 24.0;
    let up = up * TAU / 360.0;
    frame.to_world(Vec3::new(
        cos(up) * sin(angle),
        sin(up),
        -cos(up) * cos(angle),
    ))
}

/// Every star.
///
/// # Errors
///
/// [`Refused::Memory`] where there is no room for them.
pub(crate) fn all() -> Result<Vec<Star>, Refused> {
    let mut stars = Vec::new();
    if !fallible::reserve(&mut stars, BRIGHTEST.len() + STREWN + MILKY) {
        return Err(Refused::Memory);
    }
    let mut key = mix32(0x57a2);
    let mut lay = |dir: Vec3, bright: f64, colour: Vec3, twinkle: f64| {
        stars.push(
            [
                dir.x, dir.y, dir.z, bright, colour.x, colour.y, colour.z, twinkle,
            ]
            .map(single),
        );
    };
    for (at, &(round, up, magnitude, red)) in BRIGHTEST.iter().enumerate() {
        let bright = 2.6 * power(2.512, -magnitude);
        lay(
            way(round, up),
            fmin(bright, 7.0),
            colour(red),
            real(at) / 40.0,
        );
    }
    // The Milky Way's own pole, and it along its plane.
    let milky = Frame::around(way(12.857, 27.13));
    for star in 0..STREWN + MILKY {
        key = next_key(key);
        let draw = |salt: u32| unit(mix32(key ^ salt));
        let round = TAU * draw(1);
        let along = star >= STREWN;
        let high = if along {
            // Gathered about the plane, as a sum of draws gathers about its middle.
            0.30 * (draw(2) + draw(3) + draw(4) - 1.5)
        } else {
            2.0 * draw(2) - 1.0
        };
        let level = sqrt(1.0 - high * high);
        let place = Vec3::new(level * cos(round), level * sin(round), high);
        let dir = if along { milky.to_world(place) } else { place };
        let most = if along { 0.30 } else { 0.95 };
        let bright = fmin(0.085 * power(1.0 - draw(5), -0.78), most);
        lay(dir, bright, colour(1.7 * draw(6) - 0.3), draw(7));
    }
    Ok(stars)
}

#[cfg(test)]
#[path = "stars_tests.rs"]
mod tests;
