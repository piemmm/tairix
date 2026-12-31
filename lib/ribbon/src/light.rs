//! The ribbon of light.
//!
//! Five soft strands run from the left edge to the right, each one Bézier
//! curve across the width. The whole ribbon roams along a course travelling
//! waves carry, and each strand wanders about its own lane in it on waves of
//! its own, so the strands cross, gather and fan apart while every path stays
//! one smooth curve. A bright point runs along each strand, each hangs a
//! curtain that fades to black beneath it, and the ribbon's upper edge glows
//! into the dark above. The exposures add, and the sum is toned through an
//! ember's heat from deep red to near-white gold.
//!
//! Wherever a strand's light that shows would reach the text the ribbon is
//! kept clear of, the strand is pushed down a Bézier bump of its own control
//! points, just far enough to hold the text's clear space dark, so a path
//! passing beneath the text is still one curve. The fainter tail beyond is
//! painted over with the sky there.
//!
//! The light is summed at every other pixel each way and blended back up to
//! every pixel as it is toned and dithered, and a frame repaints only the rows
//! it reaches in each column and those it reached the frame before.

use alloc::vec::Vec;

use crate::SKY;
use core::f64::consts::{FRAC_PI_2, TAU};
use core::iter::successors;
use core::ops::{Range, RangeInclusive};
#[cfg(test)]
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use tairix_geometry::{Rect, Region};
use tairix_parallel::JobRunner;
use tairix_raster::wide::{halve, widen, LANE_ONES, UNLIT};
use tairix_raster::{ColumnBand, DitherRow, Pixel, Surface};
use tairix_util::fallible;
use tairix_util::mathf::{self, single, Phasor};

/// The degree of every strand's path.
const DEGREE: u32 = 7;

/// A path's control points, evenly spaced across it.
const CONTROLS: usize = DEGREE as usize + 1;

/// How far past each edge of the screen a path runs on, in screen widths: a
/// Bézier curve bends most readily near its ends, so they lie off the screen.
const OVERHANG: f64 = 0.15;

/// Where each control point stands across the width, in screen widths.
const ABSCISSAE: [f64; CONTROLS] = {
    let mut across = [0.0; CONTROLS];
    let mut point = 0;
    while point <= DEGREE {
        across[point as usize] = -OVERHANG + point as f64 * (1.0 + 2.0 * OVERHANG) / DEGREE as f64;
        point += 1;
    }
    across
};

/// A travelling wave across the width:
/// `amplitude · sin(τ·(u / wavelength − t / period) + phase)`, for `u` across
/// the width and `t` in seconds. A positive period travels rightward.
#[derive(Copy, Clone, Debug)]
struct Wave {
    amplitude: f64,
    /// In screen widths.
    wavelength: f64,
    /// In seconds.
    period: f64,
    phase: f64,
}

impl Wave {
    /// The wave at `u` across the width, `t` seconds on.
    fn at(self, u: f64, t: f64) -> f64 {
        self.amplitude * mathf::sin(TAU * (u / self.wavelength - t / self.period) + self.phase)
    }
}

/// Where between the highest and the lowest it may run the ribbon's course
/// stands at each control point, as a share of half that range either side of
/// its middle. The amplitudes sum to one, so the course keeps to its range.
const COURSE: [Wave; 3] = [
    Wave {
        amplitude: 0.55,
        wavelength: 2.0,
        period: 71.0,
        phase: FRAC_PI_2,
    },
    Wave {
        amplitude: 0.25,
        wavelength: 1.3,
        period: -47.0,
        phase: 2.2,
    },
    Wave {
        amplitude: 0.2,
        wavelength: 0.8,
        period: 29.0,
        phase: 4.4,
    },
];

/// How far inside the top and the bottom of the screen every path stays, in
/// screen heights.
const EDGE_MARGIN: f64 = 0.03;

/// How far beyond the text the ribbon's control points are held wholly
/// beneath it, and how far further they are let go over, in screen heights: a
/// path climbing out from beneath the text rises no more steeply on a narrow
/// screen than on a wide one.
const SHADOW_HOLD: f64 = 0.09;
const SHADOW_FADE: f64 = 0.36;

/// The share of their lanes' spacing and of their wandering the strands give
/// up beneath the text, where the ribbon has least room.
const GATHER: f64 = 0.25;

/// The least a column beneath the text moves clear of it per pixel of push,
/// however its paths steepen as they are pushed.
const LEAST_GIVE: f64 = 0.25;

/// How gently a push eases in as the ribbon nears the text, in screen heights.
const PUSH_EASE: f64 = 0.02;

/// How far below the text's clearance a push holds the light, in pixels, so
/// rounding cannot carry it back across.
const CLEAR_SLACK: f64 = 1.0 / 16.0;

/// The share of each strand's light and curtain that holds still: the bright
/// point running along it carries the rest, and its curtain a share of that.
const QUIET_LIGHT: f64 = 0.28;
const CURTAIN_FLARE_SHARE: f64 = 0.18;

/// A station a smooth curve passes through.
#[derive(Copy, Clone, Debug)]
struct Station {
    at: f64,
    value: f64,
    /// The curve's slope there.
    slope: f64,
}

/// The stations of a smooth curve along the width: the first at the left
/// edge, the last at the right.
type Stations = &'static [Station];

/// The stations of the monotone cubic (Fritsch–Carlson) through `points`,
/// each `(at, value)`: smooth, and never overshooting a station, so a curve
/// through stations of one sign stays that sign.
const fn curve<const N: usize>(points: [(f64, f64); N]) -> [Station; N] {
    let mut stations = [Station {
        at: 0.0,
        value: 0.0,
        slope: 0.0,
    }; N];
    let mut index = 0;
    while index < N {
        let (at, value) = points[index];
        stations[index] = Station {
            at,
            value,
            slope: tangent(&points, index),
        };
        index += 1;
    }
    stations
}

/// The slope at station `index` of the curve through `points`.
const fn tangent(points: &[(f64, f64)], index: usize) -> f64 {
    if index == 0 {
        return chord(points, 0);
    }
    if index == points.len() - 1 {
        return chord(points, index - 1);
    }
    let (before, after) = (chord(points, index - 1), chord(points, index));
    if before * after <= 0.0 {
        return 0.0;
    }
    let (h0, h1) = (
        points[index].0 - points[index - 1].0,
        points[index + 1].0 - points[index].0,
    );
    let (w0, w1) = (2.0 * h1 + h0, h1 + 2.0 * h0);
    (w0 + w1) / (w0 / before + w1 / after)
}

/// The slope of the line from station `index` of `points` to the next.
const fn chord(points: &[(f64, f64)], index: usize) -> f64 {
    let (x0, y0) = points[index];
    let (x1, y1) = points[index + 1];
    (y1 - y0) / (x1 - x0)
}

/// One strand of the ribbon.
struct Strand {
    /// How far beneath the ribbon's course it runs on average, in screen
    /// heights.
    lane: f64,
    /// How it wanders about its lane, in screen heights: waves of its own, so
    /// no two strands move alike.
    wander: [Wave; 2],
    /// The radius of its glow, in screen heights.
    glow: f64,
    /// How bright it is along the width, in exposure, before the quiet share
    /// is taken of it.
    light: Stations,
    /// The exposure the bright point running along it adds at its peak, and
    /// how it runs: one wavelength across the screen, so one point is always
    /// on it, whole or wrapping through an edge.
    flare: f64,
    sweep: Wave,
    /// The curtain it hangs beneath itself, in exposure.
    curtain: Stations,
    /// How far its curtain falls, in screen heights.
    drape: Stations,
}

/// The ribbon's strands, the brightest running highest.
const STRANDS: [Strand; 5] = [
    Strand {
        lane: 0.0,
        wander: [
            Wave {
                amplitude: 0.060,
                wavelength: 1.35,
                period: 31.0,
                phase: 0.9,
            },
            Wave {
                amplitude: 0.040,
                wavelength: 0.8,
                period: -23.0,
                phase: 4.1,
            },
        ],
        glow: 0.020,
        light: &curve([
            (0.0, 0.045),
            (0.1, 0.08),
            (0.2, 0.22),
            (0.3, 0.42),
            (0.4, 0.65),
            (0.45, 0.9),
            (0.5, 1.12),
            (0.6, 1.3),
            (0.75, 1.35),
            (0.84, 1.22),
            (0.9, 0.65),
            (0.95, 0.47),
            (1.0, 0.36),
        ]),
        flare: 0.90,
        sweep: Wave {
            amplitude: 1.0,
            wavelength: 1.0,
            period: 13.0,
            phase: 0.2,
        },
        curtain: &curve([
            (0.0, 0.05),
            (0.15, 0.1),
            (0.3, 0.13),
            (0.45, 0.15),
            (0.6, 0.22),
            (0.75, 0.3),
            (0.85, 0.2),
            (0.95, 0.12),
            (1.0, 0.1),
        ]),
        drape: &curve([(0.0, 0.022), (0.5, 0.016), (0.75, 0.018), (1.0, 0.024)]),
    },
    Strand {
        lane: 0.03,
        wander: [
            Wave {
                amplitude: 0.058,
                wavelength: 1.1,
                period: -27.0,
                phase: 2.3,
            },
            Wave {
                amplitude: 0.042,
                wavelength: 0.7,
                period: 19.0,
                phase: 0.4,
            },
        ],
        glow: 0.0185,
        light: &curve([
            (0.0, 0.07),
            (0.2, 0.09),
            (0.33, 0.12),
            (0.5, 0.1),
            (0.62, 0.12),
            (0.75, 0.28),
            (0.84, 0.56),
            (0.9, 0.85),
            (0.95, 0.73),
            (1.0, 0.56),
        ]),
        flare: 0.54,
        sweep: Wave {
            amplitude: 1.0,
            wavelength: 1.0,
            period: -17.0,
            phase: 1.3,
        },
        curtain: &curve([
            (0.0, 0.03),
            (0.3, 0.04),
            (0.5, 0.03),
            (0.65, 0.08),
            (0.75, 0.2),
            (0.85, 0.25),
            (0.95, 0.24),
            (1.0, 0.22),
        ]),
        drape: &curve([(0.0, 0.016), (0.5, 0.018), (0.9, 0.022), (1.0, 0.024)]),
    },
    Strand {
        lane: 0.06,
        wander: [
            Wave {
                amplitude: 0.062,
                wavelength: 1.6,
                period: 35.0,
                phase: 5.2,
            },
            Wave {
                amplitude: 0.038,
                wavelength: 0.9,
                period: -17.0,
                phase: 2.8,
            },
        ],
        glow: 0.015,
        light: &curve([
            (0.0, 0.1),
            (0.2, 0.12),
            (0.35, 0.16),
            (0.5, 0.12),
            (0.6, 0.2),
            (0.75, 0.28),
            (0.85, 0.25),
            (1.0, 0.17),
        ]),
        flare: 0.24,
        sweep: Wave {
            amplitude: 1.0,
            wavelength: 1.0,
            period: 19.0,
            phase: 2.6,
        },
        curtain: &curve([
            (0.0, 0.03),
            (0.3, 0.03),
            (0.5, 0.04),
            (0.65, 0.09),
            (0.75, 0.12),
            (0.9, 0.1),
            (1.0, 0.08),
        ]),
        drape: &curve([(0.0, 0.016), (0.75, 0.02), (1.0, 0.022)]),
    },
    Strand {
        lane: 0.09,
        wander: [
            Wave {
                amplitude: 0.057,
                wavelength: 1.25,
                period: -41.0,
                phase: 3.6,
            },
            Wave {
                amplitude: 0.043,
                wavelength: 0.75,
                period: 29.0,
                phase: 1.7,
            },
        ],
        glow: 0.014,
        light: &curve([
            (0.0, 0.1),
            (0.2, 0.12),
            (0.35, 0.15),
            (0.5, 0.09),
            (0.66, 0.09),
            (0.8, 0.1),
            (1.0, 0.08),
        ]),
        flare: 0.16,
        sweep: Wave {
            amplitude: 1.0,
            wavelength: 1.0,
            period: -23.0,
            phase: 4.0,
        },
        curtain: &curve([
            (0.0, 0.015),
            (0.5, 0.015),
            (0.75, 0.03),
            (0.9, 0.03),
            (1.0, 0.02),
        ]),
        drape: &curve([(0.0, 0.014), (0.6, 0.018), (1.0, 0.02)]),
    },
    Strand {
        lane: 0.12,
        wander: [
            Wave {
                amplitude: 0.061,
                wavelength: 1.45,
                period: 25.0,
                phase: 0.2,
            },
            Wave {
                amplitude: 0.039,
                wavelength: 0.85,
                period: -33.0,
                phase: 5.9,
            },
        ],
        glow: 0.015,
        light: &curve([
            (0.0, 0.06),
            (0.2, 0.12),
            (0.35, 0.16),
            (0.5, 0.08),
            (0.7, 0.07),
            (0.85, 0.08),
            (1.0, 0.06),
        ]),
        flare: 0.20,
        sweep: Wave {
            amplitude: 1.0,
            wavelength: 1.0,
            period: 29.0,
            phase: 5.1,
        },
        curtain: &curve([
            (0.0, 0.01),
            (0.2, 0.03),
            (0.35, 0.03),
            (0.5, 0.012),
            (1.0, 0.01),
        ]),
        drape: &curve([(0.0, 0.014), (1.0, 0.018)]),
    },
];

