//! What a picture teaches of its surfaces: a square that tiles without a seam, quilted out
//! of the picture's own pieces, and the clouds lifted from its sky.
//!
//! The quilting is Efros and Freeman's ("Image Quilting for Texture Synthesis and
//! Transfer", 2001) laid round a torus: each piece is one that agrees best with what lies
//! about it already, cut in along the line where the two differ least.

use tairix_daymark::sky::CloudPlane;
use tairix_mix::{mix32, next_key};
use tairix_util::mathf;

/// A picture of one measure.
#[derive(Clone, Debug)]
pub struct Grey {
    pub wide: usize,
    pub tall: usize,
    pub held: Vec<f32>,
}

/// A picture as it is decoded: its width, and four bytes to a pixel.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    pub wide: usize,
    pub pixels: &'a [u8],
}

impl Picture<'_> {
    /// The part of it from `(x, y)`, `wide` by `tall`, each pixel weighed by `weights`.
    pub fn part(
        &self,
        (x, y): (usize, usize),
        (wide, tall): (usize, usize),
        weights: [f32; 3],
    ) -> Grey {
        let held = (0..wide * tall).map(|at| {
            let from = 4 * ((y + at / wide) * self.wide + x + at % wide);
            (0..3)
                .map(|part| f32::from(self.pixels[from + part]) / 255.0 * weights[part])
                .sum()
        });
        Grey {
            wide,
            tall,
            held: held.collect(),
        }
    }
}

/// `at` held within `count`, thrown back from either end.
fn mirrored(at: isize, count: usize) -> usize {
    let count = isize::try_from(count).unwrap_or(isize::MAX);
    let at = at.rem_euclid(2 * count);
    let at = if at >= count { 2 * count - 1 - at } else { at };
    usize::try_from(at).unwrap_or(0)
}

impl Grey {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.held[y * self.wide + x]
    }

    fn mapped(&self, of: impl Fn(usize, f32) -> f32) -> Self {
        Self {
            held: self
                .held
                .iter()
                .enumerate()
                .map(|(at, &held)| of(at, held))
                .collect(),
            ..*self
        }
    }

    /// It blurred over `far` pixels.
    pub fn blurred(&self, far: f64) -> Self {
        let reach = mathf::round_i32(3.0 * far).max(1);
        let share = |at: i32| mathf::single(mathf::exp(-0.5 * f64::from(at * at) / (far * far)));
        let shares: Vec<f32> = (-reach..=reach).map(share).collect();
        let total: f32 = shares.iter().sum();
        let along = |from: &Self, down: bool| {
            let of = |x: usize, y: usize| {
                let sum: f32 = (-reach..=reach)
                    .zip(&shares)
                    .map(|(step, share)| {
                        let step = isize::try_from(step).unwrap_or(0);
                        let place = |at: usize, count| {
                            mirrored(isize::try_from(at).unwrap_or(0) + step, count)
                        };
                        share
                            * if down {
                                from.at(x, place(y, from.tall))
                            } else {
                                from.at(place(x, from.wide), y)
                            }
                    })
                    .sum();
                sum / total
            };
            Self {
                held: (0..from.held.len())
                    .map(|at| of(at % from.wide, at / from.wide))
                    .collect(),
                ..*from
            }
        };
        along(&along(self, false), true)
    }

    /// It with what is wider than `far` pixels taken away, the light and dark of it as
    /// strong in one place as another.
    pub fn evened(&self, far: f64) -> Self {
        let wide = self.blurred(far);
        let fine = self.mapped(|at, held| held - wide.held[at]);
        let strength = fine.mapped(|_, held| held * held).blurred(1.5 * far);
        fine.mapped(|at, held| held / (strength.held[at].max(0.0).sqrt() + 0.02))
    }

    /// It as bytes, the darkest and the lightest few of it held to either end.
    pub fn bytes(&self) -> Vec<u8> {
        let mut sorted = self.held.clone();
        sorted.sort_by(f32::total_cmp);
        let at = |share: usize| sorted[(sorted.len() - 1) * share / 1000];
        let (low, high) = (at(4), at(996));
        let byte = |held: &f32| mathf::byte(f64::from((held - low) / (high - low).max(1e-6)));
        self.held.iter().map(byte).collect()
    }

    /// It as bytes, each the share of one it is.
    pub fn shares(&self) -> Vec<u8> {
        let byte = |&held: &f32| mathf::unsigned_byte(held);
        self.held.iter().map(byte).collect()
    }
}

/// How a surface is quilted: the pixels a side it has, those of each piece, how far one
/// lies over the next, and what the draws among the best are made from.
#[derive(Clone, Copy, Debug)]
pub struct Quilting {
    pub side: usize,
    pub piece: usize,
    pub over: usize,
    pub seed: u32,
}

