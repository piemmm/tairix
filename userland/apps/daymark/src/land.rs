//! The land: a headland over a cove, laid out as the desktop's default wallpaper has it,
//! its height worked out anywhere and kept over a square.
//!
//! Metres, `x` to the right and `y` up as the wallpaper looks, `z` towards whoever looks
//! at it, and the sea level at nought.

use alloc::vec::Vec;

use tairix_noise::{cells2, fbm2, noise2, ridged2, smoothstep};
use tairix_parallel::{for_each_band, JobRunner};
use tairix_util::fallible;
use tairix_util::mathf::{self, clamp, fmax, fmin, hypot, real, sqrt};
use tairix_util::space::Vec3;

use crate::Refused;

/// The side of the square the land is kept over.
pub const SIDE: f64 = 1024.0;

/// The square's corner to the left and farthest away.
pub const CORNER: (f64, f64) = (-360.0, -820.0);

/// Where the tower stands, and how high its ground is.
pub const TOWER: (f64, f64) = (81.0, -400.0);
/// The same.
pub const TOWER_GROUND: f64 = 40.0;
/// How far round the tower the ground is levelled.
pub const APRON: f64 = 8.5;

/// The depth the sea bed lies at far from land.
const DEEP: f64 = 40.0;

type Place = (f64, f64);

/// The water's edge: along the beach from its far end to the spit at its near one, and then
/// round the island by the rocks and back.
const COAST: [Place; 42] = [
    (88.0, -327.0),
    (104.0, -321.5),
    (122.4, -303.0),
    (121.7, -273.5),
    (116.2, -247.3),
    (106.2, -228.3),
    (91.5, -210.5),
    (76.0, -198.0),
    (67.0, -192.0),
    (76.0, -186.5),
    (92.0, -182.0),
    (112.0, -174.0),
    (150.0, -158.0),
    (205.0, -140.0),
    (280.0, -128.0),
    (360.0, -140.0),
    (440.0, -175.0),
    (510.0, -235.0),
    (555.0, -310.0),
    (570.0, -400.0),
    (550.0, -490.0),
    (500.0, -560.0),
    (430.0, -610.0),
    (350.0, -630.0),
    (270.0, -606.0),
    (205.0, -565.0),
    (150.0, -536.0),
    (95.0, -516.0),
    (40.0, -506.0),
    (-15.0, -500.0),
    (-60.0, -486.0),
    (-92.0, -468.0),
    (-106.0, -450.0),
    (-92.0, -434.0),
    (-62.0, -420.0),
    (-32.0, -404.0),
    (0.0, -386.0),
    (20.0, -373.0),
    (36.0, -360.0),
    (52.0, -347.0),
    (66.0, -337.0),
    (77.0, -331.0),
];

/// How many of the coast's points are the beach's.
const STRAND: usize = 11;

/// The sand's edge inland, where the ground begins to climb, from its near end back to its
/// far one.
const BANK: [Place; 11] = [
    (99.0, -188.0),
    (97.0, -200.0),
    (107.4, -210.4),
    (119.0, -222.5),
    (133.0, -241.0),
    (142.3, -259.0),
    (143.0, -276.0),
    (138.5, -291.0),
    (129.0, -308.0),
    (110.0, -326.0),
    (92.0, -331.5),
];