/// Strands in the ribbon.
const STRAND_COUNT: usize = STRANDS.len();

/// The glow into the dark above the ribbon's upper edge, in exposure: broad
/// where the ribbon sweeps up the sides, soft across the middle beneath the
/// text.
const HALO: Stations = &curve([
    (0.0, 0.2),
    (0.1, 0.22),
    (0.2, 0.14),
    (0.35, 0.08),
    (0.5, 0.07),
    (0.65, 0.08),
    (0.8, 0.14),
    (0.9, 0.26),
    (1.0, 0.22),
]);

/// How far the glow above falls off, in screen heights.
const HALO_FALL: Stations = &curve([
    (0.0, 0.026),
    (0.1, 0.026),
    (0.2, 0.018),
    (0.35, 0.012),
    (0.5, 0.011),
    (0.65, 0.012),
    (0.8, 0.018),
    (0.9, 0.028),
    (1.0, 0.03),
]);

/// How far the glow above falls off into the ribbon itself, in screen heights.
const INWARD_FALL: f64 = 0.006;

/// How far apart two paths blend into the ribbon's one upper edge, in screen
/// heights, so the edge turns smoothly where they cross.
const TOP_BLEND: f64 = 0.01;

/// A strand's bright core, as a share of its glow's radius, and the share of
/// its light the glow carries.
const CORE: f64 = 0.4;
const GLOW_SHARE: f64 = 0.48;

/// The least a curtain eases in over above its strand, in pixels.
const LEAST_EASE: f32 = 0.5;

/// How far a strand is ever drawn from its path, in glow radii: the length
/// of the profile table.
const STRAND_RADII: u16 = 3;

/// Steps of the strand profile table per glow radius.
const PROFILE_STEPS: u16 = 128;
const PROFILE_LEN: usize = STRAND_RADII as usize * PROFILE_STEPS as usize;

/// Light that does not lift a pixel off black: the toning table's first step.
const LEAST_LIGHT: f64 = 1.0 / FINE as f64;

/// The faintest any one term is drawn to: an eighth of the least light, so no
/// tail left undrawn moves a pixel by more than an eighth of a toning step.
const TERM_CUT: f64 = LEAST_LIGHT / 8.0;

/// The faintest a glow is drawn to outside the ribbon, where nothing else's
/// light reaches it.
const OUTER_CUT: f64 = LEAST_LIGHT / 2.0;

/// Light that shows: the toning table's second step, from which every pixel
/// the light reaches is lifted a whole level. Fainter light shows only as the
/// dither's scatter at the display's faintest step.
const LEAST_SEEN: f64 = 2.0 * LEAST_LIGHT;

/// The toning table: `FINE` steps a unit of exposure up to the `KNEE`, where
/// nearly all the light lies and the eye is most sensitive, then `COARSE`
/// ones up to the `BRIGHTEST` light it tones.
const FINE: u16 = 1024;
const COARSE: u16 = 64;
const KNEE: u16 = 2;
const BRIGHTEST: u16 = 10;
const TONE_LEN: usize =
    KNEE as usize * FINE as usize + (BRIGHTEST - KNEE) as usize * COARSE as usize;

/// The ember's colour by the luma it shows: sRGB channels read off the
/// storyboard, from the faintest red to the hottest gold.
const EMBER: [(f64, [f64; 3]); 19] = [
    (0.0, [0.0, 0.0, 0.0]),
    (12.0, [22.0, 6.0, 0.0]),
    (24.0, [50.0, 12.0, 0.0]),
    (42.0, [100.0, 21.0, 0.0]),
    (56.0, [131.0, 28.0, 0.0]),
    (71.0, [163.0, 36.0, 0.0]),
    (91.0, [196.0, 52.0, 0.0]),
    (105.0, [220.0, 66.0, 1.0]),
    (119.0, [243.0, 80.0, 2.0]),
    (131.0, [252.0, 95.0, 2.0]),
    (143.0, [253.0, 115.0, 3.0]),
    (155.0, [254.0, 134.0, 5.0]),
    (168.0, [254.0, 155.0, 11.0]),
    (181.0, [254.0, 174.0, 23.0]),
    (189.0, [254.0, 185.0, 38.0]),
    (203.0, [254.0, 205.0, 65.0]),
    (219.0, [254.0, 225.0, 104.0]),
    (236.0, [254.0, 245.0, 160.0]),
    (244.0, [254.0, 253.0, 190.0]),
];

/// The luma an unbounded exposure approaches: the last station's.
const EMBER_TOP: f64 = EMBER[EMBER.len() - 1].0;

/// Each channel of the ember, by the luma it shows.
const EMBER_CHANNELS: [[Station; EMBER.len()]; 3] = [ember(0), ember(1), ember(2)];

/// The ember's channel `channel` by the luma it shows.
const fn ember(channel: usize) -> [Station; EMBER.len()] {
    let mut points = [(0.0, 0.0); EMBER.len()];
    let mut index = 0;
    while index < points.len() {
        let (luma, colour) = EMBER[index];
        points[index] = (luma, colour[channel]);
        index += 1;
    }
    curve(points)
}

/// Pixels between neighbouring samples of the light, each way. Every term is
/// soft enough to span several samples, so the light is summed at a quarter
/// of the pixels and blended back up to all of them.
const PIXELS_PER_SAMPLE: u32 = 2;

/// Sample columns summed together before their pixels are written, so the
/// light is summed down a column and written along a row.
const CHUNK: u32 = 16;

/// Lanes in a row of a chunk's toned samples: its columns, a lone column
/// left over that joins it, and the right neighbour they blend into.
const CHUNK_LANES: usize = CHUNK as usize + 2;

/// Neighbouring sample columns summed side by side, one to a lane, so each
/// term's falloff steps a gang of columns down at once rather than one.
const GANG: usize = 4;

/// One value for each column of a gang.
type Lanes<T> = [T; GANG];

/// Sample columns whose pixels are repainted as one strip.
const STRIP: u32 = 32;

/// The pixel columns of a strip, which a band of a paint holds whole strips
/// of.
const STRIP_PIXELS: u32 = STRIP * PIXELS_PER_SAMPLE;

/// The fewest pixels worth handing another core to paint: a pixel costs its
/// share of a column's sums and a toning, so a hand-off must carry many.
const PAINT_GRAIN: usize = 16_384;

/// What a sample column holds still: where it stands among a path's control
/// points, its light, and how far each term of it reaches.
#[derive(Copy, Clone, Debug, Default)]
struct Column {
    /// The weight each control point of a path takes here.
    basis: [f32; CONTROLS],
    light: [f32; STRAND_COUNT],
    /// How far each strand is drawn from its path, in glow radii.
    reach: [f32; STRAND_COUNT],
    curtain: [f32; STRAND_COUNT],
    drape: [Fall; STRAND_COUNT],
    halo: f32,
    /// The glow above falling off upward, and into the ribbon.
    halo_fall: (Fall, Fall),
    /// How far above the upper edge the glow above shows, in pixels.
    halo_seen: f32,
}

/// A falloff's length and how far it is drawn, in pixels, and the decay one
/// sample applies.
#[derive(Copy, Clone, Debug, Default)]
struct Fall {
    length: f32,
    reach: f32,
    step: f32,
}

impl Fall {
    /// A falloff over `length` pixels of a light as bright as `light`, drawn
    /// until it falls below `cut`.
    fn new(length: f64, light: f64, cut: f64) -> Self {
        let length = mathf::fmax(length, 1.0);
        Self {
            length: single(length),
            reach: single(length * falloff_reach(light, cut)),
            step: single(mathf::exp(-f64::from(PIXELS_PER_SAMPLE) / length)),
        }
    }
}

/// Where a sample column's light falls this frame.
#[derive(Copy, Clone, Debug, Default)]
struct Placed {
    /// Each strand's path, in pixels.
    at: [f32; STRAND_COUNT],
    /// Each strand's exposure and the curtain beneath it this frame.
    light: [f32; STRAND_COUNT],
    curtain: [f32; STRAND_COUNT],
    /// Each strand's glow radius along the vertical, widened by its slope.
    glow: [f32; STRAND_COUNT],
    /// The ribbon's upper edge, which its halo glows above.
    top: f32,
    /// The pixel rows the light reaches, blending included.
    lit: (u32, u32),
}

/// What every column shares: the strand cross-section by distance from the
/// path, in glow radii, and exposure to dithering lanes of 8.8 fixed-point
/// channels.
struct Shape {
    profile: Vec<f32>,
    tone: Vec<u64>,
}

/// How far the ribbon's course may roam at each control point, in pixels,
/// the share of their lanes and wandering the strands keep there, and how the
/// ribbon keeps clear of the text.
#[derive(Debug, Default)]
struct Roam {
    high: [f64; CONTROLS],
    low: [f64; CONTROLS],
    gather: [f64; CONTROLS],
    clearance: Option<Clearance>,
}

