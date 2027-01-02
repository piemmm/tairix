//! The mesh path covers what the centre-sampled converter covers, owns a
//! shared edge once, orders depth, interpolates in perspective, and is total
//! for any vertices.

use alloc::vec;
use alloc::vec::Vec;

use tairix_fuzzseed::Prng;

use super::*;
use crate::depth::CompareOp;
use crate::scan::{Coverage, FillRule, ScanScratch};

const WIDTH: u32 = 48;
const HEIGHT: u32 = 40;

fn vertex(x: i32, y: i32, depth: u32) -> MeshVertex {
    MeshVertex {
        x,
        y,
        depth: Depth(depth),
    }
}

fn buffer() -> DepthBuffer {
    let mut depth = DepthBuffer::new();
    assert!(depth.reset(WIDTH, HEIGHT));
    depth
}

/// How many times each pixel is handed to a shade, row-major.
fn visits(triangles: &[Triangle], test: DepthTest, rows_per_band: u32) -> Vec<u32> {
    let mut depth = buffer();
    let mut counts = vec![0u32; (WIDTH * HEIGHT) as usize];
    for mut band in depth.bands_mut(rows_per_band) {
        for triangle in triangles {
            triangle.fill(&mut band, test, EdgeRecord::Skip, |fragment| {
                counts[(fragment.y * WIDTH + fragment.x) as usize] += 1;
                true
            });
        }
    }
    counts
}

/// The pixels the centre-sampled converter covers for `polygon`.
fn centre_coverage(polygon: &[(i32, i32)]) -> Vec<u32> {
    let mut scratch = ScanScratch::new();
    let mut covered = vec![0u32; (WIDTH * HEIGHT) as usize];
    let Some(mut rows) = scratch.coverage_rows(
        core::slice::from_ref(&polygon),
        256,
        FillRule::NonZero,
        Coverage::Centre,
    ) else {
        return covered;
    };
    let mut row = vec![0u8; WIDTH as usize];
    for y in 0..HEIGHT {
        rows.row(y, 0, &mut row);
        for (x, &cover) in row.iter().enumerate() {
            covered[(y * WIDTH) as usize + x] = u32::from(cover == u8::MAX);
        }
    }
    covered
}

fn random_vertex(rng: &mut Prng) -> MeshVertex {
    let span = |rng: &mut Prng, pixels: u32| {
        i32::try_from(rng.next_u32() % (pixels * 256 + 1024)).expect("small") - 512
    };
    vertex(
        span(rng, WIDTH),
        span(rng, HEIGHT),
        1 + rng.next_u32() % 1_000_000,
    )
}

#[test]
fn a_triangle_covers_exactly_the_centres_the_converter_covers() {
    let mut rng = Prng::new(0x7121_0001);
    let mut compared = 0;
    for _ in 0..400 {
        let corners = [
            random_vertex(&mut rng),
            random_vertex(&mut rng),
            random_vertex(&mut rng),
        ];
        let Some(triangle) = Triangle::new(corners) else {
            continue;
        };
        let polygon: Vec<(i32, i32)> = corners.iter().map(|v| (v.x, v.y)).collect();
        assert_eq!(
            visits(core::slice::from_ref(&triangle), DepthTest::OPAQUE, HEIGHT),
            centre_coverage(&polygon),
            "{corners:?}"
        );
        compared += 1;
    }
    assert!(compared > 300, "the sweep met real triangles");
}

#[test]
fn triangles_sharing_edges_cover_every_centre_once() {
    const SIDE: u32 = 6;
    let mut rng = Prng::new(0x7121_0002);
    let step = (WIDTH.min(HEIGHT) * 256) / SIDE;
    let mut lattice = Vec::new();
    for row in 0..=SIDE {
        for column in 0..=SIDE {
            let jitter = |rng: &mut Prng, at: u32, on_rim: bool| {
                let base = i32::try_from(at * step).expect("small");
                if on_rim {
                    base
                } else {
                    base + i32::try_from(rng.next_u32() % 400).expect("small") - 200
                }
            };
            let rim = row == 0 || column == 0 || row == SIDE || column == SIDE;
            lattice.push(vertex(
                jitter(&mut rng, column, rim),
                jitter(&mut rng, row, rim),
                1000,
            ));
        }
    }
    let at = |row: u32, column: u32| lattice[(row * (SIDE + 1) + column) as usize];
    let mut triangles = Vec::new();
    for row in 0..SIDE {
        for column in 0..SIDE {
            let (a, b, c, d) = (
                at(row, column),
                at(row, column + 1),
                at(row + 1, column + 1),
                at(row + 1, column),
            );
            triangles.extend(Triangle::new([a, b, c]));
            triangles.extend(Triangle::new([a, c, d]));
        }
    }
    let counts = visits(
        &triangles,
        DepthTest {
            compare: CompareOp::Always,
            write: false,
        },
        5,
    );
    assert!(counts.iter().all(|&c| c <= 1), "a centre was owned twice");
    let side = i32::try_from(SIDE * step).expect("small");
    let outline = [(0, 0), (side, 0), (side, side), (0, side)];
    assert_eq!(counts, centre_coverage(&outline), "the mesh has a crack");
}

