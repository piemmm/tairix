//! The shapes' pictures held to what Vulkan defines for their draws, a line's
//! pixels the same as a rectangle's and as walked from one end, and each way a
//! device might misread a draw told by one.

use alloc::vec;

use super::*;
use crate::render::picture::Subject;
use crate::render::rules::{covered, every_pixel, floor, found, hold, index, number, CENTRE};
use crate::render::small::{SIDE, UNMEASURED};
use crate::tests::expected;

/// What a device might misread of a draw.
#[derive(Clone, Copy, Debug, Default)]
struct Misread {
    /// What does not vary taken from a shape's last corner.
    by_last: bool,
    /// A strip or fan carried on past its restart.
    carried_on: bool,
    /// A fan's shapes taking what does not vary from its middle.
    by_middle: bool,
}

/// The corners `numbers` name, in the order each shape of `topology` they make
/// runs through them, and which of them what does not vary is taken from.
fn made(topology: Topology, numbers: &[u32], misread: Misread) -> Vec<(Vec<u32>, u32)> {
    let shapes: Vec<(Vec<u32>, usize)> = match topology {
        Topology::Points => numbers.iter().map(|&at| (vec![at], 0)).collect(),
        Topology::Lines => numbers
            .as_chunks::<2>()
            .0
            .iter()
            .map(|of| (of.to_vec(), 0))
            .collect(),
        Topology::LineStrip => numbers.windows(2).map(|of| (of.to_vec(), 0)).collect(),
        Topology::Triangles => numbers
            .as_chunks::<3>()
            .0
            .iter()
            .map(|of| (of.to_vec(), 0))
            .collect(),
        Topology::TriangleStrip => numbers
            .windows(3)
            .enumerate()
            .map(|(at, of)| match at % 2 {
                0 => (of.to_vec(), 0),
                _ => (vec![of[0], of[2], of[1]], 0),
            })
            .collect(),
        Topology::TriangleFan => numbers[1..]
            .windows(2)
            .map(|of| {
                (
                    vec![numbers[0], of[0], of[1]],
                    usize::from(!misread.by_middle),
                )
            })
            .collect(),
    };
    shapes
        .into_iter()
        .map(|(corners, flat)| {
            let last = corners.iter().max().copied().unwrap_or_default();
            let flat = if misread.by_last { last } else { corners[flat] };
            (corners, flat)
        })
        .collect()
}

/// The pixels of a line along an axis from `from` to `to`, `width` wide, walked:
/// each whose diamond it leaves, and as many beside it.
fn walked(from: [f32; 2], to: [f32; 2], width: u16) -> Vec<(u16, u16)> {
    let along = usize::from(from[0].to_bits() == to[0].to_bits());
    let across = 1 - along;
    let row = from[across].floor();
    let reach = 0.5 - (from[across] - row - 0.5).abs();
    let ends = [from[along].min(to[along]), from[along].max(to[along])];
    let beside = f32::from(width / 2);
    let mut pixels = Vec::new();
    for at in 0..SIDE {
        let middle = f32::from(at) + 0.5;
        let entered = ends[0] < middle + reach && ends[1] > middle - reach;
        if !entered || (to[along] - middle).abs() < reach {
            continue;
        }
        for other in 0..SIDE {
            if (f32::from(other) - row).abs() <= beside {
                pixels.push(if along == 0 { (at, other) } else { (other, at) });
            }
        }
    }
    pixels.sort_unstable();
    pixels
}

/// The pixels of that line as a rectangle.
fn boxed(from: [f32; 2], to: [f32; 2], width: u16) -> Vec<(u16, u16)> {
    let mut rect = [from[0], from[1], to[0] - from[0], to[1] - from[1]];
    let across = usize::from(from[1].to_bits() == to[1].to_bits());
    rect[across] -= f32::from(width) / 2.0;
    rect[across + 2] = f32::from(width);
    let mut pixels = covered(SIDE, rect, CENTRE);
    pixels.sort_unstable();
    pixels
}

/// The pixels a shape of `corners` covers, its lines `width` wide, and whether
/// they run clockwise.
fn covers(corners: &[[f32; 2]], width: u16) -> (Vec<(u16, u16)>, bool) {
    match *corners {
        [at] => (
            covered(SIDE, [at[0] - 0.5, at[1] - 0.5, 1.0, 1.0], CENTRE),
            true,
        ),
        [from, to] => {
            let pixels = walked(from, to, width);
            assert_eq!(pixels, boxed(from, to, width), "{from:?} to {to:?}");
            (pixels, true)
        }
        [a, b, c] => {
            let turn = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
                (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
            };
            let way = turn(a, b, c);
            let inside = |&(x, y): &(u16, u16)| {
                let at = [f32::from(x) + 0.5, f32::from(y) + 0.5];
                let sides = [turn(a, b, at), turn(b, c, at), turn(c, a, at)];
                assert!(sides.iter().all(|side| side.abs() > 0.1), "on an edge");
                sides.iter().all(|side| side * way > 0.0)
            };
            (every_pixel(SIDE).filter(inside).collect(), way > 0.0)
        }
        _ => panic!("no shape"),
    }
}