/// Places whose height the wallpaper shows, and it: what the ground passes near.
const HEIGHTS: [(f64, f64, f64); 31] = [
    (81.0, -400.0, 37.0),
    (44.0, -440.0, 33.0),
    (0.0, -448.0, 28.5),
    (-37.0, -455.0, 21.0),
    (-78.0, -453.0, 11.0),
    (48.0, -376.0, 28.0),
    (84.0, -362.0, 29.5),
    (108.0, -352.0, 30.0),
    (116.0, -378.0, 36.5),
    (140.0, -356.0, 34.5),
    (162.0, -336.0, 32.5),
    (186.0, -316.0, 30.0),
    (212.0, -290.0, 26.5),
    (228.0, -262.0, 24.0),
    (150.0, -318.0, 26.0),
    (178.0, -284.0, 24.0),
    (172.0, -246.0, 19.0),
    (150.0, -200.0, 15.0),
    (182.0, -440.0, 33.0),
    (218.0, -378.0, 34.0),
    (250.0, -445.0, 40.0),
    (300.0, -450.0, 58.0),
    (276.0, -345.0, 41.0),
    (330.0, -380.0, 58.0),
    (240.0, -215.0, 25.0),
    (330.0, -260.0, 46.0),
    (420.0, -330.0, 62.0),
    (390.0, -470.0, 70.0),
    (480.0, -420.0, 48.0),
    (300.0, -560.0, 42.0),
    (180.0, -510.0, 31.0),
];

/// How far a place whose height is known is felt, and the square of how many times as far
/// its bell is nothing beside the rest.
const FELT: f64 = 40.0;
const BELL: f64 = 20.0;

/// The mounds and folds on it: from one end of the crest to the other, how far down its
/// sides go and how high it stands.
const MOUNDS: [(Line, f64, f64); 17] = [
    // The knoll the tower crowns.
    (Line::new((72.0, -403.0), (94.0, -397.0)), 40.0, 5.5),
    // The mound across the saddle from it, its face broken by rock.
    (Line::new((158.0, -384.0), (226.0, -414.0)), 27.0, 11.0),
    // Folds running down from the hill behind.
    (Line::new((206.0, -352.0), (300.0, -404.0)), 20.0, 8.0),
    (Line::new((190.0, -306.0), (292.0, -352.0)), 18.0, 7.5),
    (Line::new((186.0, -262.0), (282.0, -300.0)), 17.0, 7.0),
    (Line::new((156.0, -222.0), (236.0, -250.0)), 17.0, 6.0),
    (Line::new((128.0, -192.0), (182.0, -190.0)), 19.0, 8.0),
    // Along the headland to its point.
    (Line::new((34.0, -432.0), (54.0, -426.0)), 21.0, 3.2),
    (Line::new((-8.0, -440.0), (12.0, -434.0)), 20.0, 2.6),
    (Line::new((-46.0, -453.0), (-28.0, -448.0)), 17.0, 2.2),
    (Line::new((-76.0, -454.0), (-64.0, -452.0)), 14.0, 1.8),
    (Line::new((58.0, -384.0), (62.0, -380.0)), 13.0, 3.2),
    (Line::new((30.0, -398.0), (38.0, -394.0)), 13.0, 3.0),
    // Hummocks over the cove.
    (Line::new((112.0, -352.0), (120.0, -346.0)), 12.0, 3.4),
    (Line::new((138.0, -334.0), (146.0, -328.0)), 13.0, 3.2),
    (Line::new((166.0, -300.0), (174.0, -294.0)), 13.0, 2.8),
    (Line::new((108.0, -448.0), (128.0, -452.0)), 20.0, 4.0),
];

/// Where rock breaks through the turf, how far about and how thick.
pub(crate) const OUTCROPS: [(f64, f64, f64, f64); 16] = [
    (148.0, -371.0, 8.0, 1.0),
    (163.0, -378.0, 7.0, 1.0),
    (178.0, -389.0, 6.0, 0.8),
    (201.0, -345.0, 6.0, 0.8),
    (238.0, -371.0, 6.0, 0.7),
    (218.0, -304.0, 7.0, 0.8),
    (247.0, -322.0, 6.0, 0.7),
    (205.0, -268.0, 6.0, 0.7),
    (152.0, -327.0, 4.0, 0.9),
    (255.0, -418.0, 7.0, 0.7),
    (283.0, -432.0, 6.0, 0.7),
    (168.0, -232.0, 9.0, 0.9),
    (150.0, -246.0, 6.0, 0.8),
    (20.0, -420.0, 6.0, 0.6),
    (-34.0, -441.0, 6.0, 0.7),
    (120.0, -476.0, 7.0, 0.7),
];