#[test]
fn a_stepped_crossing_is_the_computed_one() {
    let mut rng = Prng::new(0x7121_0003);
    for _ in 0..2000 {
        let pick = |rng: &mut Prng| i64::from(rng.next_u32() % (1 << 24)) - (1 << 23);
        let Some(edge) = edge_between(
            (pick(&mut rng), pick(&mut rng)),
            (pick(&mut rng), pick(&mut rng)),
        ) else {
            continue;
        };
        let first = first_centre_from(edge.top);
        let mut y = first * UNIT + UNIT / 2;
        let mut walk = EdgeWalk::at(&edge, y);
        for _ in 0..64 {
            if y >= edge.bottom {
                break;
            }
            assert_eq!(walk.x(), edge.x_at(y), "{edge:?} at {y}");
            walk.advance();
            y += UNIT;
        }
    }
}

#[test]
fn an_edges_half_plane_is_its_rounded_crossing_and_the_tie_rule() {
    let mut rng = Prng::new(0x7121_0010);
    for _ in 0..4000 {
        let pick =
            |rng: &mut Prng, bits: u32| i64::from(rng.next_u32() % (1 << bits)) - (1 << (bits - 1));
        let bits = 4 + rng.next_u32() % 25;
        let Some(edge) = edge_between(
            (pick(&mut rng, bits), pick(&mut rng, bits)),
            (pick(&mut rng, bits), pick(&mut rng, bits)),
        ) else {
            continue;
        };
        let (past, short) = (edge.at_or_past(), edge.at_or_past().complement());
        for _ in 0..8 {
            let y = edge.top + i64::from(rng.next_u32()) % (edge.bottom - edge.top);
            let crossing = edge.x_at(y);
            for x in crossing - 3..=crossing + 3 {
                assert_eq!(past.at(x, y) >= 0, x >= crossing, "{edge:?} at ({x}, {y})");
                assert_eq!(short.at(x, y) >= 0, x < crossing, "{edge:?} at ({x}, {y})");
            }
        }
    }
}

/// The centres each of `triangles` covers, a count a pixel, as the block
/// evaluator finds them at `sample` of `lattice`.
fn blocked(triangles: &[Triangle], lattice: Lattice, sample: usize) -> Vec<u32> {
    let mut counts = vec![0u32; (WIDTH * HEIGHT) as usize];
    for triangle in triangles {
        for top in (0..HEIGHT).step_by(BLOCK as usize) {
            for left in (0..WIDTH).step_by(BLOCK as usize) {
                let mask = triangle.footprint().block((left, top), lattice)[sample];
                for bit in 0..64 {
                    let (x, y) = (left + bit % BLOCK, top + bit / BLOCK);
                    if mask & (1 << bit) != 0 && x < WIDTH && y < HEIGHT {
                        counts[(y * WIDTH + x) as usize] += 1;
                    }
                }
            }
        }
    }
    counts
}

const NO_DEPTH: DepthTest = DepthTest {
    compare: CompareOp::Always,
    write: false,
};

#[test]
fn the_block_evaluator_and_one_sample_cover_what_the_row_walker_fills() {
    let mut rng = Prng::new(0x7121_0011);
    let mut compared = 0;
    for _ in 0..400 {
        let corners = [
            random_vertex(&mut rng),
            random_vertex(&mut rng),
            random_vertex(&mut rng),
        ];
        let Some(triangle) = Triangle::new(corners) else {
            continue;
        };
        let filled = visits(core::slice::from_ref(&triangle), NO_DEPTH, HEIGHT);
        assert_eq!(
            blocked(core::slice::from_ref(&triangle), Lattice::Centre, 0),
            filled,
            "{corners:?}"
        );
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let centre = |at: u32| {
                    i32::try_from(at).expect("small") * MESH_SUB_UNITS + MESH_SUB_UNITS / 2
                };
                assert_eq!(
                    u32::from(triangle.footprint().covers(centre(x), centre(y))),
                    filled[(y * WIDTH + x) as usize],
                    "{corners:?} at ({x}, {y})"
                );
            }
        }
        compared += 1;
    }
    assert!(compared > 300, "the sweep met real triangles");
}