/// How the text keeps the ribbon's light out of its clear space.
#[derive(Clone, Debug)]
struct Clearance {
    /// The highest any light may reach over the text's columns, in pixels:
    /// beneath the clear space by the rows a sample blends into above its own.
    below: f64,
    /// The sample columns whose pixels meet the clear space.
    columns: Range<usize>,
    /// The sample columns whose light falls wholly within the clear space's
    /// columns, and its rows: there the paint leaves the sky, so a frame
    /// repaints none of them.
    within: Range<usize>,
    rows: Range<u32>,
    /// How far a push moves each control point per pixel of push: wholly
    /// beneath the text, falling away to nothing either side of it.
    shadow: [f64; CONTROLS],
}

/// How a sample column answers a push down the text's shadow: how far its
/// paths move, and how their slopes turn, per pixel of push.
#[derive(Copy, Clone, Debug, Default)]
struct Yield {
    lift: f64,
    tilt: f64,
}

/// The ribbon of light across one screen, kept clear of one rectangle of text.
///
/// It holds its sample columns, how it roams, its paths and where their light
/// falls this frame and fell the last, the strips a frame repaints, and the
/// scratch light is summed and toned in — all reserved when it is made, so a
/// frame allocates nothing.
pub struct Light {
    /// The screen, in pixels.
    size: (u32, u32),
    /// The text's clear space.
    exclusion: Rect,
    /// The animation time `paths` stand at.
    time: f64,
    /// The samples, one for every two pixels each way.
    grid: (u32, u32),
    columns: Vec<Column>,
    roam: Roam,
    /// Each sample column's answer to a push; those beneath the text are the
    /// ones read.
    yields: Vec<Yield>,
    /// Each strand's path this frame: its control points, in pixels.
    paths: [[f64; CONTROLS]; STRAND_COUNT],
    placed: Vec<Placed>,
    drawn: Vec<(u32, u32)>,
    strips: Vec<Rect>,
    shape: Shape,
    scratch: Scratch,
    #[cfg(test)]
    tally: Tally,
}

/// What paints sum and tone light in: a room for each band of a paint, every
/// room a whole column deep, since the light is summed down the columns.
struct Scratch {
    /// A gang of sample columns' light, summed down them.
    sums: Vec<Lanes<f32>>,
    /// A chunk's samples toned, row by row, a chunk and its right neighbour
    /// wide.
    toned: Vec<u64>,
    /// A pixel row blended from the two sample rows about it.
    between: Vec<u64>,
    /// The sample rows a room holds: the grid's depth.
    depth: usize,
    rooms: usize,
}

/// One band's room in the scratch.
struct Room<'a> {
    sums: &'a mut [Lanes<f32>],
    toned: &'a mut [u64],
    between: &'a mut [u64],
}

impl Scratch {
    /// One room over a grid `depth` sample rows deep, or `None` when the heap
    /// will not give it.
    fn new(depth: usize) -> Option<Self> {
        let mut scratch = Self {
            sums: Vec::new(),
            toned: Vec::new(),
            between: Vec::new(),
            depth,
            rooms: 0,
        };
        scratch.hold(1);
        (scratch.rooms == 1 && depth > 0).then_some(scratch)
    }

    /// Hold `rooms` rooms. A refusal keeps the rooms held before.
    fn hold(&mut self, rooms: usize) {
        if rooms <= self.rooms {
            return;
        }
        let (Some(sums), Some(between)) = (
            self.depth.checked_mul(rooms),
            CHUNK_LANES.checked_mul(rooms),
        ) else {
            return;
        };
        let Some(toned) = sums.checked_mul(CHUNK_LANES) else {
            return;
        };
        if fallible::grow_to(&mut self.sums, sums, [0.0; GANG])
            && fallible::grow_to(&mut self.toned, toned, 0)
            && fallible::grow_to(&mut self.between, between, 0)
        {
            self.rooms = rooms;
        }
    }

    /// The first room, for a paint in one band.
    fn whole(&mut self) -> Room<'_> {
        Room {
            sums: &mut self.sums,
            toned: &mut self.toned,
            between: &mut self.between,
        }
    }

    /// `count` rooms, or `None` when fewer are held.
    fn split(&mut self, count: usize) -> Option<impl Iterator<Item = Room<'_>>> {
        let lanes = self.depth.checked_mul(CHUNK_LANES)?;
        (count <= self.rooms && self.depth > 0).then(|| {
            self.sums
                .chunks_mut(self.depth)
                .zip(self.toned.chunks_mut(lanes))
                .zip(self.between.chunks_mut(CHUNK_LANES))
                .take(count)
                .map(|((sums, toned), between)| Room {
                    sums,
                    toned,
                    between,
                })
        })
    }
}

/// What a paint reads of the ribbon as it stands.
#[derive(Copy, Clone)]
struct View<'a> {
    size: (u32, u32),
    grid: (u32, u32),
    exclusion: Rect,
    columns: &'a [Column],
    placed: &'a [Placed],
    shape: &'a Shape,
    #[cfg(test)]
    tally: &'a Tally,
}

/// Where a paint writes: a whole surface, or one band of its columns.
trait Target {
    /// The rows this target holds.
    fn rows(&self) -> Range<u32>;

    /// The columns this target holds.
    fn columns(&self) -> Range<u32>;

    /// The writable pixels of row `y` from column `x`, for at most `w`
    /// columns, and the column the span starts at.
    fn row_span_mut(&mut self, y: u32, x: u32, w: u32) -> Option<(u32, &mut [Pixel])>;

    /// Lay `pixel` over the part of `[x, x+w) × rows` this target holds.
    fn fill(&mut self, x: u32, w: u32, rows: Range<u32>, pixel: Pixel) {
        let held = self.rows();
        for row in rows.start.max(held.start)..rows.end.min(held.end) {
            if let Some((_, span)) = self.row_span_mut(row, x, w) {
                span.fill(pixel);
            }
        }
    }
}

impl Target for Surface {
    fn rows(&self) -> Range<u32> {
        0..self.height()
    }

    fn columns(&self) -> Range<u32> {
        0..self.width()
    }

    fn row_span_mut(&mut self, y: u32, x: u32, w: u32) -> Option<(u32, &mut [Pixel])> {
        Self::row_span_mut(self, y, x, w)
    }
}

impl Target for ColumnBand<'_> {
    fn rows(&self) -> Range<u32> {
        ColumnBand::rows(self)
    }

    fn columns(&self) -> Range<u32> {
        ColumnBand::columns(self)
    }

    fn row_span_mut(&mut self, y: u32, x: u32, w: u32) -> Option<(u32, &mut [Pixel])> {
        ColumnBand::row_span_mut(self, y, x, w)
    }
}

/// The work paints have done, which tests measure rather than time, counted
/// by every band at once.
#[cfg(test)]
#[derive(Debug, Default)]
struct Tally {
    /// Sample rows summed, one column at a time.
    summed: AtomicUsize,
    /// Chunks written.
    chunks: AtomicUsize,
    /// Pixels written inside the text's clear space, which the sky then
    /// covers.
    over_clear: AtomicU64,
}

impl Light {
    /// The ribbon for a `size` screen, placed around `exclusion` as it stands
    /// at `t` seconds, or `None` when the screen is empty or the heap will not
    /// give it.
    #[must_use]
    pub fn new(size: (u32, u32), exclusion: Rect, t: f64) -> Option<Self> {
        let (width, height) = size;
        if width == 0 || height == 0 {
            return None;
        }
        let grid = (
            width.div_ceil(PIXELS_PER_SAMPLE),
            height.div_ceil(PIXELS_PER_SAMPLE),
        );
        let count = index_of(grid.0);
        let depth = index_of(grid.1);
        let mut columns = Vec::new();
        let mut yields = Vec::new();
        let mut placed = Vec::new();
        let mut drawn = Vec::new();
        let mut strips = Vec::new();
        let mut tone = Vec::new();
        let mut profile = Vec::new();
        if !(fallible::reserve(&mut columns, count)
            && fallible::grow_to(&mut yields, count, Yield::default())
            && fallible::grow_to(&mut placed, count, Placed::default())
            && fallible::grow_to(&mut drawn, count, (0, 0))
            && fallible::reserve(&mut strips, index_of(grid.0.div_ceil(STRIP)))
            && fallible::reserve(&mut tone, TONE_LEN)
            && fallible::reserve(&mut profile, PROFILE_LEN))
        {
            return None;
        }
        let scratch = Scratch::new(depth)?;
        let tall = f64::from(height);
        columns.extend((0..grid.0).map(|column| column_at(sample_across(column, width), tall)));
        tone.extend((0..TONE_LEN).map(tone_entry));
        profile.extend((0..PROFILE_LEN).map(profile_at));
        let mut light = Self {
            size,
            exclusion: Rect::EMPTY,
            time: t,
            grid,
            columns,
            roam: Roam::default(),
            yields,
            paths: [[0.0; CONTROLS]; STRAND_COUNT],
            placed,
            drawn,
            strips,
            shape: Shape { profile, tone },
            scratch,
            #[cfg(test)]
            tally: Tally::default(),
        };
        light.arrange(on_screen(exclusion, size));
        light.place(t);
        light.settle();
        Some(light)
    }

    /// Move the ribbon to `t` seconds around `exclusion`, adding to `damage`
    /// every pixel whose light may have changed and answering whether it
    /// moved. The strips [`paint_moved`](Self::paint_moved) repaints cover
    /// both where the light falls and where it fell.
    pub fn step(&mut self, t: f64, exclusion: Rect, damage: &mut Region) -> bool {
        let exclusion = on_screen(exclusion, self.size);
        // The very same instant around the very same text is the frame already
        // placed.
        if t.to_bits() == self.time.to_bits() && exclusion == self.exclusion {
            self.strips.clear();
            return false;
        }
        self.time = t;
        if exclusion != self.exclusion {
            self.arrange(exclusion);
        }
        self.place(t);
        self.strips.clear();
        let (width, height) = self.size;
        let mut start = 0;
        while start < self.grid.0 {
            let end = start.saturating_add(STRIP).min(self.grid.0);
            let mut rows = (u32::MAX, 0);
            // A strip's last pixel blends the next strip's first sample, so
            // that sample's rows are the strip's too.
            for index in index_range(start..end.saturating_add(1).min(self.grid.0)) {
                for lit in [self.drawn[index], self.placed[index].lit] {
                    if lit.0 < lit.1 {
                        rows = (rows.0.min(lit.0), rows.1.max(lit.1));
                    }
                }
            }
            if rows.0 < rows.1 {
                let strip = rect(
                    pixel_of(start)..pixel_of(end).min(width),
                    rows.0..rows.1.min(height),
                );
                damage.add(strip);
                self.strips.push(strip);
            }
            start = end;
        }
        self.settle();
        true
    }

    /// Hold a room for each of `runner`'s participants, and at most one a
    /// strip: a room is a whole column deep, so a paint is split no finer than
    /// the runner is wide. A refusal keeps the rooms held before, which costs
    /// parallelism and never the paint.
    pub fn spread_over(&mut self, runner: &dyn JobRunner) {
        let strips = index_of(self.size.0.div_ceil(STRIP_PIXELS));
        self.scratch.hold(runner.width().min(strips));
    }