/// The road from the tower inland, and how high each place on it lies: down the hillside no
/// steeper than a cart could be driven, and level across.
pub const ROAD: [(f64, f64, f64); 13] = [
    (90.0, -397.0, 40.0),
    (101.0, -388.0, 39.0),
    (115.0, -377.0, 37.5),
    (131.0, -366.0, 35.9),
    (147.0, -354.0, 34.2),
    (163.0, -341.0, 32.4),
    (180.0, -327.0, 30.5),
    (197.0, -311.0, 28.6),
    (211.0, -292.0, 26.7),
    (223.0, -271.0, 24.9),
    (243.0, -251.0, 24.2),
    (285.0, -236.0, 26.6),
    (330.0, -228.0, 30.0),
];

/// Half the road's width, and how steeply the ground is cut and banked beside it and how
/// far.
pub(crate) const ROAD_HALF: f64 = 2.2;
const CUT: f64 = 0.55;
const BANKED: f64 = 9.0;

/// Where a curve through four numbers is, the share `t` of the way from the second to the
/// third: Catmull and Rom's.
fn rounded([before, from, to, after]: [f64; 4], t: f64) -> f64 {
    let bent = 2.0 * before - 5.0 * from + 4.0 * to - after;
    let turned = 3.0 * from - before - 3.0 * to + after;
    0.5 * (2.0 * from + (to - before) * t + (bent + turned * t) * t * t)
}

/// A line from one place to another.
#[derive(Copy, Clone)]
struct Line {
    from: Place,
    to: Place,
    by: Place,
    /// One over the square of its length, and how far across it goes for each metre away.
    part: f64,
    lean: f64,
}

impl Line {
    const fn new(from: Place, to: Place) -> Self {
        let (dx, dz) = (to.0 - from.0, to.1 - from.1);
        Self {
            from,
            to,
            by: (dx, dz),
            part: 1.0 / (dx * dx + dz * dz),
            lean: dx / dz,
        }
    }

    /// The square of how far `at` is from it, and how far along it that is.
    fn near(&self, at: Place) -> (f64, f64) {
        let (x, z) = (at.0 - self.from.0, at.1 - self.from.1);
        let along = clamp((x * self.by.0 + z * self.by.1) * self.part, 0.0, 1.0);
        let (x, z) = (x - along * self.by.0, z - along * self.by.1);
        (x * x + z * z, along)
    }
}

/// How far inside the closed `line` a place is, outside it below nought.
fn inside(line: &[Line], at: Place) -> f64 {
    let (mut nearest, mut within) = (f64::INFINITY, false);
    for side in line {
        nearest = fmin(nearest, side.near(at).0);
        let passes = (side.from.1 > at.1) != (side.to.1 > at.1);
        if passes && at.0 < side.from.0 + (at.1 - side.from.1) * side.lean {
            within = !within;
        }
    }
    let nearest = sqrt(nearest);
    if within {
        nearest
    } else {
        -nearest
    }
}

/// `corners` closed and its turns rounded, a few lines to each.
fn smoothed(corners: &[Place]) -> Result<Vec<Line>, Refused> {
    const ROUND: usize = 4;
    let (mut places, mut line) = (Vec::new(), Vec::new());
    let count = corners.len() * ROUND;
    if !fallible::reserve(&mut places, count) || !fallible::reserve(&mut line, count) {
        return Err(Refused::Memory);
    }
    for at in 0..corners.len() {
        let four = [0, 1, 2, 3].map(|by| corners[(at + by) % corners.len()]);
        places.extend((0..ROUND).map(|step| {
            let t = mathf::share(step, ROUND);
            (
                rounded(four.map(|at| at.0), t),
                rounded(four.map(|at| at.1), t),
            )
        }));
    }
    // Each ends at the very place the next starts, so none slips between them.
    let next = places.iter().cycle().skip(1);
    line.extend(
        places
            .iter()
            .zip(next)
            .map(|(&from, &to)| Line::new(from, to)),
    );
    Ok(line)
}