#[test]
fn each_of_four_samples_is_the_centre_of_the_triangle_moved_onto_it() {
    let mut rng = Prng::new(0x7121_0012);
    for _ in 0..300 {
        let corners = [
            random_vertex(&mut rng),
            random_vertex(&mut rng),
            random_vertex(&mut rng),
        ];
        let Some(triangle) = Triangle::new(corners) else {
            continue;
        };
        for (sample, &(dx, dy)) in Lattice::Four.samples().iter().enumerate() {
            let (shift_x, shift_y) = (MESH_SUB_UNITS / 2 - dx, MESH_SUB_UNITS / 2 - dy);
            let moved = corners.map(|v| vertex(v.x + shift_x, v.y + shift_y, v.depth.0));
            let expected = Triangle::new(moved).map_or_else(
                || vec![0; (WIDTH * HEIGHT) as usize],
                |t| visits(&[t], NO_DEPTH, HEIGHT),
            );
            assert_eq!(
                blocked(core::slice::from_ref(&triangle), Lattice::Four, sample),
                expected,
                "{corners:?} at sample {sample}"
            );
        }
    }
}

#[test]
fn a_mesh_owns_every_sample_of_four_once() {
    const SIDE: u32 = 5;
    let mut rng = Prng::new(0x7121_0013);
    let step = (WIDTH.min(HEIGHT) * 256) / SIDE;
    let jitter = |rng: &mut Prng, at: u32, rim: bool| {
        let base = i32::try_from(at * step).expect("small");
        if rim {
            base
        } else {
            base + i32::try_from(rng.next_u32() % 400).expect("small") - 200
        }
    };
    let mut grid = Vec::new();
    for row in 0..=SIDE {
        for column in 0..=SIDE {
            let rim = row == 0 || column == 0 || row == SIDE || column == SIDE;
            grid.push(vertex(
                jitter(&mut rng, column, rim),
                jitter(&mut rng, row, rim),
                1000,
            ));
        }
    }
    let at = |row: u32, column: u32| grid[(row * (SIDE + 1) + column) as usize];
    let mut triangles = Vec::new();
    for row in 0..SIDE {
        for column in 0..SIDE {
            let (a, b, c, d) = (
                at(row, column),
                at(row, column + 1),
                at(row + 1, column + 1),
                at(row + 1, column),
            );
            triangles.extend(Triangle::new([a, b, c]));
            triangles.extend(Triangle::new([a, c, d]));
        }
    }
    let side = i32::try_from(SIDE * step).expect("small");
    for (sample, &(dx, dy)) in Lattice::Four.samples().iter().enumerate() {
        let (shift_x, shift_y) = (MESH_SUB_UNITS / 2 - dx, MESH_SUB_UNITS / 2 - dy);
        let outline =
            [(0, 0), (side, 0), (side, side), (0, side)].map(|(x, y)| (x + shift_x, y + shift_y));
        assert_eq!(
            blocked(&triangles, Lattice::Four, sample),
            centre_coverage(&outline),
            "sample {sample}"
        );
    }
}

#[test]
fn a_block_past_the_drawing_is_uncovered() {
    let far = i32::try_from(crate::scan::MAX_DRAWING_EXTENT).expect("small") * MESH_SUB_UNITS;
    let triangle =
        Triangle::new([vertex(0, 0, 9), vertex(far, 0, 9), vertex(0, far, 9)]).expect("a triangle");
    assert_ne!(triangle.footprint().block((0, 0), Lattice::Centre)[0], 0);
    let past = crate::scan::MAX_DRAWING_EXTENT + 1;
    assert_eq!(
        triangle.footprint().block((past, 0), Lattice::Four),
        [0; MAX_SAMPLES]
    );
    assert_eq!(
        triangle.footprint().block((0, past), Lattice::Four),
        [0; MAX_SAMPLES]
    );
}

/// Two overlapping triangles, the second nearer, as ids by pixel after
/// drawing in `order`.
fn winners(order: [usize; 2]) -> Vec<u8> {
    let far = Triangle::new([
        vertex(0, 0, 100),
        vertex(40 * 256, 0, 100),
        vertex(0, 30 * 256, 100),
    ])
    .expect("a triangle");
    let near = Triangle::new([
        vertex(10 * 256, 5 * 256, 900),
        vertex(45 * 256, 10 * 256, 900),
        vertex(12 * 256, 38 * 256, 900),
    ])
    .expect("a triangle");
    let shapes = [far, near];
    let mut depth = buffer();
    let mut ids = vec![0u8; (WIDTH * HEIGHT) as usize];
    for mut band in depth.bands_mut(7) {
        for index in order {
            shapes[index].fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |f| {
                ids[(f.y * WIDTH + f.x) as usize] = u8::try_from(index + 1).expect("small");
                true
            });
        }
    }
    ids
}

#[test]
fn nearer_geometry_wins_whatever_the_order() {
    let forward = winners([0, 1]);
    assert_eq!(forward, winners([1, 0]));
    assert!(forward.contains(&1) && forward.contains(&2));
    // Inside both, the nearer one is what was kept.
    assert_eq!(forward[(20 * WIDTH + 15) as usize], 2);
}