/// The pixels between those two pieces are compared at.
const APART: usize = 3;

/// How many of the best a piece is drawn from.
const BEST: usize = 3;

/// The line down `rows` of `wide` differences each that crosses the least of them.
fn cut(differ: &[f32], wide: usize) -> Vec<usize> {
    let rows = differ.len() / wide;
    let mut sums = differ.to_vec();
    for row in 1..rows {
        for at in 0..wide {
            let above = &sums[(row - 1) * wide..row * wide];
            let least = above[at.saturating_sub(1)..(at + 2).min(wide)]
                .iter()
                .copied()
                .fold(f32::INFINITY, f32::min);
            sums[row * wide + at] += least;
        }
    }
    let least = |row: usize, from: usize, to: usize| {
        (from..to)
            .min_by(|&a, &b| sums[row * wide + a].total_cmp(&sums[row * wide + b]))
            .unwrap_or(from)
    };
    let mut line = vec![0; rows];
    line[rows - 1] = least(rows - 1, 0, wide);
    for row in (0..rows - 1).rev() {
        let below = line[row + 1];
        line[row] = least(row, below.saturating_sub(1), (below + 2).min(wide));
    }
    line
}

/// How many pixels are compared between looks at whether a piece is still among the best.
const LOOK: usize = 32;

/// The piece of `sources`, `side` pixels a side, for where `there` is laid already: of the
/// [`BEST`] that agree best with it the one `draw` falls on, or of all where nothing is.
fn chosen(sources: &[Grey], (there, side): (&[Option<f32>], usize), draw: usize) -> Grey {
    let places = sources.iter().flat_map(|of| {
        let (across, down) = (of.wide + 1 - side, of.tall + 1 - side);
        (0..down).flat_map(move |y| (0..across).map(move |x| (of, x, y)))
    });
    let compared: Vec<(usize, usize, f32)> = (0..side)
        .step_by(APART)
        .flat_map(|y| (0..side).step_by(APART).map(move |x| (x, y)))
        .filter_map(|(x, y)| Some((x, y, there[y * side + x]?)))
        .collect();
    let mut best: Vec<(f32, _)> = if compared.is_empty() {
        places.map(|place| (0.0, place)).collect()
    } else {
        let mut best = Vec::with_capacity(BEST + 1);
        for (of, x, y) in places {
            let most = best.get(BEST - 1).map_or(f32::INFINITY, |&(off, _)| off);
            let mut off = 0.0;
            for compared in compared.chunks(LOOK) {
                for &(across, down, held) in compared {
                    let apart = of.at(x + across, y + down) - held;
                    off += apart * apart;
                }
                if off > most {
                    break;
                }
            }
            if off <= most {
                let at = best.partition_point(|&(held, _)| held <= off);
                best.insert(at, (off, (of, x, y)));
                best.truncate(BEST);
            }
        }
        best
    };
    let (_, (of, x, y)) = best.swap_remove(draw % best.len());
    Grey {
        wide: side,
        tall: side,
        held: (0..side * side)
            .map(|at| of.at(x + at % side, y + at / side))
            .collect(),
    }
}

/// How much of each pixel of `new` shows over what is `there`: all of it but before the
/// line the two differ least along, within `over` pixels of each edge that lies on any.
fn showing(there: &[Option<f32>], new: &Grey, over: usize) -> Grey {
    let side = new.wide;
    let mut share = new.mapped(|_, _| 1.0);
    for edge in 0..4 {
        // Each edge's own way in: how far from it, and how far along it.
        let place = |far: usize, along: usize| {
            let (x, y) = match edge {
                0 => (far, along),
                1 => (side - 1 - far, along),
                2 => (along, far),
                _ => (along, side - 1 - far),
            };
            y * side + x
        };
        if there[place(over - 1, side / 2)].is_none() {
            continue;
        }
        let strip: Vec<f32> = (0..side * over)
            .map(|at| place(at % over, at / over))
            .map(|at| there[at].map_or(0.0, |held| (new.held[at] - held) * (new.held[at] - held)))
            .collect();
        for (along, past) in cut(&strip, over).into_iter().enumerate() {
            for far in 0..past {
                share.held[place(far, along)] = 0.0;
            }
        }
    }
    share.blurred(1.2)
}