/// The metres between places the coast's distance is kept at, and the road's.
const CELL: f64 = 4.0;

/// How far from the road's middle the ground is moved for it at all.
const MOVED: f64 = ROAD_HALF + BANKED;

/// Where the water, the sand and the road run.
struct Plan {
    /// How far inland each place of a coarse grid is, past the water's edge below nought;
    /// and how far from the road.
    side: usize,
    inland: Vec<f32>,
    off: Vec<f32>,
    /// Round the sand.
    sand: Vec<Line>,
    /// Along the road, each line with the height it starts at and how far it climbs.
    road: Vec<(Line, f64, f64)>,
}

impl Plan {
    fn new(runner: &dyn JobRunner) -> Result<Self, Refused> {
        const BENDS: usize = 6;
        let coast = smoothed(&COAST)?;
        let mut round = Vec::new();
        if !fallible::reserve(&mut round, STRAND + BANK.len()) {
            return Err(Refused::Memory);
        }
        round.extend_from_slice(&COAST[..STRAND]);
        round.extend_from_slice(&BANK);
        let mut road = Vec::new();
        if !fallible::reserve(&mut road, ROAD.len() * BENDS) {
            return Err(Refused::Memory);
        }
        for at in 0..ROAD.len() - 1 {
            let last = ROAD.len() - 1;
            let four = [at.saturating_sub(1), at, at + 1, (at + 2).min(last)].map(|at| ROAD[at]);
            let place = |step: usize| {
                let t = mathf::share(step, BENDS);
                [
                    rounded(four.map(|at| at.0), t),
                    rounded(four.map(|at| at.1), t),
                    rounded(four.map(|at| at.2), t),
                ]
            };
            road.extend((0..BENDS).map(|step| {
                let ([ax, az, low], [bx, bz, high]) = (place(step), place(step + 1));
                (Line::new((ax, az), (bx, bz)), low, high - low)
            }));
        }
        let side = mathf::round_i32(SIDE / CELL).unsigned_abs() as usize + 1;
        let kept = |of: &(dyn Fn(Place) -> f64 + Sync)| {
            let mut kept = fallible::filled(side * side, 0.0f32).ok_or(Refused::Memory)?;
            for_each_band(runner, &mut kept, (0, side), &|row, kept| {
                let z = CORNER.1 + CELL * real(row);
                for (column, held) in kept.iter_mut().enumerate() {
                    *held = mathf::single(of((CORNER.0 + CELL * real(column), z)));
                }
            });
            Ok::<_, Refused>(kept)
        };
        Ok(Self {
            side,
            inland: kept(&|at| inside(&coast, at))?,
            off: kept(&|at| nearest(&road, at).0)?,
            sand: smoothed(&round)?,
            road,
        })
    }

    /// What a grid kept of the plan holds at a place.
    fn kept(&self, grid: &[f32], (x, z): Place) -> f64 {
        let place = ((x - CORNER.0) / CELL, (z - CORNER.1) / CELL);
        read(grid, self.side, place)
    }

    /// How far inland a place is.
    fn inland(&self, at: Place) -> f64 {
        self.kept(&self.inland, at)
    }

    /// How far inside the sand a place is, and past [`FAR`] from it no less far than that.
    fn sand(&self, at: Place) -> f64 {
        let off = |at: f64, from: f64, to: f64| fmax(from - at, at - to);
        let past = fmax(off(at.0, 60.0, 146.0), off(at.1, -335.0, -178.0));
        if past > FAR {
            return -FAR;
        }
        inside(&self.sand, at)
    }

    /// How far a place is from the middle of the road, and how high the road is there, where
    /// the ground is moved for it at all.
    fn road(&self, at: Place) -> Option<(f64, f64)> {
        // What the grid tells of a distance is no more than a cell out.
        if self.kept(&self.off, at) > MOVED + CELL {
            return None;
        }
        Some(nearest(&self.road, at)).filter(|&(far, _)| far < MOVED)
    }
}