#[test]
fn compare_and_write_do_what_they_say() {
    let triangle = Triangle::new([
        vertex(0, 0, 500),
        vertex(30 * 256, 0, 500),
        vertex(0, 30 * 256, 500),
    ])
    .expect("a triangle");
    let mut depth = buffer();
    let mut passed = 0;
    for mut band in depth.bands_mut(HEIGHT) {
        let read_only = DepthTest {
            compare: CompareOp::Greater,
            write: false,
        };
        triangle.fill(&mut band, read_only, EdgeRecord::Skip, |_| true);
        assert!(
            band.row(3).iter().all(|d| *d == Depth::CLEAR),
            "nothing written"
        );
        triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |_| true);
        triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |_| {
            passed += 1;
            true
        });
        assert_eq!(passed, 0, "an equal depth is not nearer");
        let level = DepthTest {
            compare: CompareOp::GreaterOrEqual,
            write: false,
        };
        triangle.fill(&mut band, level, EdgeRecord::Skip, |_| {
            passed += 1;
            true
        });
        assert!(passed > 0, "an equal depth is level");
        // A fragment its shade discards writes nothing even where it passes.
        let discarded = Triangle::new([
            vertex(0, 0, 4000),
            vertex(30 * 256, 0, 4000),
            vertex(0, 30 * 256, 4000),
        ])
        .expect("a triangle");
        discarded.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |_| false);
        assert!(band.row(3).iter().take(10).all(|d| d.0 == 500));
    }
}

#[test]
fn weights_sum_to_one_and_meet_each_vertex() {
    let corners = [
        vertex(2 * 256 + 128, 256 + 128, 9000),
        vertex(40 * 256 + 128, 6 * 256 + 128, 3000),
        vertex(8 * 256 + 128, 36 * 256 + 128, 700),
    ];
    let triangle = Triangle::new(corners).expect("a triangle");
    let mut depth = buffer();
    let mut seen = Vec::new();
    for mut band in depth.bands_mut(HEIGHT) {
        triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |f| {
            assert_eq!(f.weights.0.iter().sum::<u32>(), WEIGHT_ONE);
            seen.push(f);
            true
        });
    }
    // A corner is a point and covers no centre of its own, but the covered
    // pixel nearest it is mostly that vertex: perspective makes a far
    // corner's share fall quickly, so "mostly" is the heaviest share.
    for (index, (x, y)) in [(2i64, 1i64), (40, 6), (8, 36)].into_iter().enumerate() {
        let nearest = seen
            .iter()
            .min_by_key(|f| (i64::from(f.x) - x).pow(2) + (i64::from(f.y) - y).pow(2))
            .expect("the triangle covers pixels");
        let share = nearest.weights.0[index];
        assert!(
            share > WEIGHT_ONE / 2 && nearest.weights.0.iter().all(|&w| w <= share),
            "corner {index}: {nearest:?}"
        );
    }
}

#[test]
fn weights_are_perspective_correct_rather_than_affine() {
    // A floor at y = 3 receding from a pinhole of focal length 40 centred on
    // (24, 4): its near edge at z = 2 lies on row 64, its far corner at z = 40
    // on row 7, and every vertex lands on a whole sub-unit.
    let (focal, cx, cy) = (40.0, 24.0, 4.0);
    let reach = 16_777_216.0;
    let project = |(x, z): (f64, f64)| {
        vertex(
            tairix_util::mathf::round_i32((cx + focal * x / z) * 256.0),
            tairix_util::mathf::round_i32((cy + focal * 3.0 / z) * 256.0),
            u32::try_from(tairix_util::mathf::round_i32(reach / z)).expect("positive"),
        )
    };
    let triangle =
        Triangle::new([(-6.0, 2.0), (6.0, 2.0), (0.0, 40.0)].map(project)).expect("a triangle");
    let attribute = [0i32, 0, 1_000_000];
    let (near_row, far_row) = (cy + focal * 3.0 / 2.0, cy + focal * 3.0 / 40.0);
    let mut depth = buffer();
    let (mut worst_true, mut worst_affine) = (0.0f64, 0.0f64);
    for mut band in depth.bands_mut(HEIGHT) {
        triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |f| {
            let got = f64::from(f.weights.interpolate(attribute));
            let row = f64::from(f.y) + 0.5;
            let z = 3.0 * focal / (row - cy);
            let truth = (z - 2.0) / 38.0 * 1_000_000.0;
            let affine = (near_row - row) / (near_row - far_row) * 1_000_000.0;
            worst_true =
                tairix_util::mathf::fmax(worst_true, tairix_util::mathf::fabs(got - truth));
            worst_affine =
                tairix_util::mathf::fmax(worst_affine, tairix_util::mathf::fabs(got - affine));
            true
        });
    }
    assert!(worst_true < 2_000.0, "off the true surface by {worst_true}");
    assert!(
        worst_affine > 100_000.0,
        "only affine, {worst_affine} from it"
    );
}

