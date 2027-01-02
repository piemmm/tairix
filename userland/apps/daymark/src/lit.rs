//! When the sun and the moon reach each place on the land: worked out once, the journey
//! always being the same, so a hill's shadow costs a frame one look.
//!
//! For each of the places a light comes to stand at, the shadow is carried away from it a
//! row of the land at a time: the height it reaches over a row is that over the row before,
//! or the land's there, less what the light drops between them.

use alloc::vec::Vec;

use tairix_parallel::{for_each_drawn, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{self, clamp, fmax, real, single, smoothstep, unsigned_byte};
use tairix_util::space::Vec3;

use crate::journey::{Moment, LENGTH};
use crate::land::Land;
use crate::Refused;

/// The seconds the evening's sun is followed through, the morning's, and the moon.
const EVENING: (f64, f64) = (0.0, 57.5);
const MORNING: (f64, f64) = (107.2, LENGTH);
const NIGHT: (f64, f64) = (64.0, 104.0);

/// The places each is followed to.
const STEPS: [usize; 3] = [48, 28, 16];

/// How sharply a shadow comes and goes, in shares of its light's time.
const SHARP: f64 = 30.0;

/// How far under a shadow's edge a place is wholly in it, in metres.
const EDGE: f64 = 0.9;

/// How far over the ground a place is taken to be, so its own roughness does not shade it.
const RAISED: f32 = 0.75;

/// When the lights reach the land.
#[derive(Debug)]
pub(crate) struct Lit {
    pub(crate) side: usize,
    /// For each place: the share of the evening gone as the sun leaves it, the share of the
    /// morning as it comes, how much of the night the moon is on it, and nothing.
    pub(crate) texels: Vec<[u8; 4]>,
}

impl Lit {
    /// When they reach `land`, kept at `side` places a side.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub(crate) fn new(land: &Land, side: usize, runner: &dyn JobRunner) -> Result<Self, Refused> {
        let cell = crate::land::SIDE / real(side);
        let mut heights = Vec::new();
        if !fallible::reserve(&mut heights, side * side) {
            return Err(Refused::Memory);
        }
        for row in 0..side {
            let z = crate::land::CORNER.1 + cell * (real(row) + 0.5);
            heights.extend((0..side).map(|column| {
                let x = crate::land::CORNER.0 + cell * (real(column) + 0.5);
                tairix_util::mathf::single(fmax(land.height((x, z)), 0.0))
            }));
        }
        let mut texels = fallible::filled(side * side, [0; 4]).ok_or(Refused::Memory)?;
        let spans = [EVENING, MORNING, NIGHT];
        for (part, (span, steps)) in spans.into_iter().zip(STEPS).enumerate() {
            let shares = shone(&heights, (side, cell), (part, span, steps), runner)?;
            for (texel, share) in texels.iter_mut().zip(shares) {
                // The morning's is when it comes, so what it is not there for.
                texel[part] = if part == 1 { u8::MAX - share } else { share };
            }
        }
        Ok(Self { side, texels })
    }

    /// What a place's texel is weighed by at `seconds`, each of its first three parts and
    /// then what is added, for how much of the light reaches it.
    pub(crate) fn weighed(seconds: f64, by_moon: bool) -> [f64; 4] {
        if by_moon {
            return [0.0, 0.0, 1.0, 0.0];
        }
        let gone = |(from, to): (f64, f64)| clamp((seconds - from) / (to - from), 0.0, 1.0);
        let evening = [SHARP, 0.0, 0.0, 0.5 - SHARP * gone(EVENING)];
        if seconds < 0.5 * LENGTH {
            return evening;
        }
        let morning = [0.0, -SHARP, 0.0, 0.5 + SHARP * gone(MORNING)];
        // By the journey's end it is the first evening's again.
        let end = [SHARP, 0.0, 0.0, 0.5];
        let turned = smoothstep(clamp((seconds - LENGTH + 3.0) / 3.0, 0.0, 1.0));
        core::array::from_fn(|at| morning[at] + (end[at] - morning[at]) * turned)
    }
}