/// A picture of what is measured.
struct Canvas(Vec<[u32; 4]>);

impl Canvas {
    fn new() -> Self {
        Self(vec![UNMEASURED; usize::from(SIDE) * usize::from(SIDE)])
    }

    /// Draw the shapes `numbers` make as instance `instance`, corner by corner
    /// where `placed` says.
    fn draw(
        &mut self,
        (topology, width): (Topology, u16),
        (numbers, instance): (&[u32], u32),
        placed: impl Fn(u32) -> [f32; 2],
        misread: Misread,
    ) {
        let [left, top] = corner(instance);
        for (corners, flat) in made(topology, numbers, misread) {
            let at: Vec<[f32; 2]> = corners
                .iter()
                .map(|&at| {
                    let [x, y] = placed(at);
                    [left + x, top + y]
                })
                .collect();
            let (pixels, clockwise) = covers(&at, width);
            assert!(!pixels.is_empty(), "{topology:?} covers nothing");
            for pixel in pixels {
                self.0[index(SIDE, pixel)] = [flat, instance, u32::from(clockwise), 1];
            }
        }
    }
}

/// Every shape, by the rules.
fn shapes(misread: Misread) -> Canvas {
    let mut canvas = Canvas::new();
    for (at, shape) in (0..).zip(&SHAPES) {
        let corners: Vec<[f32; 2]> = shape.first.iter().chain(shape.second).copied().collect();
        let [forwards, backwards] = starts(at);
        let last = shape.count() - 1;
        for (way, (format, copies)) in (0..).zip(WAYS) {
            // Forwards by count, and the last first by index.
            let number = |at: u32| match format {
                None => forwards + at,
                Some(_) => backwards + last - at,
            };
            let placed = |number: u32| match format {
                None => corners[(number - forwards) as usize],
                Some(_) => corners[(backwards + last - number) as usize],
            };
            let all: Vec<u32> = (0..=last).map(number).collect();
            let (first, second) = all.split_at(shape.first.len());
            let parts: Vec<&[u32]> = match (restarts(shape.topology), format) {
                (false, _) => vec![&all],
                (true, None) => vec![first],
                (true, Some(_)) if misread.carried_on => vec![&all],
                (true, Some(_)) => vec![first, second],
            };
            for copy in 0..copies {
                for part in &parts {
                    let of = (*part, instance(at, way, copy));
                    canvas.draw((shape.topology, 1), of, placed, misread);
                }
            }
        }
    }
    canvas
}

/// The lines of `widths`, by the rules.
fn lines(widths: [u16; 3]) -> Canvas {
    let mut canvas = Canvas::new();
    let numbers: Vec<u32> = (0..count(&LINES)).collect();
    for (at, width) in (LINED..).zip(widths) {
        let placed = |number: u32| LINES[number as usize];
        canvas.draw(
            (Topology::Lines, width),
            (&numbers, at),
            placed,
            Misread::default(),
        );
    }
    canvas
}

/// What a device might misread of a triangle it cuts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cuts {
    /// Kept where it is nearer than what is seen, or farther.
    Nearer,
    Farther,
    /// A corner behind the eye taken for one as far before it.
    Mirrored,
    /// Dropped with any corner behind the eye.
    Dropped,
    /// What varies found as though every corner were as far away.
    Straight,
    /// What does not vary taken from its last corner.
    ByLast,
}