#[test]
fn a_banded_fill_is_the_whole_fill() {
    let mut rng = Prng::new(0x7121_0004);
    let triangles: Vec<Triangle> = (0..60)
        .filter_map(|_| {
            Triangle::new([
                random_vertex(&mut rng),
                random_vertex(&mut rng),
                random_vertex(&mut rng),
            ])
        })
        .collect();
    let draw = |rows: u32| {
        let mut depth = buffer();
        let mut records = vec![(0u32, 0u8, [0u32; 3]); (WIDTH * HEIGHT) as usize];
        for mut band in depth.bands_mut(rows) {
            for triangle in &triangles {
                triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Keep, |f| {
                    records[(f.y * WIDTH + f.x) as usize] =
                        (f.depth.0, f.edge.to_bits(), f.weights.0);
                    true
                });
            }
        }
        records
    };
    let whole = draw(HEIGHT);
    for rows in [1, 3, 7, 16] {
        assert_eq!(draw(rows), whole, "{rows} rows a band");
    }
}

#[test]
fn an_edge_records_its_side_and_distance() {
    // A vertical left edge at x = 10.25 px and a level bottom at y = 30.
    let triangle = Triangle::new([
        vertex(2624, 512, 100),
        vertex(2624, 7680, 100),
        vertex(10240, 7680, 100),
    ])
    .expect("a triangle");
    let mut depth = buffer();
    let mut edges = vec![EdgeNear::NONE; (WIDTH * HEIGHT) as usize];
    for mut band in depth.bands_mut(HEIGHT) {
        triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Keep, |f| {
            edges[(f.y * WIDTH + f.x) as usize] = f.edge;
            true
        });
    }
    let at = |x: u32, y: u32| edges[(y * WIDTH + x) as usize].get();
    assert_eq!(
        at(10, 15),
        Some((16, Toward::Left)),
        "a quarter pixel to the left"
    );
    assert_eq!(at(20, 29), Some((32, Toward::Down)), "half a pixel below");
    assert_eq!(at(14, 25), None, "nowhere near an edge");
}

#[test]
fn hostile_vertices_draw_nothing_or_stay_inside() {
    assert!(Triangle::new([vertex(0, 0, 1), vertex(i32::MAX, 0, 1), vertex(0, 9, 1)]).is_none());
    assert!(Triangle::new([vertex(0, 0, 1), vertex(5, 5, 1), vertex(10, 10, 1)]).is_none());
    assert!(Triangle::new([vertex(0, 0, 0), vertex(900, 0, 1), vertex(0, 900, 1)]).is_none());
    let mut rng = Prng::new(0x7121_0005);
    let limit = i32::try_from(COORD_LIMIT).expect("within i32");
    for _ in 0..500 {
        let wild = |rng: &mut Prng| {
            let raw = i32::from_ne_bytes(rng.next_u32().to_ne_bytes());
            raw.clamp(-limit, limit)
        };
        let corners = [0; 3].map(|_| vertex(wild(&mut rng), wild(&mut rng), rng.next_u32().max(1)));
        let Some(triangle) = Triangle::new(corners) else {
            continue;
        };
        let mut depth = buffer();
        for mut band in depth.bands_mut(9) {
            triangle.fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Keep, |f| {
                assert!(f.x < WIDTH && f.y < HEIGHT);
                true
            });
        }
    }
}

#[test]
fn a_depth_plane_answers_its_points_and_occludes() {
    let plane = DepthPlane::through([(0.5, 0.5, 100.0), (10.5, 0.5, 200.0), (0.5, 10.5, 100.0)])
        .expect("a plane");
    assert_eq!(plane.at(0, 0), Depth(100));
    assert_eq!(plane.at(10, 0), Depth(200));
    assert_eq!(plane.at(5, 7), Depth(150));
    assert_eq!(plane.behind(40.0).at(5, 7), Depth(110));
    let mean = DepthPlane::mean([plane, DepthPlane::flat(Depth(50))]);
    assert_eq!((mean.at(0, 0), mean.at(10, 0)), (Depth(75), Depth(125)));
    assert!(DepthPlane::through([(0.0, 0.0, 1.0), (1.0, 1.0, 1.0), (2.0, 2.0, 1.0)]).is_none());
    let mut depth = buffer();
    for mut band in depth.bands_mut(HEIGHT) {
        Triangle::new([
            vertex(0, 0, 150),
            vertex(20 * 256, 0, 150),
            vertex(0, 20 * 256, 150),
        ])
        .expect("a triangle")
        .fill(&mut band, DepthTest::OPAQUE, EdgeRecord::Skip, |_| true);
    }
    let occlusion = Occlusion {
        depth: &depth,
        plane,
        compare: CompareOp::Greater,
    };
    assert!(!occlusion.shows(1, 1), "behind what is drawn");
    assert!(occlusion.shows(9, 1), "in front of it");
    assert!(occlusion.shows(30, 30), "nothing is drawn there");
    assert_eq!(DepthPlane::flat(Depth(77)).at(3, 9), Depth(77));
}

