use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use tairix_parallel::Threaded;

use super::*;
use crate::frame::TALL;
use crate::journey::Moment;

const RUNNER: Threaded = Threaded::new(4);

fn land() -> Land {
    Land::new(256, &RUNNER).expect("a land")
}

fn camera(seconds: f64) -> Camera {
    let moment = Moment::at(seconds);
    Camera::new(moment.eye, moment.ahead, 16.0 / 9.0)
}

/// Whether `place` is in the picture `camera` has, in front of it.
fn pictured(camera: &Camera, place: Vec3) -> bool {
    let clip = camera.clip();
    let at = [place.x, place.y, place.z, 1.0].map(single);
    let [x, y, _, w] = [0, 1, 2, 3].map(|row| {
        (0..4)
            .map(|column| clip[column][row] * at[column])
            .sum::<f32>()
    });
    w > 0.5 && x.abs() < w && y.abs() < w
}

/// A patch is its square, each part of it in one triangle and every triangle wound alike.
#[test]
fn a_patch_s_triangles_cover_it_once() {
    let (places, corners) = patch().expect("a patch");
    let at = |corner: u16| {
        places[usize::from(corner)]
            .map(|share| f64::from(mathf::from_half(share)) * f64::from(PATCH))
    };
    let mut area = 0.0;
    for three in corners.as_chunks::<3>().0 {
        let [a, b, c] = three.map(at);
        let twice = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert!((twice + 1.0).abs() < 1e-3, "{three:?}: {twice}");
        area += 0.5 * -twice;
    }
    assert!(
        (area - f64::from(PATCH) * f64::from(PATCH)).abs() < 1e-2,
        "{area}"
    );
}

/// Every place of the land a view has lies in one of the patches it is given, and in no two;
/// and a patch is as fine as it is near.
#[test]
fn what_a_view_has_of_the_land_lies_in_one_patch() {
    let land = land();
    let bounds = Bounds::new(&land).expect("bounds");
    for seconds in [2.0, 29.0, 44.0, 62.0] {
        let camera = camera(seconds);
        let eye = camera.eye;
        let above = eye.y - land.height((eye.x, eye.z)).max(0.0);
        let mut patches = Vec::new();
        let lay = |laid: Laid, _, _| {
            patches.push(laid.map(f64::from));
            Ok(())
        };
        bounds.seen((&camera, above), 0, lay).expect("laid");
        let mut held = 0;
        for at in 0..128 * 128usize {
            let share = |at: usize| SIDE * (real(at) + 0.5) / 128.0;
            let (x, z) = (CORNER.0 + share(at % 128), CORNER.1 + share(at / 128));
            let within = patches.iter().filter(|[low_x, low_z, side, _]| {
                (*low_x..low_x + side).contains(&x) && (*low_z..low_z + side).contains(&z)
            });
            let count = within.count();
            assert!(count <= 1, "{seconds}: {x} {z} lies in {count}");
            let high = land.height((x, z));
            if high > f64::from(HIDDEN) && pictured(&camera, Vec3::new(x, high, z)) {
                assert_eq!(count, 1, "{seconds}: {x} {z} lies in none");
                held += 1;
            }
        }
        assert!(held > 100, "{seconds}: {held}");
        for [x, z, side, level] in patches {
            assert!((side - FINEST * mathf::exp2(level)).abs() < 1e-6);
            let off = |at: f64, low: f64| (low - at).max(at - low - side).max(0.0);
            let away = hypot(hypot(off(eye.x, x), off(eye.z, z)), above);
            assert!(
                level < 1.0 || away >= 0.5 * side * f64::from(REACH) - 1e-3,
                "{away} {side}"
            );
        }
    }
}