    /// The strips the last [`step`](Self::step) moved, which
    /// [`paint_moved`](Self::paint_moved) repaints. No two share a pixel.
    #[must_use]
    pub fn strips(&self) -> &[Rect] {
        &self.strips
    }

    /// Repaint the strips the last [`step`](Self::step) moved, spread across
    /// `runner` as [`paint`](Self::paint) is.
    pub fn paint_moved(&mut self, surface: &mut Surface, runner: &dyn JobRunner) {
        let (view, strips, scratch) = self.parts();
        view.paint_across(scratch, surface, strips, runner);
    }

    /// Paint the ribbon as it stands over `area` of `surface`, black wherever
    /// its light does not reach and over the whole of the text's clear space,
    /// in bands of columns spread across `runner`.
    ///
    /// Every sample is summed the same way whatever area or band asks for it,
    /// so a part repainted matches the whole painted at once pixel for pixel.
    /// A chunk sums and writes only the rows its columns' light reaches, and
    /// lays the sky over the rest of it.
    pub fn paint(&mut self, surface: &mut Surface, area: Rect, runner: &dyn JobRunner) {
        let (view, _, scratch) = self.parts();
        view.paint_across(scratch, surface, &[area], runner);
    }

    /// What a paint reads, the strips the last step moved, and the scratch it
    /// works in, borrowed apart.
    fn parts(&mut self) -> (View<'_>, &[Rect], &mut Scratch) {
        let Self {
            size,
            grid,
            exclusion,
            columns,
            placed,
            shape,
            strips,
            scratch,
            #[cfg(test)]
            tally,
            ..
        } = self;
        let view = View {
            size: *size,
            grid: *grid,
            exclusion: *exclusion,
            columns,
            placed,
            shape,
            #[cfg(test)]
            tally,
        };
        (view, strips, scratch)
    }

    /// Lay out how the ribbon roams around the text's clear space
    /// `exclusion`, already held to the screen: every path kept inside the
    /// screen, and beneath the text wherever its shadow falls the strands
    /// gathered and the course held low enough for their light to clear it.
    fn arrange(&mut self, exclusion: Rect) {
        self.exclusion = exclusion;
        let tall = f64::from(self.size.1);
        let clearance = self.clearance(exclusion);
        let (shadow, ceilings) = clearance.as_ref().map_or(
            ([0.0; CONTROLS], [0.0; CONTROLS]),
            |(clearance, ceilings)| (clearance.shadow, *ceilings),
        );
        let mut roam = Roam::default();
        let points = shadow.iter().zip(ceilings).enumerate();
        for (point, (shadow, ceiling)) in points {
            let gather = 1.0 - GATHER * shadow;
            let (above, beneath) = wander_extent(gather);
            let high = (EDGE_MARGIN + above) * tall;
            let held = high + shadow * mathf::fmax(ceiling + above * tall - high, 0.0);
            roam.high[point] = held;
            roam.low[point] = mathf::fmax((1.0 - EDGE_MARGIN - beneath) * tall, held);
            roam.gather[point] = gather;
        }
        roam.clearance = clearance.map(|(clearance, _)| clearance);
        self.roam = roam;
    }

    /// How the text's clear space `exclusion` holds the ribbon clear,
    /// with each column beneath it answering a push in `yields`, and the
    /// highest a level path may run beneath the text at each control point,
    /// in pixels; `None` when there is no text.
    fn clearance(&mut self, exclusion: Rect) -> Option<(Clearance, [f64; CONTROLS])> {
        let (Ok(left), Ok(right), Ok(top), Ok(bottom)) = (
            u32::try_from(exclusion.left()),
            u32::try_from(exclusion.right()),
            u32::try_from(exclusion.top()),
            u32::try_from(exclusion.bottom()),
        ) else {
            return None;
        };
        if exclusion.is_empty() {
            return None;
        }
        let (width, height) = self.size;
        let tall = f64::from(height);
        // A pixel between two samples blends both, so the text's last pixel
        // may reach the sample after it.
        let first = left / PIXELS_PER_SAMPLE;
        let last = ((right - 1) / PIXELS_PER_SAMPLE + 1).min(self.grid.0 - 1);
        let columns = index_of(first)..index_of(last) + 1;
        // A sample's light reaches the pixel either side of its own.
        let within = index_of((left + 1).div_ceil(PIXELS_PER_SAMPLE))
            ..index_of(right.saturating_sub(2) / PIXELS_PER_SAMPLE + 1);
        let wide = f64::from(width);
        let (from, to) = (f64::from(left) / wide, f64::from(right) / wide);
        let aspect = tall / wide;
        let (hold, half) = (SHADOW_HOLD * aspect, SHADOW_FADE * aspect * 0.5);
        let mut shadow = ABSCISSAE.map(|across| {
            let apart = mathf::fmax(mathf::fmax(from - across, across - to), 0.0);
            1.0 - f64::from(edge(single(apart - hold - half), single(half)))
        });
        self.answer(&shadow, columns.clone());
        // Where the shadow is too narrow for a push to lift a column clear of
        // the text as its paths steepen, it widens toward an even push, which
        // lifts every column alike and turns none.
        let widen = columns
            .clone()
            .map(|index| {
                let give = self.give(index, tall);
                if give < LEAST_GIVE {
                    (LEAST_GIVE - give) / (1.0 - give)
                } else {
                    0.0
                }
            })
            .fold(0.0, mathf::fmax);
        if widen > 0.0 {
            for weight in &mut shadow {
                *weight += widen * (1.0 - *weight);
            }
            self.answer(&shadow, columns.clone());
        }
        let dip = f64::from(edge_dip(single(tall * TOP_BLEND)));
        let below = f64::from(bottom) + f64::from(PIXELS_PER_SAMPLE) + CLEAR_SLACK;
        // Each control point is held clear of the light reaching up from the
        // columns about it; what the curve between them still needs, a push
        // gives.
        let near = 0.5 / f64::from(DEGREE);
        let mut ceilings = [0.0; CONTROLS];
        for (ceiling, across) in ceilings.iter_mut().zip(ABSCISSAE) {
            let about = columns.clone().filter(|index| {
                let at = sample_across(u32::try_from(*index).unwrap_or(u32::MAX), width);
                mathf::fabs(at - mathf::clamp(across, from, to)) <= near
            });
            let reach = about
                .map(|index| clear_reach(&self.columns[index], dip, tall))
                .fold(0.0, mathf::fmax);
            *ceiling = below + reach;
        }
        Some((
            Clearance {
                below,
                columns,
                within,
                rows: top..bottom,
                shadow,
            },
            ceilings,
        ))
    }

    /// Lay out how each of sample `columns` answers a push down `shadow`.
    fn answer(&mut self, shadow: &[f64; CONTROLS], columns: Range<usize>) {
        let last = self.columns.len().saturating_sub(1);
        let lift = |index: usize| dot(&self.columns[index].basis, shadow);
        for index in columns {
            let (before, after, run) = neighbours(index, last);
            self.yields[index] = Yield {
                lift: lift(index),
                tilt: (lift(after) - lift(before)) / run,
            };
        }
    }

    /// The least sample column `index` moves clear of the text per pixel of
    /// push, whichever strand steepens, on a screen `tall` pixels high.
    fn give(&self, index: usize, tall: f64) -> f64 {
        let answer = self.yields[index];
        let widest = STRANDS
            .iter()
            .zip(self.columns[index].reach)
            .map(|(strand, reach)| rim(strand, reach, tall))
            .fold(0.0, mathf::fmax);
        answer.lift - widest * mathf::fabs(answer.tilt)
    }

    /// Place every sample column at `t` seconds: the paths traced and, where
    /// their light would reach the text, pushed down its shadow; then
    /// the bright points, the glows and the upper edge, and the rows reached.
    fn place(&mut self, t: f64) {
        let tall = f64::from(self.size.1);
        self.paths = self.roam.paths(t, tall);
        self.trace();
        if let Some(clearance) = &self.roam.clearance {
            let pushes = needed_pushes(&self.columns, &self.placed, &self.yields, clearance, tall);
            if pushes.iter().any(|push| *push > 0.0) {
                for (path, push) in self.paths.iter_mut().zip(pushes) {
                    for (point, shadow) in path.iter_mut().zip(clearance.shadow) {
                        *point += push * shadow;
                    }
                }
                self.trace();
            }
        }
        self.shine(t);
        self.shape();
        let height = self.size.1;
        let rows = self.roam.clearance.as_ref();
        for (index, (column, placed)) in self.columns.iter().zip(&mut self.placed).enumerate() {
            let lit = reached(column, placed, height);
            placed.lit = match rows {
                Some(clearance) if clearance.within.contains(&index) => {
                    beneath(lit, &clearance.rows)
                }
                _ => lit,
            };
        }
    }

    /// Run every strand's path through every sample column.
    fn trace(&mut self) {
        for (column, placed) in self.columns.iter().zip(&mut self.placed) {
            for (at, path) in placed.at.iter_mut().zip(&self.paths) {
                *at = single(dot(&column.basis, path));
            }
        }
    }

    /// Light every strand where its bright point's run carries it at `t`
    /// seconds.
    fn shine(&mut self, t: f64) {
        let mut sweep = STRANDS.map(|strand| swept(strand.sweep, t, (self.size.0, self.grid.0)));
        for (column, placed) in self.columns.iter().zip(&mut self.placed) {
            for (index, (strand, running)) in STRANDS.iter().zip(&mut sweep).enumerate() {
                let flare = strand.flare * point(running.value());
                placed.light[index] = single(f64::from(column.light[index]) * QUIET_LIGHT + flare);
                placed.curtain[index] = single(
                    f64::from(column.curtain[index]) * QUIET_LIGHT + flare * CURTAIN_FLARE_SHARE,
                );
                running.advance();
            }
        }
    }

    /// Widen each strand's glow by its slope, and run the ribbon's upper edge
    /// along whichever paths are highest.
    fn shape(&mut self) {
        let tall = f64::from(self.size.1);
        let blend = single(tall * TOP_BLEND);
        let last = self.placed.len().saturating_sub(1);
        for index in 0..self.placed.len() {
            let (before, after, run) = neighbours(index, last);
            let (was, next) = (self.placed[before].at, self.placed[after].at);
            let placed = &mut self.placed[index];
            let slopes = was
                .iter()
                .zip(next)
                .map(|(was, next)| f64::from(next - was) / run);
            for ((glow, strand), slope) in placed.glow.iter_mut().zip(&STRANDS).zip(slopes) {
                *glow = single(strand.glow * tall * widening(slope));
            }
            placed.top = placed
                .at
                .iter()
                .copied()
                .reduce(|top, at| smooth_min(top, at, blend))
                .unwrap_or_default();
        }
    }

    /// Record where the light falls now as where it fell.
    fn settle(&mut self) {
        for (drawn, placed) in self.drawn.iter_mut().zip(&self.placed) {
            *drawn = placed.lit;
        }
    }
}