/// A square that tiles without a seam, quilted out of pieces of `sources`.
pub fn quilted(sources: &[Grey], how: Quilting) -> Grey {
    let Quilting {
        side,
        piece,
        over,
        seed,
    } = how;
    let count = side.div_ceil(piece - over);
    let start = |at: usize| at * side / count;
    let mut held = vec![None; side * side];
    let mut key = mix32(seed);
    for number in 0..count * count {
        let (left, top) = (start(number % count), start(number / count));
        let on: Vec<usize> = (0..piece * piece)
            .map(|at| ((top + at / piece) % side) * side + (left + at % piece) % side)
            .collect();
        let there: Vec<Option<f32>> = on.iter().map(|&at| held[at]).collect();
        key = next_key(key);
        let new = chosen(sources, (&there, piece), key as usize);
        let share = showing(&there, &new, over);
        for (((&to, there), new), share) in on.iter().zip(there).zip(new.held).zip(share.held) {
            held[to] = Some(there.map_or(new, |there| there + (new - there) * share));
        }
    }
    Grey {
        wide: side,
        tall: side,
        // The pieces lie over all of it.
        held: held.into_iter().map(Option::unwrap_or_default).collect(),
    }
}

/// How the clouds lie over whoever looked at the picture.
#[derive(Clone, Copy, Debug)]
pub struct Overhead {
    /// The row of the horizon and the column of the middle, and a pixel's width a metre off.
    pub horizon: f64,
    pub middle: f64,
    pub pixel: f64,
    /// The rows the clouds are found in.
    pub rows: (usize, usize),
    /// Where they lie over the land.
    pub lies: CloudPlane,
}

/// The pixels across and down a sky's own red is told over.
const CELL: (usize, usize) = (320, 6);

/// The clouds of `sky`, as they lie in the plane they drift in: `size` places across and
/// away, each how much of it is cloud.
pub fn clouds(sky: Picture<'_>, over: &Overhead, size: (usize, usize)) -> Grey {
    // Cloud is white where the sky is blue, so red tells the two apart best.
    let (from, to) = over.rows;
    let red = sky.part((0, from), (sky.wide, to - from), [1.0, 0.0, 0.0]);
    // The sky's own red, across and down: what the clearer of the pixels about have, few
    // rows at a time, since it reddens fast toward the horizon.
    let (across, down) = (red.wide / CELL.0, red.tall / CELL.1);
    let clear = Grey {
        wide: across,
        tall: down,
        held: (0..across * down)
            .map(|at| {
                let (x, y) = ((at % across) * CELL.0, (at / across) * CELL.1);
                let mut cell: Vec<f32> = (0..CELL.1)
                    .flat_map(|row| (0..CELL.0).map(move |column| (x + column, y + row)))
                    .map(|(x, y)| red.at(x, y))
                    .collect();
                cell.sort_by(f32::total_cmp);
                cell[cell.len() / 5]
            })
            .collect(),
    }
    .blurred(1.4);
    let between = |of: &Grey, x: f64, y: f64| {
        let place = |at: f64, count: usize| {
            let at = mathf::clamp(at, 0.0, mathf::real(count - 1));
            let whole = mathf::round_i32(mathf::floor(at)).unsigned_abs() as usize;
            (whole, (whole + 1).min(count - 1), at - mathf::real(whole))
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (place(x, of.wide), place(y, of.tall));
        let at = |x: usize, y: usize| f64::from(of.at(x, y));
        mathf::bilinear([at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1)], (fx, fy))
    };
    let cell = (mathf::real(CELL.0), mathf::real(CELL.1));
    let (wide, tall) = size;
    let held = (0..wide * tall).map(|at| {
        let share = |at: usize, count: usize| (mathf::real(at) + 0.5) / mathf::real(count);
        let x = over.lies.covers.0 * (share(at % wide, wide) - 0.5);
        let z = over.lies.from + over.lies.covers.1 * share(at / wide, tall);
        // Where on the picture that place of the sky was seen.
        let far = mathf::hypot(x, z);
        let rise = over.lies.high / far - over.lies.round;
        let level = mathf::sqrt(mathf::fmax(1.0 - rise * rise, 0.0));
        let ahead = level * z / far;
        let column = over.middle + level * x / far / ahead / over.pixel;
        let row = over.horizon - rise / ahead / over.pixel - mathf::real(from);
        let inside = |at: f64, to: usize, soft: f64| {
            let to = mathf::real(to);
            mathf::clamp(mathf::fmin(at, to - at) / soft, 0.0, 1.0)
        };
        let seen = inside(column, red.wide, 160.0) * inside(row, red.tall, 30.0);
        if seen <= 0.0 {
            return 0.0;
        }
        let clear = between(&clear, column / cell.0 - 0.5, row / cell.1 - 0.5);
        let held = between(&red, column, row);
        let cloud = (held - clear - 0.05) / (0.96 - clear);
        mathf::single(mathf::clamp(cloud, 0.0, 1.0) * seen)
    });
    Grey {
        wide,
        tall,
        held: held.collect(),
    }
}

#[cfg(test)]
#[path = "learn_tests.rs"]
mod tests;