/// Each list of the rings' triangles, by how many of the rings it steps over, is every wedge
/// from the nearest ring to the last; and a run of it is just those asked for.
#[test]
fn a_run_of_rings_is_those_asked_for() {
    let rings = Rings::new().expect("rings");
    let ways = u32::from(WAYS);
    for stride in 0..STRIDES {
        for wedge in [0, 7, WEDGES - 1] {
            for from in (0..RINGS - 1).step_by(usize::from(TOGETHER)) {
                let to = (from + TOGETHER).min(RINGS - 1);
                // Lists of any stride meet where a run ends, so no crack is left between two.
                assert_eq!((from % (1 << stride), to % (1 << stride)), (0, 0));
                let (first, last) = Rings::run(wedge, (from, to), stride);
                let run = &rings.corners[first as usize..last as usize];
                let steps = u32::from(to - from) >> stride;
                let each = u32::from(WAYS / WEDGES);
                assert_eq!(run.len(), (6 * steps * each) as usize);
                let of = |part: fn(u32, u32) -> u32| -> BTreeSet<u32> {
                    run.iter().map(|&corner| part(corner, ways)).collect()
                };
                let (ring, way) = (of(|at, ways| at / ways), of(|at, ways| at % ways));
                assert_eq!(ring.first(), Some(&u32::from(from)));
                assert_eq!(ring.last(), Some(&u32::from(to)));
                assert_eq!(ring.len(), steps as usize + 1);
                assert_eq!(way.len(), each as usize + 1);
                assert!(way.contains(&(u32::from(wedge) * each)));
            }
        }
    }
}

/// Every place of the sea a view has lies in a ring it is given; near the shore among those
/// the shore shows in; and far off ever fewer rings are drawn.
#[test]
fn what_a_view_has_of_the_sea_lies_in_its_rings() {
    let bounds = Bounds::new(&land()).expect("bounds");
    let pixel = 2.0 * TALL / 720.0;
    for seconds in [2.0, 29.0, 62.0, 80.0] {
        let camera = camera(seconds);
        let mut out = Drawn::default();
        Rings::lay((&camera, pixel), &bounds, &mut out).expect("laid");
        let drawn = |run: (u32, u32)| {
            out.iter()
                .map(|runs| runs.iter().any(|held| held.0 <= run.0 && run.1 <= held.1))
                .collect::<Vec<bool>>()
        };
        let mut held = 0;
        for at in 0..20_000u32 {
            let share = |by: f64| f64::from(at) * by - mathf::floor(f64::from(at) * by);
            let round = core::f64::consts::TAU * share(0.618_034);
            let ring = mathf::round_i32(share(0.754_877) * f64::from(RINGS - 2));
            let ring = u16::try_from(ring).expect("a ring");
            let far = f64::midpoint(ring_at(ring), ring_at(ring + 1));
            let (x, z) = (
                camera.eye.x + far * cos(round),
                camera.eye.z + far * sin(round),
            );
            if !pictured(&camera, Vec3::new(x, 0.0, z)) {
                continue;
            }
            let wedge = mathf::floor(round / core::f64::consts::TAU * f64::from(WEDGES));
            let wedge = u16::try_from(mathf::round_i32(wedge)).expect("a wedge");
            let from = ring / TOGETHER * TOGETHER;
            let stride = Rings::stride(from, (camera.eye.y, pixel));
            let run = Rings::run(wedge, (from, (from + TOGETHER).min(RINGS - 1)), stride);
            let drawn = drawn(run);
            assert!(drawn.contains(&true), "{seconds}: {x} {z} is in no ring");
            // The cove's middle is shore, and the open sea far out is not.
            if hypot(x - 70.0, z + 270.0) < 30.0 {
                assert!(drawn[1], "{seconds}: {x} {z}");
            } else if x < -2000.0 {
                assert!(drawn[0], "{seconds}: {x} {z}");
            }
            held += 1;
        }
        assert!(held > 500, "{seconds}: {held}");
    }
    let strides: Vec<u16> = (0..RINGS - 1)
        .map(|ring| Rings::stride(ring, (30.0, pixel)))
        .collect();
    assert!(strides.is_sorted(), "{strides:?}");
    assert_eq!((strides[0], strides.last()), (0, Some(&(STRIDES - 1))));
}