/// How far a place is from the nearest line of `road`, and how high that is there.
fn nearest(road: &[(Line, f64, f64)], at: Place) -> (f64, f64) {
    let (square, high) = road
        .iter()
        .map(|(line, low, climb)| {
            let (square, along) = line.near(at);
            (square, low + climb * along)
        })
        .fold((f64::INFINITY, 0.0), |held, next| {
            if next.0 < held.0 {
                next
            } else {
                held
            }
        });
    (sqrt(square), high)
}

/// How far from the sand anything is the beach's.
const FAR: f64 = 70.0;

/// What `grid`, `side` a side, holds at `(across, down)`, between the four nearest.
fn read(grid: &[f32], side: usize, (across, down): Place) -> f64 {
    let most = real(side.saturating_sub(2));
    let place = |at: f64| {
        let at = clamp(at, 0.0, most + 1.0);
        let whole = mathf::round_i32(fmin(mathf::floor(at), most)).unsigned_abs() as usize;
        (whole, at - real(whole))
    };
    let ((x, fx), (z, fz)) = (place(across), place(down));
    let at = |dx: usize, dz: usize| {
        grid.get((z + dz) * side + x + dx)
            .map_or(0.0, |&held| f64::from(held))
    };
    mathf::bilinear([at(0, 0), at(1, 0), at(0, 1), at(1, 1)], (fx, fz))
}

/// The ground above the cliffs: the lie of it, its mounds and folds, and the tussocks.
fn rolling(at: Place) -> f64 {
    let (x, z) = at;
    let (mut sum, mut weight) = (0.0, 0.0);
    for &(at_x, at_z, height) in &HEIGHTS {
        let (dx, dz) = (x - at_x, z - at_z);
        let square = (dx * dx + dz * dz) * (1.0 / (FELT * FELT));
        // It falls off as a bell near and never quite to nothing, so every place has a
        // nearest that says.
        let bell = if square < BELL {
            mathf::exp(-square)
        } else {
            0.0
        };
        let felt = bell + 0.004 / (1.0 + square * sqrt(square));
        sum += height * felt;
        weight += felt;
    }
    let mut ground = sum / weight;
    for &(crest, wide, high) in &MOUNDS {
        let (square, _) = crest.near(at);
        if square < wide * wide {
            let round = 1.0 - square / (wide * wide);
            ground += high * round * round;
        }
    }
    let swell = 1.6 * noise2(x / 41.0, z / 41.0, 11) + 1.3 * noise2(x / 19.0, z / 19.0, 13);
    // Tussocks lie over the way the wind has them.
    let (along, over) = (x + 0.55 * z, z - 0.55 * x);
    let tufts =
        0.20 * noise2(along / 2.6, over / 6.5, 15) + 0.10 * noise2(along / 1.7, over / 2.9, 16);
    ground + swell + tufts
}

/// The slabs a rock face is broken into, each leaning its own way, as metres out of it.
fn slabs((x, z): Place) -> f64 {
    let bent = 1.8 * noise2(x / 11.0, z / 11.0, 33);
    // They lie across the coast, long one way and thin the other.
    let (along, over) = (0.82 * x - 0.57 * z + bent, 0.57 * x + 0.82 * z + bent);
    let slab = cells2(along / 4.6, over / 9.5, 35, 0.9);
    let own = f64::from(slab.id & 0xff) / 255.0;
    let lean = slab.toward.x * (0.9 + own) - slab.toward.z * (own - 0.5) * 1.6;
    let crack = 1.0 - smoothstep(0.0, 0.16, slab.wall());
    let rough = ridged2(x / 5.0, z / 5.0, 39, 3);
    2.6 * (own - 0.5) + 1.7 * lean - 1.5 * crack + 1.1 * (rough - 0.5)
}