impl View<'_> {
    /// Paint `areas` of `surface` in bands of whole strips' columns spread
    /// across `runner`, as many as `scratch` holds rooms for at most.
    ///
    /// The light is summed down each column, so a band of columns sums each
    /// once, and the ribbon crosses every column, so the bands share the work
    /// evenly.
    fn paint_across(
        &self,
        scratch: &mut Scratch,
        surface: &mut Surface,
        areas: &[Rect],
        runner: &dyn JobRunner,
    ) {
        let (mut rows, mut columns, mut pixels) = (None, None, 0usize);
        for area in areas {
            let area = on_screen(*area, self.size);
            if let Some((left, top)) = area.surface_origin() {
                rows = Some(widened(rows, top..top.saturating_add(area.height)));
                columns = Some(widened(columns, left..left.saturating_add(area.width)));
                let area = index_of(area.width).saturating_mul(index_of(area.height));
                pixels = pixels.saturating_add(area);
            }
        }
        let (Some(rows), Some(columns)) = (rows, columns) else {
            return;
        };
        let start = columns.start / STRIP_PIXELS * STRIP_PIXELS;
        let strips = index_of((columns.end - start).div_ceil(STRIP_PIXELS));
        let pieces = tairix_parallel::bands(runner, pixels, PAINT_GRAIN)
            .min(strips)
            .min(scratch.rooms);
        if pieces > 1 {
            let per_band = u32::try_from(strips.div_ceil(pieces))
                .unwrap_or(u32::MAX)
                .saturating_mul(STRIP_PIXELS);
            if let Some(rooms) = scratch.split(pieces) {
                tairix_parallel::for_each_drawn(
                    runner,
                    surface
                        .column_bands_mut(rows, start..columns.end, per_band)
                        .zip(rooms),
                    &|(mut band, mut room)| {
                        for area in areas {
                            self.paint(&mut room, &mut band, *area);
                        }
                    },
                );
                return;
            }
        }
        let mut room = scratch.whole();
        for area in areas {
            self.paint(&mut room, surface, *area);
        }
    }

    /// Paint the ribbon over the part of `area` that `target` holds, working
    /// in `room`: the body of [`Light::paint`].
    fn paint(&self, room: &mut Room<'_>, target: &mut impl Target, area: Rect) {
        let (width, height) = self.size;
        let area = on_screen(area, self.size);
        let Some((left, top)) = area.surface_origin() else {
            return;
        };
        let (rows, columns) = (target.rows(), target.columns());
        let pixels = (
            left.max(columns.start)..left.saturating_add(area.width).min(width).min(columns.end),
            top.max(rows.start)..top.saturating_add(area.height).min(height).min(rows.end),
        );
        if pixels.0.is_empty() || pixels.1.is_empty() {
            return;
        }
        // The sample columns those pixels blend: the one at or before each
        // pixel, and the one after.
        let samples = pixels.0.start / PIXELS_PER_SAMPLE..pixels.0.end.div_ceil(PIXELS_PER_SAMPLE);
        let mut first = samples.start;
        // The sample rows the first lane holds, toned as the last chunk's
        // neighbour.
        let mut carried = None;
        let sky = SKY.premultiply();
        while first < samples.end {
            let remaining = samples.end - first;
            let end = first
                + if remaining == CHUNK + 1 {
                    remaining
                } else {
                    remaining.min(CHUNK)
                };
            let owned = pixel_of(first).max(pixels.0.start)..pixel_of(end).min(pixels.0.end);
            let lit = self.lit_rows(first..=end, &pixels.1);
            for dark in [pixels.1.start..lit.start, lit.end..pixels.1.end] {
                target.fill(owned.start, owned.end - owned.start, dark, sky);
            }
            if lit.is_empty() {
                carried = None;
                first = end;
                continue;
            }
            // The samples the lit pixels blend: the one at or above each
            // pixel, and the one below.
            let rows =
                lit.start / PIXELS_PER_SAMPLE..(lit.end / PIXELS_PER_SAMPLE + 1).min(self.grid.1);
            let from = usize::from(carried.as_ref() == Some(&rows));
            let used = index_of(end - first) + 1;
            self.tone_lanes(room, first, from..used, rows.clone());
            let depth = index_of(rows.end - rows.start);
            #[cfg(test)]
            self.count_chunk(&owned, &lit);
            write_chunk(room, target, (first, owned), (rows.start, depth, lit), used);
            // The neighbour this chunk blended into is the next chunk's first
            // column: keep it rather than sum it again where the next chunk
            // asks for the same rows.
            for row in room
                .toned
                .as_chunks_mut::<CHUNK_LANES>()
                .0
                .iter_mut()
                .take(depth)
            {
                row[0] = row[used - 1];
            }
            carried = Some(rows);
            first = end;
        }
        let clear = area.intersection(&self.exclusion);
        if let (Ok(x), Ok(y)) = (u32::try_from(clear.left()), u32::try_from(clear.top())) {
            target.fill(x, clear.width, y..y.saturating_add(clear.height), sky);
        }
    }

    /// The pixel rows of `rows` the light of sample `columns` reaches, as one
    /// span within them: every other row of them is the sky. Light reaching
    /// none of them is an empty span at their end.
    fn lit_rows(&self, columns: RangeInclusive<u32>, rows: &Range<u32>) -> Range<u32> {
        let last = self.grid.0 - 1;
        let (high, low) = columns
            .map(|column| self.placed[index_of(column.min(last))].lit)
            .filter(|lit| lit.0 < lit.1)
            .fold((u32::MAX, 0), |(high, low), lit| {
                (high.min(lit.0), low.max(lit.1))
            });
        let start = high.clamp(rows.start, rows.end);
        start..low.clamp(start, rows.end)
    }

    /// Sum the light of a chunk's `lanes` — the sample columns from `first`
    /// on — over sample `rows`, a gang at a time, and tone each column into
    /// its lane of the chunk in `room`.
    fn tone_lanes(&self, room: &mut Room<'_>, first: u32, lanes: Range<usize>, rows: Range<u32>) {
        let depth = index_of(rows.end - rows.start);
        let (Some(sums), Ok(tone)) = (
            room.sums.get_mut(..depth),
            <&[u64; TONE_LEN]>::try_from(self.shape.tone.as_slice()),
        ) else {
            return;
        };
        let last = index_of(self.grid.0 - 1);
        for lane in lanes.clone().step_by(GANG) {
            let held = (lanes.end - lane).min(GANG);
            #[cfg(test)]
            self.tally.summed.fetch_add(depth * held, Relaxed);
            // A gang the chunk leaves short repeats its last column.
            let columns =
                core::array::from_fn(|at| (index_of(first) + lane + at.min(held - 1)).min(last));
            let (Some(column), Some(placed)) = (
                gang_of(self.columns, columns),
                gang_of(self.placed, columns),
            ) else {
                return;
            };
            sums.fill([0.0; GANG]);
            gather(column, placed, self.shape, rows.clone(), sums);
            for (row, exposures) in room
                .toned
                .as_chunks_mut::<CHUNK_LANES>()
                .0
                .iter_mut()
                .zip(sums.iter())
            {
                let toned = row.get_mut(lane..lane + held).unwrap_or_default();
                for (toned, exposure) in toned.iter_mut().zip(exposures) {
                    *toned = tone[tone_index(*exposure)];
                }
            }
        }
    }

    /// Count a chunk written over pixel `columns` by `rows`.
    #[cfg(test)]
    fn count_chunk(&self, columns: &Range<u32>, rows: &Range<u32>) {
        if columns.is_empty() {
            return;
        }
        self.tally.chunks.fetch_add(1, Relaxed);
        let wasted = rect(columns.clone(), rows.clone()).intersection(&self.exclusion);
        self.tally
            .over_clear
            .fetch_add(u64::from(wasted.width) * u64::from(wasted.height), Relaxed);
    }
}

/// Write the pixel `columns` a chunk starting at sample column `first` owns,
/// over pixel `rows`, from the chunk's toned samples in `room`: `samples` of
/// them from sample row `top`, each row `used` lanes wide.
fn write_chunk(
    room: &mut Room<'_>,
    target: &mut impl Target,
    (first, columns): (u32, Range<u32>),
    (top, samples, rows): (u32, usize, Range<u32>),
    used: usize,
) {
    if columns.is_empty() || samples == 0 {
        return;
    }
    let Room { toned, between, .. } = room;
    let sample_row = |row: usize| row * CHUNK_LANES..row * CHUNK_LANES + used;
    for row in rows {
        let upper = index_of(row / PIXELS_PER_SAMPLE - top).min(samples - 1);
        let above = toned.get(sample_row(upper)).unwrap_or_default();
        let lanes: &[u64] = if row % PIXELS_PER_SAMPLE == 0 {
            above
        } else {
            let below = toned
                .get(sample_row((upper + 1).min(samples - 1)))
                .unwrap_or_default();
            let blended = between.get_mut(..used).unwrap_or_default();
            for ((blend, upper), lower) in blended.iter_mut().zip(above).zip(below) {
                *blend = halve(*upper, *lower);
            }
            blended
        };
        let dither = &DITHER_LANES[index_of(row & 7)];
        let Some((start, span)) =
            target.row_span_mut(row, columns.start, columns.end - columns.start)
        else {
            continue;
        };
        let lanes = lanes.get(index_of(start / PIXELS_PER_SAMPLE - first)..);
        let lanes = lanes.unwrap_or_default();
        // Light that tones to nothing shows no dither: one fill, not a shade a
        // pixel.
        if lanes.iter().all(|toned| *toned == 0) {
            span.fill(UNLIT);
        } else {
            widen(span, (start, lanes), dither);
        }
    }
}

impl Roam {
    /// Every strand's path at `t` seconds on a screen `tall` pixels high,
    /// before any push: the course the waves carry the ribbon along, and each
    /// strand in its lane, wandering on its own.
    fn paths(&self, t: f64, tall: f64) -> [[f64; CONTROLS]; STRAND_COUNT] {
        let mut course = [0.0; CONTROLS];
        for (point, (across, (high, low))) in course
            .iter_mut()
            .zip(ABSCISSAE.iter().zip(self.high.iter().zip(&self.low)))
        {
            let lift: f64 = COURSE.iter().map(|wave| wave.at(*across, t)).sum();
            *point = high + (low - high) * (1.0 + lift) * 0.5;
        }
        STRANDS.map(|strand| {
            let mut path = course;
            let points = path.iter_mut().zip(ABSCISSAE.iter().zip(&self.gather));
            for (point, (across, gather)) in points {
                let wander: f64 = strand.wander.iter().map(|wave| wave.at(*across, t)).sum();
                *point += (strand.lane + wander) * gather * tall;
            }
            path
        })
    }
}

