use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};

use super::*;

const RUNNER: Threaded = Threaded::new(4);

/// The planes of a box `half` as large as it is.
fn boxed(half: Vec3) -> Vec<Plane> {
    let (x, y, z) = (Frame::WORLD.x, Frame::WORLD.y, Frame::WORLD.z);
    [(x, half.x), (y, half.y), (z, half.z)]
        .into_iter()
        .flat_map(|(way, far)| [(way, far), (way * -1.0, far)])
        .collect()
}

/// A few slabs lying through one another as a crag's do.
fn heap(seed: u32) -> Vec<(Planes, Vec3, Frame)> {
    let mut draws = Draws(mix32(seed));
    (0..6)
        .map(|_| {
            let long = draws.within(0.5, 0.9);
            let half = Vec3::new(long, 0.35 * long, 0.6 * long);
            let planes = slab(&mut draws, half, 5).expect("a slab");
            let at = draws.way() * draws.within(0.0, 0.6);
            let turn = Frame::about(draws.way(), draws.within(-0.5, 0.5));
            (planes, at, beds().rotated_by(turn))
        })
        .collect()
}

fn pieces(heap: &[(Planes, Vec3, Frame)]) -> Vec<Piece<'_>> {
    heap.iter()
        .map(|(planes, at, frame)| Piece {
            planes: planes.clone(),
            whole: planes,
            at: *at,
            frame: *frame,
            from: (0.0, 0.0),
        })
        .collect()
}

/// How far along the ray from `from` the way `to` it first enters `solid`.
fn enters(solid: &Solid, from: Vec3, to: Vec3) -> Option<f64> {
    let (mut near, mut far) = (0.0f64, f64::INFINITY);
    for &(facing, off) in &solid.planes {
        let (over, toward) = (facing.dot(from) - off, facing.dot(to));
        if toward.abs() < 1e-12 {
            if over > 0.0 {
                return None;
            }
        } else if toward < 0.0 {
            near = near.max(-over / toward);
        } else {
            far = far.min(-over / toward);
        }
    }
    (near < far).then_some(near)
}

/// How far along it the ray first meets one of `triangles`, from before it or behind.
fn meets(rock: &Rock, triangles: &[u16], from: Vec3, to: Vec3) -> Option<f64> {
    let corner = |at: u16| {
        let [x, y, z, ..] = rock.corners[usize::from(at)].map(f64::from);
        Vec3::new(x, y, z)
    };
    let hits = triangles.as_chunks::<3>().0.iter().filter_map(|&three| {
        let [first, second, third] = three.map(corner);
        let sides = [second - first, third - first];
        let across = to.cross(sides[1]);
        let over = sides[0].dot(across);
        if over.abs() < 1e-12 {
            return None;
        }
        let off = from - first;
        let turned = off.cross(sides[0]);
        let shares = [off.dot(across) / over, to.dot(turned) / over];
        let along = sides[1].dot(turned) / over;
        let within = shares.iter().all(|&share| share >= -1e-6);
        (within && shares[0] + shares[1] <= 1.0 + 1e-6 && along > 0.0).then_some(along)
    });
    hits.reduce(f64::min)
}

/// The triangles of a rock for the way `way`.
fn seen(rock: &Rock, way: u32) -> &[u16] {
    let each = rock.order.len() / WAYS as usize;
    &rock.order[way as usize * each..][..each]
}

#[test]
fn a_face_is_what_the_planes_about_it_leave() {
    let planes = boxed(Vec3::new(1.0, 2.0, 3.0));
    let faces: Result<Vec<_>, _> = faces(&planes).collect();
    let faces = faces.expect("few corners");
    assert_eq!(faces.len(), 6);
    for (facing, corners) in faces {
        assert_eq!(corners.len(), 4, "{facing:?}");
        for corner in corners {
            let off = [(corner.x, 1.0), (corner.y, 2.0), (corner.z, 3.0)];
            assert!(off.iter().all(|(at, far)| (at.abs() - far).abs() < 1e-9));
            assert!(corner.dot(facing) > 0.0);
        }
    }
}

/// The most planes any solid is shut in by are a loose rock's: one more is refused.
#[test]
fn a_solid_is_shut_in_by_no_more_planes_than_are_kept() {
    let half = Vec3::new(0.54, 0.3, 0.4);
    let cut = |cuts| slab(&mut Draws(7), half, cuts);
    assert_eq!(cut(ROUNDED).map(|planes| planes.len()), Ok(PLANES));
    assert_eq!(cut(ROUNDED + 1).err(), Some(Refused::Shape));
}

/// Trimmed of what lies inside another, a rock is met where its slabs are from every side: no
/// gap is left in it, and nothing stands out of it.
#[test]
fn what_is_trimmed_of_a_rock_was_hidden() {
    for seed in [3, 11, 42] {
        let heap = heap(seed);
        let pieces = pieces(&heap);
        let rock = Rock::of(&pieces).expect("a rock");
        let whole: usize = pieces
            .iter()
            .map(|piece| faces(&piece.planes).count())
            .sum();
        let solids = pieces
            .iter()
            .map(|piece| Solid::of(piece).expect("a solid"));
        let solids: Vec<Solid> = solids.collect();
        let triangles = seen(&rock, 0);
        assert!(triangles.len() / 3 < whole * 4, "{}", triangles.len());
        let mut draws = Draws(mix32(seed ^ 0xff));
        let mut met = 0;
        for _ in 0..1500 {
            let from = draws.way() * 4.0;
            let to = (draws.way() * draws.within(0.0, 1.1) - from).normalized();
            let wanted = solids.iter().filter_map(|solid| enters(solid, from, to));
            let wanted = wanted.reduce(f64::min);
            let held = meets(&rock, triangles, from, to);
            match (wanted, held) {
                (Some(wanted), Some(held)) => {
                    met += 1;
                    // Slantwise, what is trimmed short of a neighbour shows a hair of it.
                    assert!((wanted - held).abs() < 0.05, "{seed}: {wanted} {held}");
                }
                (None, None) => {}
                // Along an edge either may miss by a rounding.
                (wanted, held) => {
                    let grazes = solids.iter().any(|solid| {
                        let mut larger = Solid {
                            planes: solid.planes.clone(),
                            ball: Ball::of(&[from]),
                        };
                        for (_, far) in &mut larger.planes {
                            *far += 1e-3;
                        }
                        enters(&larger, from, to).is_some() && enters(solid, from, to).is_none()
                    });
                    assert!(grazes, "{seed}: {wanted:?} {held:?}");
                }
            }
        }
        assert!(met > 400, "{met}");
    }
}