/// The land's height at a place, below nought under the sea.
fn height(plan: &Plan, at: Place) -> f64 {
    let (x, z) = at;
    let sand = plan.sand(at);
    // The beach's own ground and what climbs from it, against the rocks' everywhere else.
    let strand = 1.0 - smoothstep(14.0, 34.0, -sand);
    let rock = 1.0 - strand;
    let wander = |seed| noise2(x / 23.0, z / 23.0, seed) + 0.5 * noise2(x / 9.0, z / 9.0, seed + 1);
    let bent = (x + 6.0 * rock * wander(21), z + 6.0 * rock * wander(23));
    let bays = ridged2(x / 34.0, z / 34.0, 31, 3);
    let edge = plan.inland(bent) + rock * 15.0 * (bays - 0.44);
    let shelf = plan.inland(at);
    // The sea's floor has neither.
    let (top, broken) = if edge > 0.0 || shelf > 0.0 {
        (rolling(at), slabs(at))
    } else {
        (0.0, 0.0)
    };
    let cliff = if edge > 0.0 {
        // A face of bare rock, then turf easing back to the ground above.
        let face = top * (0.42 + 0.14 * noise2(x / 41.0, z / 41.0, 41));
        let wide = 13.0 + 4.0 * noise2(x / 29.0, z / 29.0, 43);
        let rise = clamp(edge / wide, 0.0, 1.0);
        let back = 1.0 - clamp((edge - 0.55 * wide) / (38.0 + 0.45 * top), 0.0, 1.0);
        let stands =
            face * (1.0 - (1.0 - rise) * (1.0 - rise)) + (top - face) * (1.0 - back * back);
        let shows = 1.0 - smoothstep(0.8, 1.5, edge / wide);
        stands + broken * shows * smoothstep(0.0, 3.0, stands)
    } else {
        let fall = -edge;
        -(0.42 * fmin(fall, 16.0) + 0.17 * clamp(fall - 16.0, 0.0, 200.0))
    };

    let beach = if strand <= 0.0 {
        0.0
    } else if shelf > 0.0 {
        let dry = 0.062 * fmin(shelf, 30.0) + 0.05 * noise2(x / 5.0, z / 5.0, 45);
        let up = -sand + 1.6 * noise2(x / 6.5, z / 6.5, 47);
        if up > 0.0 {
            // A bank of turf and rock at the sand's edge, more of it rock at either end.
            let stony = stony(at);
            let bank = 3.6 + 4.4 * stony;
            let slope = bank * smoothstep(0.0, 6.5, up) + 0.58 * fmax(up - 3.0, 0.0);
            let slope = slope
                + 0.8
                    * broken
                    * stony
                    * smoothstep(0.5, 3.0, up)
                    * (1.0 - smoothstep(8.0, 15.0, up));
            dry + fmin(slope, fmax(top - dry, 0.0))
        } else {
            dry
        }
    } else {
        let fall = -shelf;
        let ripple = 0.16 * noise2(x / 6.0, z / 6.0, 49) * smoothstep(3.0, 14.0, fall);
        -(0.048 * fmin(fall, 58.0) + 0.19 * clamp(fall - 58.0, 0.0, 190.0)) - ripple
    };
    let ground = cliff * rock + beach * strand;
    fmax(graded(plan, at, ground), -DEEP)
}

/// How much of the bank behind the sand at a place is rock.
fn stony((x, z): Place) -> f64 {
    let ends = smoothstep(-233.0, -212.0, z) + 1.0 - smoothstep(-322.0, -304.0, z);
    let here = smoothstep(0.05, 0.35, noise2(x / 13.0, z / 13.0, 53));
    clamp(ends + 0.75 * here, 0.0, 1.0)
}

/// `ground` cut and banked to the road, and to the levelled ground about the tower.
fn graded(plan: &Plan, at: Place, ground: f64) -> f64 {
    if ground < 2.0 {
        return ground;
    }
    let level = |ground: f64, (far, high): (f64, f64)| {
        // Only what is close by is moved: the hillside goes on below as it was.
        let moved = 1.0 - smoothstep(2.5, BANKED, far);
        let cut = clamp(ground, high - CUT * far, high + CUT * far);
        ground + (cut - ground) * moved
    };
    let about = fmax(hypot(at.0 - TOWER.0, at.1 - TOWER.1) - APRON, 0.0);
    let ground = level(ground, (about, TOWER_GROUND));
    plan.road(at).map_or(ground, |(far, high)| {
        level(ground, (fmax(far - ROAD_HALF, 0.0), high))
    })
}