/// How far each strand must be pushed down the text's shadow to hold its
/// light clear of the text, the paths as traced into `placed`: as far as the
/// column needing most needs, eased in as the need arises.
///
/// Per pixel of push a column moves by its lift and a path's slope there turns
/// by its tilt. A glow widens with its path's slope, but never by more than
/// the slope turns, so the push each column is owed is linear in its need and
/// is exact.
fn needed_pushes(
    columns: &[Column],
    placed: &[Placed],
    yields: &[Yield],
    clearance: &Clearance,
    tall: f64,
) -> [f64; STRAND_COUNT] {
    let last = placed.len().saturating_sub(1);
    let dip = f64::from(edge_dip(single(tall * TOP_BLEND)));
    let ease = PUSH_EASE * tall;
    let mut needs = [-ease; STRAND_COUNT];
    for index in clearance.columns.clone() {
        let (Some(column), Some(answer)) = (columns.get(index), yields.get(index)) else {
            continue;
        };
        let (before, after, run) = neighbours(index, last);
        let (was, here, next) = (placed[before].at, placed[index].at, placed[after].at);
        let flat = flat_rim(column, dip);
        for (strand_index, (strand, need)) in STRANDS.iter().zip(&mut needs).enumerate() {
            let at = f64::from(here[strand_index]);
            let slope = f64::from(next[strand_index] - was[strand_index]) / run;
            let rim = rim(strand, column.reach[strand_index], tall);
            let give = answer.lift - rim * mathf::fabs(answer.tilt);
            *need = mathf::fmax(*need, (clearance.below + flat - at) / answer.lift);
            *need = mathf::fmax(*need, (clearance.below + rim * widening(slope) - at) / give);
        }
    }
    needs.map(|need| f64::from(-smooth_min(single(-need), 0.0, single(ease))))
}

/// How far above the ribbon's highest level path the light of `column` is
/// kept from the text, in pixels, on a screen `tall` pixels high, its upper
/// edge dipping up to `dip` pixels above that path.
fn clear_reach(column: &Column, dip: f64, tall: f64) -> f64 {
    STRANDS
        .iter()
        .zip(column.reach)
        .map(|(strand, reach)| rim(strand, reach, tall))
        .fold(flat_rim(column, dip), mathf::fmax)
}

/// How far above a level path its strand's light reaches, in pixels, on a
/// screen `tall` pixels high: its glow drawn `reach` radii out, or the curtain
/// easing in above it; a slope widens both alike.
fn rim(strand: &Strand, reach: f32, tall: f64) -> f64 {
    strand.glow * tall * mathf::fmax(f64::from(reach), 2.0 * CORE)
}

/// How far above the ribbon's highest path the light of `column` is kept
/// from the text whatever the paths' slopes: its halo, as far as it shows
/// from an upper edge up to `dip` pixels higher still, and the least ease of
/// a curtain.
fn flat_rim(column: &Column, dip: f64) -> f64 {
    mathf::fmax(f64::from(column.halo_seen) + dip, f64::from(LEAST_EASE))
}

/// How far the ribbon's upper edge can stand above its highest path, in
/// pixels, for paths blended over `blend` pixels: each blend folding another
/// path in dips at most a quarter of `blend`.
fn edge_dip(blend: f32) -> f32 {
    let folds = u32::try_from(STRAND_COUNT.saturating_sub(1)).unwrap_or(u32::MAX);
    blend * 0.25 * single(f64::from(folds))
}

/// The most any strand's wandering carries it above the ribbon's course, and
/// the most beneath it, in screen heights, where the strands keep `gather` of
/// their lanes and their wandering.
fn wander_extent(gather: f64) -> (f64, f64) {
    STRANDS.iter().fold((0.0, 0.0), |(above, beneath), strand| {
        let wander: f64 = strand
            .wander
            .iter()
            .map(|wave| mathf::fabs(wave.amplitude))
            .sum();
        (
            mathf::fmax(above, (wander - strand.lane) * gather),
            mathf::fmax(beneath, (strand.lane + wander) * gather),
        )
    })
}

/// The sample columns either side of `index` a slope is taken across, the
/// last column being `last`, and how many pixels apart they stand.
fn neighbours(index: usize, last: usize) -> (usize, usize, f64) {
    let spacing = f64::from(PIXELS_PER_SAMPLE);
    let run = if index == 0 || index == last {
        spacing
    } else {
        2.0 * spacing
    };
    (index.saturating_sub(1), (index + 1).min(last), run)
}

/// How much a glow measured along the vertical widens on a path of `slope`.
fn widening(slope: f64) -> f64 {
    mathf::sqrt(1.0 + slope * slope)
}

/// Where along a path the screen stands `u` across its width.
fn along(u: f64) -> f64 {
    (u + OVERHANG) / (1.0 + 2.0 * OVERHANG)
}

/// The weight each control point of a Bézier curve takes at `t` along it.
fn bernstein(t: f64) -> [f64; CONTROLS] {
    let mut weights = [0.0; CONTROLS];
    weights[0] = 1.0;
    for degree in 1..CONTROLS {
        for point in (1..=degree).rev() {
            weights[point] = weights[point] * (1.0 - t) + weights[point - 1] * t;
        }
        weights[0] *= 1.0 - t;
    }
    weights
}

/// A path's height where a column's `basis` weighs its control `points`.
fn dot(basis: &[f32; CONTROLS], points: &[f64; CONTROLS]) -> f64 {
    basis
        .iter()
        .zip(points)
        .map(|(weight, point)| f64::from(*weight) * point)
        .sum()
}

/// `wave` at `t` seconds swept across `columns` sample columns of a
/// `width`-pixel screen, from the first.
fn swept(wave: Wave, t: f64, (width, columns): (u32, u32)) -> Phasor {
    let wide = wave.wavelength * f64::from(width.max(1));
    let spacing = f64::from(PIXELS_PER_SAMPLE);
    let step = if columns > 1 {
        TAU * spacing / wide
    } else {
        0.0
    };
    let start = TAU * (0.5 / wide - t / wave.period) + wave.phase;
    Phasor::new(wave.amplitude, start, step)
}

/// Sample `column`'s place across a `width`-pixel screen, in `0.0..1.0`: the
/// centre of the pixel it stands on.
fn sample_across(column: u32, width: u32) -> f64 {
    (f64::from(pixel_of(column)) + 0.5) / f64::from(width.max(1))
}

/// How much of its flare a strand shows where its bright point's run stands at
/// `sine`: all of it at the point, falling smoothly to none half a screen away.
fn point(sine: f64) -> f64 {
    let near = f64::midpoint(1.0, sine);
    near * near * near
}

/// What the sample column at `u` across the width holds still, on a screen
/// `tall` pixels high.
fn column_at(u: f64, tall: f64) -> Column {
    let halo = value_at(HALO, u);
    let fall = value_at(HALO_FALL, u) * tall;
    let mut column = Column {
        basis: bernstein(along(u)).map(single),
        halo: single(halo),
        halo_fall: (
            Fall::new(fall, halo, OUTER_CUT),
            Fall::new(tall * INWARD_FALL, halo, TERM_CUT),
        ),
        halo_seen: Fall::new(fall, halo, LEAST_SEEN).reach,
        ..Column::default()
    };
    for (index, strand) in STRANDS.iter().enumerate() {
        let light = value_at(strand.light, u);
        column.light[index] = single(light);
        column.reach[index] = single(strand_reach(light * QUIET_LIGHT + strand.flare));
        let curtain = value_at(strand.curtain, u);
        column.curtain[index] = single(curtain);
        let brightest = curtain * QUIET_LIGHT + strand.flare * CURTAIN_FLARE_SHARE;
        column.drape[index] = Fall::new(value_at(strand.drape, u) * tall, brightest, TERM_CUT);
    }
    column
}

/// How high and how low a placed sample column's light reaches, in pixels.
fn light_bounds(column: &Column, placed: &Placed) -> (f32, f32) {
    let mut high = placed.top - column.halo_fall.0.reach;
    let mut low = placed.top + column.halo_fall.1.reach;
    for index in 0..STRAND_COUNT {
        let (at, glow) = (placed.at[index], placed.glow[index]);
        let spread = glow * column.reach[index];
        high = high.min(at - spread.max(curtain_ease(glow * single(CORE))));
        low = low.max(at + spread).max(at + column.drape[index].reach);
    }
    (high, low)
}

/// The rows of `lit` beneath the clear space's `rows`, where the light shows
/// rather than being painted over with the sky.
fn beneath(lit: (u32, u32), rows: &Range<u32>) -> (u32, u32) {
    if rows.contains(&lit.0) {
        (rows.end.min(lit.1), lit.1)
    } else {
        lit
    }
}

/// The pixel rows a placed sample column's light reaches, blending into its
/// neighbours included, on a screen `height` rows high.
fn reached(column: &Column, placed: &Placed, height: u32) -> (u32, u32) {
    let (high, low) = light_bounds(column, placed);
    let margin = single(f64::from(PIXELS_PER_SAMPLE));
    (
        row_at(high - margin, height),
        row_at(low + margin, height).saturating_add(1).min(height),
    )
}

/// The entries of `all` at a gang's indices `at`, or `None` when one lies
/// past its end.
fn gang_of<T>(all: &[T], at: Lanes<usize>) -> Option<Lanes<&T>> {
    let [a, b, c, d] = at;
    Some([all.get(a)?, all.get(b)?, all.get(c)?, all.get(d)?])
}

/// Sum a gang of placed columns' light over sample `rows` into `sums`, one
/// entry a sample row, each column in its own lane.
///
/// A lane sums its column's terms in the order and arithmetic one column
/// summed alone would, so a column's light does not depend on its gang.
fn gather(
    columns: Lanes<&Column>,
    placed: Lanes<&Placed>,
    shape: &Shape,
    rows: Range<u32>,
    sums: &mut [Lanes<f32>],
) {
    if i32::try_from(sums.len()).is_err() {
        return;
    }
    let rows = Rows {
        start: i64::from(rows.start),
        count: sums.len(),
    };
    for index in 0..STRAND_COUNT {
        curtain(
            (
                placed.map(|placed| placed.curtain[index]),
                columns.map(|column| column.drape[index]),
            ),
            (
                placed.map(|placed| placed.at[index]),
                placed.map(|placed| placed.glow[index] * single(CORE)),
            ),
            rows,
            sums,
        );
    }
    glow_about(
        (
            columns.map(|column| column.halo),
            placed.map(|placed| placed.top),
        ),
        columns.map(|column| column.halo_fall),
        rows,
        sums,
    );
    let Ok(profile) = <&[f32; PROFILE_LEN]>::try_from(shape.profile.as_slice()) else {
        return;
    };
    for index in 0..STRAND_COUNT {
        strand(
            (
                placed.map(|placed| placed.light[index]),
                columns.map(|column| column.reach[index]),
            ),
            (
                placed.map(|placed| placed.at[index]),
                placed.map(|placed| placed.glow[index]),
            ),
            profile,
            rows,
            sums,
        );
    }
}

/// A lane's part of a run of sample rows, as slots among the run's sums: from
/// the first it holds up to the one past its last. An empty part is
/// [`Slots::NONE`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Slots {
    from: i32,
    to: i32,
}

impl Slots {
    const NONE: Self = Self { from: 0, to: 0 };

    fn is_empty(self) -> bool {
        self.from >= self.to
    }

    fn holds(self, slot: i32) -> bool {
        self.from <= slot && slot < self.to
    }

    /// The slots from the first any of `parts` holds to the last.
    fn spanning(parts: impl IntoIterator<Item = Self>) -> Self {
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .reduce(|span, part| Self {
                from: span.from.min(part.from),
                to: span.to.max(part.to),
            })
            .unwrap_or(Self::NONE)
    }