/// From whichever way a rock is seen all of it is there, the nearest faces first.
#[test]
fn every_way_round_a_rock_has_all_of_it() {
    let heap = heap(5);
    let rock = Rock::of(&pieces(&heap)).expect("a rock");
    let triangles = |way: u32| -> BTreeSet<[u16; 3]> {
        seen(&rock, way)
            .as_chunks::<3>()
            .0
            .iter()
            .copied()
            .collect()
    };
    let all = triangles(0);
    assert_eq!(3 * all.len(), seen(&rock, 0).len(), "each once");
    for way in 1..WAYS {
        assert_eq!(triangles(way), all, "{way}");
        assert_ne!(seen(&rock, way), seen(&rock, 0), "{way}");
    }
    // Seen along `x`, the first drawn lie nearer that way than the last.
    let along = |triangles: &[u16]| {
        let reach = triangles.iter().map(|&at| rock.corners[usize::from(at)][0]);
        reach.sum::<f32>() / single(mathf::real(triangles.len()))
    };
    let order = seen(&rock, 0);
    let third = order.len() / 9 * 3;
    assert!(along(&order[..third]) > along(&order[order.len() - third..]));
}

/// The way a rock is seen from is told from about the rock as it lies.
#[test]
fn a_rock_is_seen_from_the_way_the_eye_is_round_it() {
    for way in 0..WAYS {
        let round = TAU * f64::from(way) / f64::from(WAYS);
        let eye = Vec3::new(9.0 * cos(round), 2.0, 9.0 * sin(round));
        let lying = |yaw: f64| {
            let [x, y, z, w] = turned(yaw, (0.0, 0.0));
            [0.0, 0.0, 0.0, 1.0, x, y, z, w]
        };
        assert_eq!(super::way(&lying(0.0), eye), way);
        let on = super::way(&lying(TAU / f64::from(WAYS)), eye);
        assert!(on == (way + 1) % WAYS || on == (way + WAYS - 1) % WAYS);
        assert_eq!(super::way(&lying(0.5 * TAU), eye), (way + WAYS / 2) % WAYS);
    }
}

/// The shapes are the same whichever cores cut them, and each cut is no finer than the last.
#[test]
fn the_shapes_are_cut_alike_by_any_cores() {
    let (one, many) = (shapes(&Serial).expect("cut"), shapes(&RUNNER).expect("cut"));
    for (one, many) in one.iter().zip(&many) {
        for (one, many) in one.iter().zip(many) {
            assert_eq!((&one.corners, &one.order), (&many.corners, &many.order));
        }
        let counts = one.each_ref().map(|rock| rock.order.len());
        assert!(
            counts.is_sorted_by(|fine, coarse| fine >= coarse),
            "{counts:?}"
        );
        for rock in one {
            assert!(rock
                .corners
                .iter()
                .all(|corner| (0.0..=1.0).contains(&corner[3])));
        }
    }
}

/// What is laid for an eye is every rock it would see, the nearer before the farther but for
/// those about as far off, which are told kind by kind; and for a light, kind by kind alone.
#[test]
fn rocks_are_laid_nearest_first_and_alike_together() {
    let land = Land::new(128, &RUNNER).expect("a land");
    let crags = Crags::new(&land).expect("rocks");
    let eye = Vec3::new(60.0, 30.0, -360.0);
    let within = |at: Vec3, _| (at - eye).length() < 150.0;
    let mut out = Laid::default();
    let counted = |out: &Laid| out.runs.iter().map(|run| run.count as usize).sum::<usize>();
    crags
        .laid((eye, Seen::ByEye), within, &mut out)
        .expect("laid");
    assert!(out.lying.len() > 50, "{}", out.lying.len());
    assert_eq!(counted(&out), out.lying.len());
    let far = |lying: &Lying| {
        let at = Vec3::new(lying[0].into(), lying[1].into(), lying[2].into());
        (at - eye).length()
    };
    let (mut first, mut step) = (0, i32::MIN);
    for run in &out.runs {
        for lying in &out.lying[first..][..run.count as usize] {
            let off = far(lying);
            let least = f64::from(lying[3]) / off;
            assert_eq!(LEAST.iter().position(|&at| least >= at), Some(run.kind.cut));
            let here = mathf::round_i32(mathf::log2(off) * STEPS);
            assert!(here >= step, "{here} after {step}");
            step = here;
        }
        first += run.count as usize;
    }
    let picked = out.lying.len();
    crags
        .laid((eye, Seen::ByLight), within, &mut out)
        .expect("laid");
    assert_eq!((counted(&out), out.lying.len()), (picked, picked));
    assert!(out.runs.windows(2).all(|two| two[0].kind < two[1].kind));
    assert!(out.runs.iter().all(|run| run.kind.way == 0));
}