/// How much of the ground at a place is bare rock standing through it.
fn outcrop((x, z): Place) -> f64 {
    let ragged = 1.0 + 0.5 * noise2(x / 3.5, z / 3.5, 61);
    OUTCROPS
        .iter()
        .map(|&(at_x, at_z, wide, thick)| {
            // Drawn out along the slope, as the beds under it lie.
            let (dx, dz) = (x - at_x, z - at_z);
            let far = hypot(0.62 * (dx - 0.4 * dz), 1.5 * (dz + 0.4 * dx)) / wide;
            thick * (1.0 - smoothstep(0.35, 0.95, far * ragged))
        })
        .fold(0.0, fmax)
}

/// What covers a place: each a share of it, and the rest grass.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Cover {
    /// Bare rock.
    pub rock: f64,
    /// Sand.
    pub sand: f64,
    /// The road's worn ground.
    pub road: f64,
}

/// The land, kept over its square.
#[derive(Debug)]
pub struct Land {
    side: usize,
    heights: Vec<f32>,
    covers: Vec<[u8; 3]>,
}

impl Land {
    /// The land over [`SIDE`], kept at `side` places a side.
    ///
    /// # Errors
    ///
    /// [`Refused::Memory`] where there is no room for it.
    pub fn new(side: usize, runner: &dyn JobRunner) -> Result<Self, Refused> {
        let plan = Plan::new(runner)?;
        let mut heights = fallible::filled(side * side, 0.0f32).ok_or(Refused::Memory)?;
        let cell = SIDE / real(side);
        let along = |at: usize, corner: f64| corner + cell * (real(at) + 0.5);
        for_each_band(runner, &mut heights, (0, side), &|row, heights| {
            let z = along(row, CORNER.1);
            for (column, held) in heights.iter_mut().enumerate() {
                *held = mathf::single(height(&plan, (along(column, CORNER.0), z)));
            }
        });
        let mut land = Self {
            side,
            heights,
            covers: Vec::new(),
        };
        let mut covers = fallible::filled(side * side, [0; 3]).ok_or(Refused::Memory)?;
        for_each_band(runner, &mut covers, (0, side), &|row, covers| {
            let z = along(row, CORNER.1);
            for (column, held) in covers.iter_mut().enumerate() {
                let at = (along(column, CORNER.0), z);
                let height = f64::from(land.heights[row * side + column]);
                let facing = land.facing((column, row));
                let Cover { rock, sand, road } = covered(&plan, at, (height, facing));
                *held = [rock, sand, road].map(mathf::byte);
            }
        });
        land.covers = covers;
        Ok(land)
    }

    /// How many places a side it is kept at.
    #[must_use]
    pub const fn side(&self) -> usize {
        self.side
    }

    /// The metres from one place it is kept at to the next.
    #[must_use]
    pub fn cell(&self) -> f64 {
        SIDE / real(self.side)
    }

    /// Its heights, a row after another from [`CORNER`].
    #[must_use]
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// What covers each place it is kept at: rock, sand and road.
    #[must_use]
    pub fn covers(&self) -> &[[u8; 3]] {
        &self.covers
    }

    /// Its height at `(x, z)`: past its square, its edge's.
    #[must_use]
    pub fn height(&self, (x, z): Place) -> f64 {
        let cell = self.cell();
        let place = |at: f64, corner: f64| (at - corner) / cell - 0.5;
        let at = (place(x, CORNER.0), place(z, CORNER.1));
        read(&self.heights, self.side, at)
    }