#[test]
fn an_occluded_fill_shows_only_in_front_and_is_the_plain_fill_there() {
    use crate::color::Color;
    use crate::surface::{Canvas, Surface};

    // The left half of the buffer is drawn near, the right half not at all.
    let mut depth = buffer();
    for mut band in depth.bands_mut(HEIGHT) {
        for corners in [
            [
                vertex(0, 0, 900),
                vertex(24 * 256, 0, 900),
                vertex(0, 40 * 256, 900),
            ],
            [
                vertex(24 * 256, 0, 900),
                vertex(24 * 256, 40 * 256, 900),
                vertex(0, 40 * 256, 900),
            ],
        ] {
            Triangle::new(corners).expect("a triangle").fill(
                &mut band,
                DepthTest::OPAQUE,
                EdgeRecord::Skip,
                |_| true,
            );
        }
    }
    let disc: Vec<(i32, i32)> = (0..24)
        .map(|step| {
            let angle = f64::from(step) * core::f64::consts::TAU / 24.0;
            (
                tairix_util::mathf::round_i32((24.0 + 14.0 * tairix_util::mathf::cos(angle)) * 8.0),
                tairix_util::mathf::round_i32((20.0 + 14.0 * tairix_util::mathf::sin(angle)) * 8.0),
            )
        })
        .collect();
    let ink = Color::rgb(200, 30, 40);
    let behind = Occlusion {
        depth: &depth,
        plane: DepthPlane::flat(Depth(500)),
        compare: CompareOp::Greater,
    };
    let mut plain = Surface::new(WIDTH, HEIGHT).expect("a surface");
    Canvas::fill_polygon_subpixel(&mut plain, &disc, ink, &mut ScanScratch::new());
    let mut whole = Surface::new(WIDTH, HEIGHT).expect("a surface");
    whole.fill_polygon_subpixel_occluded(&disc, ink, &behind, &mut ScanScratch::new());
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let expected = if x < 24 {
                Some(Color::TRANSPARENT.premultiply())
            } else {
                plain.get(x, y)
            };
            assert_eq!(whole.get(x, y), expected, "({x}, {y})");
        }
    }
    let mut banded = Surface::new(WIDTH, HEIGHT).expect("a surface");
    for mut band in banded.row_bands_mut(0..HEIGHT, 6) {
        band.fill_polygon_subpixel_occluded(&disc, ink, &behind, &mut ScanScratch::new());
    }
    assert_eq!(
        banded.pixels(),
        whole.pixels(),
        "a band shows what the whole does"
    );
}