    /// The sums these slots name.
    fn of(self, sums: &mut [Lanes<f32>]) -> &mut [Lanes<f32>] {
        let slot = |at: i32| usize::try_from(at).unwrap_or(0);
        sums.get_mut(slot(self.from)..slot(self.to))
            .unwrap_or_default()
    }

    /// The slot numbers these slots run over.
    fn each(self) -> Range<i32> {
        self.from..self.to.max(self.from)
    }
}

/// A run of consecutive sample rows, numbered down the screen from the first
/// sample row: the one it starts at, and how many it holds.
///
/// Sample row `r` is centred `PIXELS_PER_SAMPLE · r + 0.5` pixels down, on
/// the pixel it stands on.
#[derive(Copy, Clone, Debug)]
struct Rows {
    start: i64,
    count: usize,
}

impl Rows {
    fn end(self) -> i64 {
        self.start
            .saturating_add(i64::try_from(self.count).unwrap_or(i64::MAX))
    }

    /// The first sample row centred beyond `limit` pixels down.
    fn first_beyond(limit: f32) -> i64 {
        whole(mathf::floor(Self::samples_to(limit))) + 1
    }

    /// The first sample row centred at `limit` pixels down or beyond it.
    fn first_from(limit: f32) -> i64 {
        whole(mathf::ceil(Self::samples_to(limit)))
    }

    /// How many samples down from the first sample row's centre `limit` lies.
    fn samples_to(limit: f32) -> f64 {
        (f64::from(limit) - 0.5) / f64::from(PIXELS_PER_SAMPLE)
    }

    /// The centre of sample row `row`, in pixels.
    fn centre(row: i64) -> f32 {
        single(whole_f64(row) * f64::from(PIXELS_PER_SAMPLE) + 0.5)
    }

    /// The part of the sample rows `range` this run holds.
    fn held(self, range: Range<i64>) -> Range<i64> {
        let start = range.start.max(self.start);
        start..range.end.min(self.end()).max(start)
    }

    /// Where sample row `row` sits among the run's sums: before the first
    /// slot, the first; past the last, the one past it.
    fn slot(self, row: i64) -> i32 {
        let count = i64::try_from(self.count).unwrap_or(i64::MAX);
        i32::try_from((row - self.start).clamp(0, count)).unwrap_or(i32::MAX)
    }

    /// The slots of the part of the sample rows `range` the run holds.
    fn slots(self, range: Range<i64>) -> Slots {
        let held = self.held(range);
        if held.is_empty() {
            return Slots::NONE;
        }
        Slots {
            from: self.slot(held.start),
            to: self.slot(held.end),
        }
    }

    /// The sample row at `slot` of the run.
    fn row(self, slot: i32) -> i64 {
        self.start + i64::from(slot)
    }
}

/// The centres of consecutive sample rows from `row` on.
fn centres(row: i64) -> impl Iterator<Item = f32> {
    let spacing = single(f64::from(PIXELS_PER_SAMPLE));
    successors(Some(Rows::centre(row)), move |centre| {
        Some(centre + spacing)
    })
}

/// Where one lane's curtain falls in a run: the rows above its path it eases
/// in over, those below it still easing, the plain fall beneath, and the
/// sample row its falloff steps down from.
#[derive(Copy, Clone, Debug)]
struct Hanging {
    above: Slots,
    easing: Slots,
    plain: Slots,
    below: i64,
}

impl Hanging {
    const NONE: Self = Self {
        above: Slots::NONE,
        easing: Slots::NONE,
        plain: Slots::NONE,
        below: 0,
    };
}

/// Add each lane's `term` to its sum where it is `lit`.
///
/// No sum is ever negative zero, so adding nought leaves an unlit lane's sum
/// exactly as it was.
fn add_where(sum: &mut Lanes<f32>, term: Lanes<f32>, lit: Lanes<bool>) {
    *sum = core::array::from_fn(|lane| sum[lane] + if lit[lane] { term[lane] } else { 0.0 });
}

/// A gang's curtains: each lane's `light` hanging from its `path`, eased in
/// about the path over its `core` and falling off down its drape until it
/// fades out.
///
/// The falloff always steps down from the first sample below the path, so a
/// sample's light does not depend on which rows were asked for.
fn curtain(
    (light, drape): (Lanes<f32>, Lanes<Fall>),
    (path, core): (Lanes<f32>, Lanes<f32>),
    rows: Rows,
    sums: &mut [Lanes<f32>],
) {
    let ease = core.map(curtain_ease);
    let mut hangs = [Hanging::NONE; GANG];
    let mut starts = [None; GANG];
    for lane in 0..GANG {
        if light[lane] <= 0.0 {
            continue;
        }
        let (path, ease, drape) = (path[lane], ease[lane], drape[lane]);
        let end = Rows::first_from(path + drape.reach);
        let below = Rows::first_beyond(path).min(end);
        let hanging = rows.held(below..end);
        let eased = Rows::first_from(path + ease)
            .max(hanging.start)
            .min(hanging.end);
        hangs[lane] = Hanging {
            above: rows.slots(Rows::first_beyond(path - ease)..below),
            easing: rows.slots(hanging.start..eased),
            plain: rows.slots(eased..hanging.end),
            below,
        };
        if !hanging.is_empty() {
            starts[lane] = Some((Rows::centre(below) - path, drape));
        }
    }
    let lit = Slots::spanning(
        hangs
            .iter()
            .flat_map(|hang| [hang.above, hang.easing, hang.plain]),
    );
    if lit.is_empty() {
        return;
    }
    let mut falls = Falls::from(starts);
    falls.skip(core::array::from_fn(|lane| {
        let behind = rows.row(lit.from) - hangs[lane].below;
        starts[lane].map_or(0, |_| behind.max(0))
    }));
    let begins = hangs.map(|hang| rows.slot(hang.below));
    // The rows any lane eases over take the edge; beneath them every lane
    // falls plainly, its falloff stepping unmasked once every lane's has
    // begun.
    let edged = Slots::spanning(hangs.iter().flat_map(|hang| [hang.above, hang.easing]))
        .to
        .clamp(lit.from, lit.to);
    let begun = hangs
        .iter()
        .zip(begins)
        .filter(|(hang, _)| !hang.plain.is_empty())
        .map(|(_, begins)| begins)
        .max()
        .unwrap_or(edged)
        .clamp(edged, lit.to);
    let easing = Slots {
        from: lit.from,
        to: edged,
    };
    for ((slot, sum), centre) in easing
        .each()
        .zip(easing.of(sums))
        .zip(centres(rows.row(lit.from)))
    {
        let value = falls.values();
        let term = core::array::from_fn(|lane| {
            let (hang, light) = (hangs[lane], light[lane]);
            let edge = edge(centre - path[lane], ease[lane]);
            if hang.above.holds(slot) {
                light * edge
            } else if hang.easing.holds(slot) {
                light * value[lane] * edge
            } else {
                light * value[lane]
            }
        });
        let lit = hangs.map(|hang| {
            hang.above.holds(slot) || hang.easing.holds(slot) || hang.plain.holds(slot)
        });
        add_where(sum, term, lit);
        falls.advance_where(begins.map(|begins| slot >= begins));
    }
    let starting = Slots {
        from: edged,
        to: begun,
    };
    for (slot, sum) in starting.each().zip(starting.of(sums)) {
        let value = falls.values();
        let term = core::array::from_fn(|lane| light[lane] * value[lane]);
        add_where(sum, term, hangs.map(|hang| hang.plain.holds(slot)));
        falls.advance_where(begins.map(|begins| slot >= begins));
    }
    // Every lane's plain fall has begun by here, so only its end masks it.
    let ends = hangs.map(|hang| hang.plain.to);
    let falling = Slots {
        from: begun,
        to: lit.to,
    };
    for (slot, sum) in falling.each().zip(falling.of(sums)) {
        let value = falls.values();
        let term = core::array::from_fn(|lane| light[lane] * value[lane]);
        add_where(sum, term, ends.map(|end| slot < end));
        falls.advance();
    }
}

/// How far either side of its path a curtain eases in, for a strand whose
/// bright core is `core` pixels in radius.
fn curtain_ease(core: f32) -> f32 {
    (2.0 * core).max(LEAST_EASE)
}

/// A gang's glows: each lane's `light` about its `line`, falling off upward
/// by the first of its `falls` and downward by the second: the rows centred
/// above the line take the one, the rest the other.
///
/// Each side steps out from the sample nearest the line, so a sample's light
/// does not depend on which rows were asked for.
fn glow_about(
    (light, line): (Lanes<f32>, Lanes<f32>),
    falls: Lanes<(Fall, Fall)>,
    rows: Rows,
    sums: &mut [Lanes<f32>],
) {
    let mut splits = [0; GANG];
    let mut upward = [Slots::NONE; GANG];
    let mut downward = [Slots::NONE; GANG];
    let mut ups = [None; GANG];
    let mut downs = [None; GANG];
    for lane in 0..GANG {
        if light[lane] <= 0.0 {
            continue;
        }
        let ((above, below), line) = (falls[lane], line[lane]);
        let split = Rows::first_from(line);
        splits[lane] = split;
        upward[lane] = rows.slots(Rows::first_beyond(line - above.reach)..split);
        downward[lane] = rows.slots(split..Rows::first_from(line + below.reach));
        if !upward[lane].is_empty() {
            ups[lane] = Some((line - Rows::centre(split - 1), above));
        }
        if !downward[lane].is_empty() {
            downs[lane] = Some((Rows::centre(split) - line, below));
        }
    }
    let rising = Slots::spanning(upward);
    if !rising.is_empty() {
        // Stepping upward, the rows beneath the run come first.
        let first = rows.row(rising.to - 1);
        let mut up = Falls::from(ups);
        up.skip(core::array::from_fn(|lane| {
            let behind = splits[lane] - 1 - first;
            ups[lane].map_or(0, |_| behind.max(0))
        }));
        let nearest = splits.map(|split| rows.slot(split - 1));
        for (slot, sum) in rising.each().rev().zip(rising.of(sums).iter_mut().rev()) {
            let value = up.values();
            let term = core::array::from_fn(|lane| light[lane] * value[lane]);
            add_where(sum, term, upward.map(|part| part.holds(slot)));
            up.advance_where(nearest.map(|nearest| slot <= nearest));
        }
    }
    let falling = Slots::spanning(downward);
    if !falling.is_empty() {
        let first = rows.row(falling.from);
        let mut down = Falls::from(downs);
        down.skip(core::array::from_fn(|lane| {
            let behind = first - splits[lane];
            downs[lane].map_or(0, |_| behind.max(0))
        }));
        let begins = splits.map(|split| rows.slot(split));
        for (slot, sum) in falling.each().zip(falling.of(sums)) {
            let value = down.values();
            let term = core::array::from_fn(|lane| light[lane] * value[lane]);
            add_where(sum, term, downward.map(|part| part.holds(slot)));
            down.advance_where(begins.map(|begins| slot >= begins));
        }
    }
}