    /// The place kept nearest `(x, z)`.
    #[must_use]
    pub fn nearest(&self, (x, z): Place) -> (usize, usize) {
        let cell = self.cell();
        let place = |at: f64, corner: f64| {
            let at = mathf::round_i32((at - corner) / cell - 0.5);
            usize::try_from(at).unwrap_or(0).min(self.side - 1)
        };
        (place(x, CORNER.0), place(z, CORNER.1))
    }

    /// Which way the ground at the place kept at `(column, row)` faces.
    #[must_use]
    pub fn facing(&self, (column, row): (usize, usize)) -> Vec3 {
        let last = self.side - 1;
        let at = |column: usize, row: usize| f64::from(self.heights[row * self.side + column]);
        let (left, right) = (column.saturating_sub(1), (column + 1).min(last));
        let (back, front) = (row.saturating_sub(1), (row + 1).min(last));
        let slope = |low: f64, high: f64, steps: usize| (high - low) / (self.cell() * real(steps));
        let across = slope(at(left, row), at(right, row), right - left);
        let away = slope(at(column, back), at(column, front), front - back);
        Vec3::new(-across, 1.0, -away).normalized()
    }

    /// What covers the place kept at `(column, row)`.
    #[must_use]
    pub fn cover(&self, (column, row): (usize, usize)) -> Cover {
        let [rock, sand, road] =
            self.covers[row * self.side + column].map(|share| f64::from(share) / 255.0);
        Cover { rock, sand, road }
    }
}

/// What covers the ground at a place of `height` that faces `facing`.
fn covered(plan: &Plan, at: Place, (height, facing): (f64, Vec3)) -> Cover {
    let (x, z) = at;
    let ragged = noise2(x / 5.0, z / 5.0, 71) + 0.6 * noise2(x / 1.9, z / 1.9, 72);
    let sandy = plan.sand(at);
    let (sand, rock);
    if height < 0.4 {
        // Under the sea all is sand but near the rocks and in patches of weed.
        let weed = smoothstep(0.18, 0.34, fbm2(x / 24.0, z / 11.0, 73, (3, 0.5, 2.0)));
        let weed = weed * smoothstep(1.1, 2.4, -height);
        let off = smoothstep(4.0, 30.0, -plan.inland(at)) + smoothstep(-26.0, -6.0, sandy);
        sand = clamp(fmin(off, 1.0) - weed, 0.0, 1.0);
        rock = 1.0 - fmax(sand, weed);
    } else {
        let blown = smoothstep(-1.6, 0.8, sandy + 0.8 * ragged);
        let near = 1.0 - smoothstep(26.0, 40.0, -sandy);
        // Over the beach turf holds a slope the sea has never cut.
        let held = near * smoothstep(7.0, 12.0, -sandy);
        let steep = 1.0 - smoothstep(0.60, 0.75, facing.y + 0.05 * ragged + 0.30 * held);
        let bare = 1.0 - smoothstep(4.5, 9.0, height + 1.2 * ragged);
        let stands = smoothstep(0.3, 0.62, outcrop(at) + 0.12 * ragged);
        // Sand lies only where it would not slide.
        sand = blown * smoothstep(0.86, 0.95, facing.y);
        let bank = near * smoothstep(-0.5, 1.5, -sandy) * (1.0 - smoothstep(5.0, 9.0, -sandy));
        let bank = bank * stony(at);
        rock = fmax(fmax(steep, bare * (1.0 - near)), fmax(stands, bank)) * (1.0 - sand);
    }
    let worn =
        |far: f64, wide: f64| 1.0 - smoothstep(0.86 * wide, 1.12 * wide, far + 0.28 * ragged);
    let road = if height > 4.0 {
        let apron = hypot(x - TOWER.0, z - TOWER.1) - 5.4;
        let road = plan.road(at);
        fmax(
            road.map_or(0.0, |(far, _)| worn(far, ROAD_HALF)),
            worn(fmax(apron, 0.0), 2.2),
        )
    } else {
        0.0
    };
    Cover {
        rock: rock * (1.0 - road),
        sand,
        road,
    }
}

#[cfg(test)]
#[path = "land_tests.rs"]
mod tests;