/// The interior of outlines is the pixels wholly inside the shape they make, laid at the
/// colour's own strength where it is looked for and every occlusion lets it show, and no
/// part of any other.
#[test]
fn an_interior_is_the_pixels_wholly_inside_its_outlines_and_no_others() {
    use crate::color::Color;
    use crate::surface::{Canvas, Surface};
    use crate::Region;

    let mut depth = buffer();
    for mut band in depth.bands_mut(HEIGHT) {
        let left = [(0, 0), (40, 0), (0, 40)].map(|(x, y)| vertex(x * 256, y * 256, 900));
        Triangle::new(left).expect("a triangle").fill(
            &mut band,
            DepthTest::OPAQUE,
            EdgeRecord::Skip,
            |_| true,
        );
    }
    // Edges on, between and across the pixels.
    let shape = [(24, 16), (300, 40), (261, 250), (90, 211)];
    // The same in two that share a side, one going round each way, and a third over both.
    let cut = |places: [usize; 3]| places.map(|place| shape[place]);
    let [one, two, over] = [[0, 1, 2], [3, 2, 0], [1, 0, 2]].map(cut);
    let under = Color::rgb(10, 20, 200);
    let ink = Color::rgba(200, 30, 40, 190);
    let ground = || {
        let mut surface = Surface::new(WIDTH, HEIGHT).expect("a surface");
        surface.fill(under);
        surface
    };
    // The shape is convex, so a pixel is wholly inside where its corners are.
    let corner = |x: u32, y: u32| {
        let [x, y] = [x, y].map(|at| i32::try_from(at * 8).expect("small"));
        let after = shape.iter().cycle().skip(1);
        let mut edges = shape.iter().zip(after);
        edges.all(|(from, to)| (to.0 - from.0) * (y - from.1) >= (to.1 - from.1) * (x - from.0))
    };
    let at = |plane| Occlusion {
        depth: &depth,
        plane: DepthPlane::flat(Depth(plane)),
        compare: CompareOp::Greater,
    };
    let (before, behind) = (at(950), at(500));
    let everywhere = Region {
        x: 0,
        y: 0,
        width: WIDTH,
        height: HEIGHT,
    };
    let inner = Region {
        x: 9,
        y: 5,
        width: 14,
        height: 11,
    };
    for (outlines, within, occlusions) in [
        (&[&shape[..]][..], everywhere, &[][..]),
        (&[&shape], everywhere, &[before]),
        (&[&shape], everywhere, &[before, behind]),
        (&[&one, &two], everywhere, &[behind, before]),
        (&[&one, &two, &over], everywhere, &[]),
        (&[&shape], inner, &[]),
    ] {
        let mut whole = ground();
        whole.fill_interior_subpixel(outlines, within, ink, occlusions, &mut ScanScratch::new());
        let mut laid = 0;
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let hidden = occlusions.len() == 2 && !behind.shows(x, y);
                let sought = (within.x..within.x + within.width).contains(&x)
                    && (within.y..within.y + within.height).contains(&y);
                let inside = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .into_iter()
                    .all(|(right, down)| corner(x + right, y + down));
                let laid_here = inside && sought && !hidden;
                let expected = if laid_here {
                    ink.premultiply().over(under.premultiply())
                } else {
                    under.premultiply()
                };
                assert_eq!(whole.get(x, y), Some(expected), "({x}, {y})");
                laid += usize::from(laid_here);
            }
        }
        assert!(laid > 100, "{laid} pixels are little to go by");
        let mut banded = ground();
        for mut band in banded.row_bands_mut(0..HEIGHT, 6) {
            band.fill_interior_subpixel(outlines, within, ink, occlusions, &mut ScanScratch::new());
        }
        assert_eq!(
            banded.pixels(),
            whole.pixels(),
            "a band lays what the whole does"
        );
    }
}

/// A line down a surface, by its points.
type Line = [(i32, i32); 3];

/// Five lines down a surface, no wider between them than `width` sub-pixels and in places
/// narrower than a pixel, and the four pieces they cut it into.
fn cut(width: i32, across: i32) -> ([Line; 5], [Vec<(i32, i32)>; 4]) {
    let lines: [Line; 5] = core::array::from_fn(|line| {
        let line = i32::try_from(line).expect("small");
        let at = |share: i32| across + 60 + line * width * share / 8;
        [(at(8), 20), (at(5) + 9, 131), (at(3) + 40, 250 + 3 * line)]
    });
    let pieces = core::array::from_fn(|piece| {
        let (near, far) = (&lines[piece], &lines[piece + 1]);
        near.iter().chain(far.iter().rev()).copied().collect()
    });
    (lines, pieces)
}

/// A shape filled in pieces covers each pixel as it would whole, by no more and no less, and
/// gives each piece's colour its own share of it.
#[test]
fn pieces_fill_as_the_one_shape_they_make() {
    use crate::color::{Color, Pixel};
    use crate::surface::{Canvas, Piece, Surface};

    let empty = || Surface::new(WIDTH, HEIGHT).expect("a surface");
    let inks = [
        Color::rgb(255, 0, 0),
        Color::rgb(0, 255, 0),
        Color::rgb(0, 0, 255),
        Color::rgb(0, 0, 0),
    ];
    let mut shared = 0;
    for (width, across) in [(3, 0), (7, 3), (19, 5), (30, 1), (44, 6)] {
        let (lines, outlines) = cut(width, across);
        let mut scratch: [ScanScratch; 4] = Default::default();
        let mut fill = |surface: &mut Surface, inks: [Color; 4]| {
            let pieces: [Piece<'_>; 4] = core::array::from_fn(|piece| Piece {
                outline: &outlines[piece],
                color: inks[piece],
                occlusion: None,
            });
            surface.fill_pieces_subpixel(pieces, &mut scratch);
        };
        let outline: Vec<(i32, i32)> = lines[0]
            .iter()
            .copied()
            .chain((1..4).map(|line| lines[line][2]))
            .chain(lines[4].iter().rev().copied())
            .chain((1..4).rev().map(|line| lines[line][0]))
            .collect();
        let mut whole = empty();
        whole.fill_polygon_subpixel(&outline, Color::rgb(255, 255, 255));
        let alone = outlines.each_ref().map(|outline| {
            let mut alone = empty();
            alone.fill_polygon_subpixel(outline, Color::rgb(255, 255, 255));
            alone
        });
        let mut coloured = empty();
        fill(&mut coloured, inks);
        for (at, (drawn, whole)) in coloured.pixels().iter().zip(whole.pixels()).enumerate() {
            let parts = alone.each_ref().map(|alone| alone.pixels()[at].a);
            // Each part is rounded, so their sum is by as much as a code for each.
            let sharing = u8::try_from(parts.iter().filter(|&&part| part != 0).count());
            let slack = sharing.expect("four at most");
            assert!(drawn.a.abs_diff(whole.a) <= slack, "{drawn:?} of {whole:?}");
            // Rounding leaves none of what is behind in a pixel they fill.
            assert!(whole.a != u8::MAX || drawn.a == u8::MAX, "{parts:?}");
            let Pixel { r, g, b, .. } = *drawn;
            for (channel, part) in [r, g, b].into_iter().zip(parts) {
                assert!(channel.abs_diff(part) <= slack, "{drawn:?} of {parts:?}");
            }
            shared += usize::from(whole.a == u8::MAX && slack > 1);
        }
        // Of one colour, seen through, it is that colour once.
        let mut one = empty();
        fill(&mut one, [Color::rgba(200, 100, 40, 90); 4]);
        assert_eq!(one.pixels().iter().map(|pixel| pixel.a).max(), Some(90));
        let mut banded = empty();
        for mut band in banded.row_bands_mut(0..HEIGHT, 6) {
            let pieces: [Piece<'_>; 4] = core::array::from_fn(|piece| Piece {
                outline: &outlines[piece],
                color: inks[piece],
                occlusion: None,
            });
            band.fill_pieces_subpixel(pieces, &mut Default::default());
        }
        assert_eq!(banded.pixels(), coloured.pixels(), "a band is of the whole");
    }
    assert!(
        shared > 50,
        "{shared} pixels inside are shared, which proves little"
    );
}