/// A gang of strands: each lane's `light` about its `path`, drawn `reach`
/// glow radii out, its `glow` radius measured along the vertical.
fn strand(
    (light, reach): (Lanes<f32>, Lanes<f32>),
    (path, glow): (Lanes<f32>, Lanes<f32>),
    profile: &[f32; PROFILE_LEN],
    rows: Rows,
    sums: &mut [Lanes<f32>],
) {
    let mut drawn = [Slots::NONE; GANG];
    let mut steps = [0.0; GANG];
    for lane in 0..GANG {
        if light[lane] <= 0.0 || glow[lane] <= 0.0 || reach[lane] <= 0.0 {
            continue;
        }
        let extent = glow[lane] * reach[lane];
        drawn[lane] = rows
            .slots(Rows::first_beyond(path[lane] - extent)..Rows::first_from(path[lane] + extent));
        steps[lane] = f32::from(PROFILE_STEPS) / glow[lane];
    }
    let span = Slots::spanning(drawn);
    // Each row's distance from its own exact centre, so a row sums the same
    // light wherever the run asked for it begins.
    for ((slot, sum), centre) in span
        .each()
        .zip(span.of(sums))
        .zip(centres(rows.row(span.from)))
    {
        let term = core::array::from_fn(|lane| {
            let step = table_index((centre - path[lane]).abs() * steps[lane]).min(PROFILE_LEN - 1);
            light[lane] * profile[step]
        });
        add_where(sum, term, drawn.map(|part| part.holds(slot)));
    }
}

/// The ordered dither's biases spread across the lanes, for each of the eight
/// rows and eight columns the pattern repeats over.
const DITHER_LANES: [[u64; 8]; 8] = {
    let mut table = [[0; 8]; 8];
    let mut row = 0u32;
    while row < 8 {
        let dither = DitherRow::at(row);
        let mut column = 0u32;
        while column < 8 {
            table[row as usize][column as usize] = dither.bias(column) as u64 * LANE_ONES;
            column += 1;
        }
        row += 1;
    }
    table
};

/// The toning table entry `exposure` falls in.
fn tone_index(exposure: f32) -> usize {
    let knee = f32::from(KNEE);
    let fine = exposure.clamp(0.0, knee) * f32::from(FINE);
    let coarse = (exposure - knee).max(0.0) * f32::from(COARSE);
    table_index(fine + coarse).min(TONE_LEN - 1)
}

/// The toning table's entry `index`: the ember's colour at the exposure the
/// entry stands for, as 8.8 fixed-point channels in dithering lanes.
fn tone_entry(index: usize) -> u64 {
    if index == 0 {
        return 0;
    }
    let knee = usize::from(KNEE) * usize::from(FINE);
    let middle = |steps: usize| mathf::real(steps) + 0.5;
    let exposure = if index < knee {
        middle(index) / f64::from(FINE)
    } else {
        f64::from(KNEE) + middle(index - knee) / f64::from(COARSE)
    };
    let luma = EMBER_TOP * (1.0 - mathf::exp(-exposure));
    let mut lanes = 0;
    for (channel, stations) in EMBER_CHANNELS.iter().enumerate() {
        let value = mathf::clamp(along_curve(stations, luma), 0.0, 254.99);
        let fixed = u64::try_from(mathf::round_i32(value * 256.0)).unwrap_or(0);
        lanes |= fixed << (16 * channel);
    }
    lanes
}

/// The strand cross-section `step` profile steps from its path: a bright
/// core within a wider glow.
fn profile_at(step: usize) -> f32 {
    let distance = mathf::real(step) / f64::from(PROFILE_STEPS);
    let core = distance / CORE;
    single(mathf::exp(-core * core) + GLOW_SHARE * mathf::exp(-distance * distance))
}

/// How far a strand as bright as `light` is drawn, in glow radii: where its
/// glow falls below one term's cut, never beyond the profile table.
fn strand_reach(light: f64) -> f64 {
    let peak = light * GLOW_SHARE;
    if peak <= TERM_CUT {
        return 0.0;
    }
    mathf::fmin(
        mathf::sqrt(mathf::ln(peak / TERM_CUT)),
        f64::from(STRAND_RADII),
    )
}

/// A gang's falloffs, each lane's `(1 + x)·e^−x` for `x` its distance over
/// its length: flat where it starts, so a glow meets whatever it grows from
/// without a crease, and exponential beyond.
///
/// Every lane steps a sample at a time, exactly as a run holding the rows
/// stepped over would have, so the light it gives a row does not depend on
/// where a run began.
#[derive(Copy, Clone, Debug)]
struct Falls {
    x: Lanes<f32>,
    dx: Lanes<f32>,
    decay: Lanes<f32>,
    step: Lanes<f32>,
}

impl Falls {
    /// Each lane's falloff `distance` pixels along its fall; a lane with
    /// none gives nought however far it steps.
    fn from(starts: Lanes<Option<(f32, Fall)>>) -> Self {
        let lanes: Lanes<[f32; 4]> = core::array::from_fn(|lane| {
            starts[lane].map_or([0.0; 4], |(distance, fall)| {
                let length = f64::from(fall.length);
                let x = f64::from(distance) / length;
                [
                    single(x),
                    single(f64::from(PIXELS_PER_SAMPLE) / length),
                    single(mathf::exp(-x)),
                    fall.step,
                ]
            })
        });
        Self {
            x: lanes.map(|lane| lane[0]),
            dx: lanes.map(|lane| lane[1]),
            decay: lanes.map(|lane| lane[2]),
            step: lanes.map(|lane| lane[3]),
        }
    }

    /// Each lane's light where its falloff stands.
    fn values(&self) -> Lanes<f32> {
        core::array::from_fn(|lane| (1.0 + self.x[lane]) * self.decay[lane])
    }

    /// Every lane a sample on.
    fn advance(&mut self) {
        self.advance_where([true; GANG]);
    }

    /// The lanes `stepping` names a sample on, the rest where they stand.
    ///
    /// No `x` is ever negative zero, so stepping by nought and decaying by
    /// one leave a lane exactly where it was.
    fn advance_where(&mut self, stepping: Lanes<bool>) {
        self.x = core::array::from_fn(|lane| {
            self.x[lane] + if stepping[lane] { self.dx[lane] } else { 0.0 }
        });
        self.decay = core::array::from_fn(|lane| {
            self.decay[lane] * if stepping[lane] { self.step[lane] } else { 1.0 }
        });
    }

    /// Step each lane on its `count` of samples.
    fn skip(&mut self, counts: Lanes<i64>) {
        let most = counts.iter().copied().max().unwrap_or(0);
        for done in 0..most {
            self.advance_where(counts.map(|count| done < count));
        }
    }
}

/// How many lengths on a falloff of peak `light` stays below `cut`: the root
/// of `(1 + x)·e^−x = cut / light`, from above.
///
/// The root is where `x = b + ln(1 + x)` for `b = ln(light / cut)`. Since
/// `ln(1 + x) ≤ √x`, it lies below `b + ½ + √(b + ¼)`; stepping that bound
/// through the equation descends towards the root without passing it, so
/// every step is still a reach the light has fallen below `cut` by.
fn falloff_reach(light: f64, cut: f64) -> f64 {
    if light <= cut {
        return 0.0;
    }
    let base = mathf::ln(light / cut);
    let mut x = base + 0.5 + mathf::sqrt(base + 0.25);
    for _ in 0..4 {
        x = base + mathf::ln(1.0 + x);
    }
    x
}

/// A smooth step from nothing to all across `soft` either side of zero.
fn edge(offset: f32, soft: f32) -> f32 {
    mathf::smoothstepf(offset / (2.0 * soft) + 0.5)
}

/// The lesser of `a` and `b`, blended over `blend` where they near each other.
fn smooth_min(a: f32, b: f32, blend: f32) -> f32 {
    if blend <= 0.0 {
        return a.min(b);
    }
    let h = (blend - (a - b).abs()).max(0.0) / blend;
    a.min(b) - h * h * blend * 0.25
}

/// The curve through `stations` at `u`, never going below nothing.
fn value_at(stations: Stations, u: f64) -> f64 {
    mathf::fmax(along_curve(stations, u), 0.0)
}

/// The curve through `stations` at `x`, which beyond them holds the end
/// values.
fn along_curve(stations: &[Station], x: f64) -> f64 {
    let (Some(first), Some(last)) = (stations.first(), stations.last()) else {
        return 0.0;
    };
    if x <= first.at {
        return first.value;
    }
    let Some([from, to]) = stations.array_windows::<2>().find(|[_, to]| x < to.at) else {
        return last.value;
    };
    let width = to.at - from.at;
    let t = (x - from.at) / width;
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * from.value
        + (t3 - 2.0 * t2 + t) * width * from.slope
        + (-2.0 * t3 + 3.0 * t2) * to.value
        + (t3 - t2) * width * to.slope
}

/// `range` widened to take in `more`, or `more` itself where there is none.
fn widened(range: Option<Range<u32>>, more: Range<u32>) -> Range<u32> {
    range.map_or(more.clone(), |range| {
        range.start.min(more.start)..range.end.max(more.end)
    })
}

/// `area` held to a `size` screen.
fn on_screen(area: Rect, (width, height): (u32, u32)) -> Rect {
    area.intersection(&Rect::new(0, 0, width, height))
}

/// The rectangle of `columns` by `rows`.
fn rect(columns: Range<u32>, rows: Range<u32>) -> Rect {
    Rect::new(
        i32::try_from(columns.start).unwrap_or(i32::MAX),
        i32::try_from(rows.start).unwrap_or(i32::MAX),
        columns.end.saturating_sub(columns.start),
        rows.end.saturating_sub(rows.start),
    )
}

/// The indices `columns` names.
fn index_range(columns: Range<u32>) -> Range<usize> {
    index_of(columns.start)..index_of(columns.end)
}

/// The pixel sample `sample` stands on.
fn pixel_of(sample: u32) -> u32 {
    sample.saturating_mul(PIXELS_PER_SAMPLE)
}

/// A whole number held in a float, as an integer; beyond `i32` it saturates.
fn whole(value: f64) -> i64 {
    i64::from(mathf::round_i32(value))
}

/// A sample row as a float; beyond `i32` it saturates.
fn whole_f64(row: i64) -> f64 {
    f64::from(i32::try_from(row).unwrap_or(if row < 0 { i32::MIN } else { i32::MAX }))
}

/// A screen coordinate as an index; every one is far inside `usize`.
fn index_of(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// The row a height of `at` pixels falls in, held to a `height`-row screen.
fn row_at(at: f32, height: u32) -> u32 {
    let row = mathf::clamp(mathf::floor(f64::from(at)), 0.0, f64::from(height));
    u32::try_from(mathf::round_i32(row)).unwrap_or(0)
}

/// A non-negative position in a table, rounded down.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "every caller passes a non-negative, finite position and clamps the \
              index into a table far shorter than `u32`; the cast saturates \
              rather than wrapping, and a 32-bit one is the cheaper"
)]
fn table_index(position: f32) -> usize {
    usize::try_from(position as u32).unwrap_or(usize::MAX)
}

#[cfg(test)]
#[path = "light_tests.rs"]
mod tests;