/// How much of a span each place of `heights` is shone on for.
fn shone(
    heights: &[f32],
    (side, cell): (usize, f64),
    (part, (from, to), steps): (usize, (f64, f64), usize),
    runner: &dyn JobRunner,
) -> Result<Vec<u8>, Refused> {
    // As many at once as there are cores to do them, each with a square of its own.
    let wide = runner.width().clamp(1, 8);
    let mut squares = Vec::new();
    if !fallible::reserve(&mut squares, wide) {
        return Err(Refused::Memory);
    }
    for _ in 0..wide {
        squares.push(fallible::filled(side * side, 0u8).ok_or(Refused::Memory)?);
    }
    let mut sums = fallible::filled(side * side, 0u32).ok_or(Refused::Memory)?;
    for first in (0..steps).step_by(wide) {
        let count = wide.min(steps - first);
        let pieces = squares.iter_mut().take(count).enumerate();
        for_each_drawn(runner, pieces, &|(at, square)| {
            let seconds = from + (to - from) * (real(first + at) + 0.5) / real(steps);
            let moment = Moment::at(seconds);
            let light = moment.lights[usize::from(part == 2)].toward;
            shadowed(heights, (side, cell), light, square);
        });
        for square in &squares[..count] {
            for (sum, &share) in sums.iter_mut().zip(square) {
                *sum += u32::from(share);
            }
        }
    }
    let count = u32::try_from(steps).unwrap_or(1).max(1);
    let shares = sums
        .into_iter()
        .map(|sum| u8::try_from(sum / count).unwrap_or(u8::MAX));
    fallible::collected(side * side, shares).ok_or(Refused::Memory)
}

/// How much of a light `toward` which it lies reaches each place of `heights`, `cell` metres
/// apart, into `out`.
fn shadowed(heights: &[f32], (side, cell): (usize, f64), toward: Vec3, out: &mut [u8]) {
    // A row across the light at a time, from the side it comes from.
    let along_x = toward.x.abs() > toward.z.abs();
    let (major, minor) = if along_x {
        (toward.x, toward.z)
    } else {
        (toward.z, toward.x)
    };
    let place = |row: usize, at: usize| {
        if along_x {
            at * side + row
        } else {
            row * side + at
        }
    };
    // What each place of a row takes of the one before it, the same for every row: the two
    // it lies between there, and how far from the first to the other.
    let over = minor / major.abs();
    let mut takes = [(0u16, 0u16, 0.0f32); MOST_SIDE];
    for (at, takes) in takes[..side].iter_mut().enumerate() {
        let from = clamp(real(at) + over, 0.0, real(side - 1));
        let whole = mathf::floor(from);
        let held = |at: f64| u16::try_from(mathf::round_i32(at)).unwrap_or(0);
        let next = mathf::fmin(whole + 1.0, real(side - 1));
        *takes = (held(whole), held(next), single(from - whole));
    }
    let drop = single(cell * toward.y / major.abs());
    let steep = 1.0 / single(EDGE);
    // Nothing stands before the first row.
    let mut before = [LOWEST; MOST_SIDE];
    let mut here = before;
    for step in 0..side {
        let row = if major > 0.0 { side - 1 - step } else { step };
        for ((at, highest), &(one, other, share)) in here[..side].iter_mut().enumerate().zip(&takes)
        {
            let index = place(row, at);
            let (Some(&height), Some(out)) = (heights.get(index), out.get_mut(index)) else {
                continue;
            };
            let (one, other) = (before[usize::from(one)], before[usize::from(other)]);
            let shadow = one + (other - one) * share - drop;
            *out = unsigned_byte((height + RAISED - shadow) * steep + 0.5);
            *highest = shadow.max(height);
        }
        core::mem::swap(&mut before, &mut here);
    }
}

/// Below anything a shadow falls to.
const LOWEST: f32 = -1e6;

/// The most places a side it is kept at.
const MOST_SIDE: usize = 1024;

#[cfg(test)]
#[path = "lit_tests.rs"]
mod tests;