/// A piece hidden where it is behind what is drawn leaves its share of a pixel to what is
/// there, whoever else shares it.
#[test]
fn a_hidden_piece_leaves_its_share_to_what_is_behind() {
    use crate::color::Color;
    use crate::surface::{Canvas, Piece, Surface};

    let mut depth = buffer();
    for mut band in depth.bands_mut(HEIGHT) {
        let all = [(0, 0), (200, 0), (0, 200)].map(|(x, y)| vertex(x * 256, y * 256, 900));
        Triangle::new(all).expect("a triangle").fill(
            &mut band,
            DepthTest::OPAQUE,
            EdgeRecord::Skip,
            |_| true,
        );
    }
    let under = Color::rgb(90, 90, 90);
    let ground = || {
        let mut surface = Surface::new(WIDTH, HEIGHT).expect("a surface");
        surface.fill(under);
        surface
    };
    let (_, outlines) = cut(19, 5);
    let ink = Color::rgb(250, 20, 20);
    let at = |plane| Occlusion {
        depth: &depth,
        plane: DepthPlane::flat(Depth(plane)),
        compare: CompareOp::Greater,
    };
    for hidden in 0..4 {
        let piece = |piece: usize, outline| Piece {
            outline,
            color: ink,
            occlusion: Some(at(if piece == hidden { 500 } else { 950 })),
        };
        let mut drawn = ground();
        let pieces: [_; 4] = core::array::from_fn(|at| piece(at, &outlines[at][..]));
        drawn.fill_pieces_subpixel(pieces, &mut Default::default());
        let mut without = ground();
        let pieces: [_; 4] = core::array::from_fn(|at| {
            piece(at, if at == hidden { &[][..] } else { &outlines[at] })
        });
        without.fill_pieces_subpixel(pieces, &mut Default::default());
        assert_eq!(drawn.pixels(), without.pixels(), "piece {hidden}");
        assert_ne!(drawn.pixels(), ground().pixels());
    }
}

#[test]
fn a_block_s_quads_hold_each_pixel_s_samples_once() {
    let mut rng = Prng::new(0x7121_0021);
    for _ in 0..50 {
        let masks: [u64; MAX_SAMPLES] = core::array::from_fn(|_| rng.next_u64());
        let origin = (8 * u32::from(rng.next_u8()), 8 * u32::from(rng.next_u8()));
        let mut seen = [0u64; MAX_SAMPLES];
        for (quad, lanes) in (0u32..).zip(quads(&masks)) {
            for (lane, cover) in (0u32..).zip(lanes) {
                let (x, y) = lane_pixel(quad_corner(origin, quad), lane);
                assert!(x >= origin.0 && x < origin.0 + BLOCK, "within its block");
                assert!(y >= origin.1 && y < origin.1 + BLOCK, "within its block");
                let bit = (y - origin.1) * BLOCK + x - origin.0;
                for (sample, mask) in seen.iter_mut().enumerate() {
                    let held = u64::from(cover >> sample & 1) << bit;
                    assert_eq!(*mask & held, 0, "each pixel in one lane");
                    *mask |= held;
                }
            }
        }
        assert_eq!(seen, masks);
    }
}