/// The triangles cut, by the rules: a pixel is made of so much of each corner,
/// all of them above nought where it is covered, so its place is theirs weighed
/// by how far from the eye each is.
fn cut_by(misread: Option<Cuts>) -> Canvas {
    let is = |cuts| misread == Some(cuts);
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let mut canvas = Canvas::new();
    for (at, (corners, given)) in (0u16..).zip(REACHING) {
        let away = corners.map(|corner| {
            if is(Cuts::Mirrored) {
                corner[3].abs()
            } else {
                corner[3]
            }
        });
        if is(Cuts::Dropped) && away.iter().any(|&away| away < 0.0) {
            continue;
        }
        let place = |of: usize| {
            let [x, y, ..] = corners[of];
            [x * away[of], y * away[of], away[of]]
        };
        let sides = [
            cross(place(1), place(2)),
            cross(place(2), place(0)),
            cross(place(0), place(1)),
        ];
        let turned = dot(place(0), sides[0]);
        let shares = sides.map(|side| side.map(|of| of / turned));
        // How near and how far, over the pixels as each corner's share is.
        let near: [f32; 3] = core::array::from_fn(|axis| {
            (0..3)
                .map(|of| shares[of][axis] * corners[of][2] * away[of])
                .sum()
        });
        let far = [-near[0], -near[1], 1.0 - near[2]];
        let bounds = [shares[0], shares[1], shares[2], near, far];
        let first = 3 * u32::from(at);
        for (x, y) in every_pixel(CELL) {
            let centre = [f32::from(x) + 0.5, f32::from(y) + 0.5, 1.0];
            let past = bounds.map(|bound| dot(bound, centre) / bound[0].hypot(bound[1]));
            let outside: Vec<usize> = (0..5)
                .filter(|&of| past[of] < 0.0)
                .filter(|&of| !(of == 3 && is(Cuts::Nearer) || of == 4 && is(Cuts::Farther)))
                .collect();
            if misread.is_none() {
                let least = past
                    .iter()
                    .fold(f32::MAX, |least, past| least.min(past.abs()));
                let clear = match *outside {
                    [] => least,
                    [one] => past[one].abs(),
                    _ => 1.0,
                };
                assert!(clear > 0.2, "triangle {at} is cut {clear} from {x}, {y}");
            }
            if !outside.is_empty() {
                continue;
            }
            let own = shares.map(|share| dot(share, centre));
            let weighed = if is(Cuts::Straight) {
                let own: [f32; 3] = core::array::from_fn(|of| own[of] * away[of]);
                dot(own, given)
            } else {
                dot(own, given) / own.iter().sum::<f32>()
            };
            // One misread may be read near a whole number, or below nought.
            let whole = |value: f32| match misread {
                None => number(floor(value)),
                Some(_) => number(value.floor().clamp(0.0, 99.0)),
            };
            let pixel = (at % CELLS * CELL + x, at / CELLS * CELL + y);
            canvas.0[index(SIDE, pixel)] = [
                whole(weighed),
                whole(dot(near, centre) * DEPTHS),
                first + if is(Cuts::ByLast) { 2 } else { 0 },
                u32::from(turned > 0.0),
            ];
        }
    }
    canvas
}

#[test]
fn a_cut_misread_is_told() {
    let right = cut_by(None).0;
    for misread in [
        Cuts::Nearer,
        Cuts::Farther,
        Cuts::Mirrored,
        Cuts::Dropped,
        Cuts::Straight,
        Cuts::ByLast,
    ] {
        assert_ne!(cut_by(Some(misread)).0, right, "{misread:?}");
    }
    for at in 0..CELLS * CELLS {
        let drawn = every_pixel(CELL).filter(|&(x, y)| {
            let pixel = (at % CELLS * CELL + x, at / CELLS * CELL + y);
            right[index(SIDE, pixel)] != UNMEASURED
        });
        assert!(
            (8..64).contains(&drawn.count()),
            "triangle {at} is cut to some of its pixels"
        );
    }
}

#[test]
fn each_shape_covers_what_vulkan_defines() {
    let pictures = expected().render.expect("drawn").pictures;
    let rules = core::iter::once((SHAPED, shapes(Misread::default())))
        .chain(WIDTHS.map(|(name, widths)| (name, lines(widths))))
        .chain([(CUT, cut_by(None))]);
    let mut seen = Vec::new();
    for (name, rules) in rules {
        let rules = bytes_of(rules.0.as_flattened());
        hold(found(&pictures, Subject::Named(name)), rules);
        seen.push(name);
    }
    assert_eq!(seen, PICTURES);
}

#[test]
fn a_draw_misread_is_told_by_its_shapes() {
    let right = shapes(Misread::default()).0;
    let as_asked = Misread::default();
    for misread in [
        Misread {
            by_last: true,
            ..as_asked
        },
        Misread {
            by_middle: true,
            ..as_asked
        },
    ] {
        assert_ne!(shapes(misread).0, right, "{misread:?}");
    }
    // No two instances, and no corner and the one indexed for it, are alike.
    let mut instances: Vec<u32> = right.iter().map(|held| held[1]).collect();
    instances.sort_unstable();
    instances.dedup();
    let drawn: u32 = count(&SHAPES) * WAYS.iter().map(|&(_, copies)| copies).sum::<u32>();
    assert_eq!(count(&instances), drawn + 1, "each instance and the ground");
}
