//! What the painter puts down, in what order, and what it costs.

use alloc::vec::Vec;
use core::f64::consts::TAU;

use tairix_raster::mesh::{
    Depth, DepthBuffer, DepthPlane, DepthTest, EdgeRecord, MeshVertex, Triangle,
};
use tairix_raster::shape::{Placed, Shape};
use tairix_raster::surface::{Canvas, Surface, SUBPIXEL};
use tairix_raster::view::Perspective;
use tairix_raster::{Color, Region, ScanScratch};
use tairix_util::mathf;
use tairix_wintersun_net::value::Facing;

use super::{
    beds, cost, draw, figure, figure_occluded, fill_in, ground, ground_occluded, round, Brush,
    Outline, Veil, MAX_FIGURE_POINTS,
};
use crate::frame::{Body, Heading, Lens};
use crate::humanoid;
use crate::identity::Identity;
use crate::joint::{Joint, JointId, Limits};
use crate::mesh::{self, Hoop, Ring, BANDS, LEVELS};
use crate::pose::{Param, Pose};
use crate::reference::Reference;
use crate::rig::{Frames, Part, Placement, Posture, Resolved, Rig, Side, Stance};
use crate::socket::Side as Limb;
use crate::species::Species;
use crate::testing::{corners, human};
use crate::tint::{Tint, Tints};

const SIDE: u32 = 96;

fn placed(scale: f64) -> Placement {
    posed(scale, &Pose::REST, Facing(0x2000))
}

/// The reference human in `pose`, facing `facing`.
fn posed(scale: f64, pose: &Pose, facing: Facing) -> Placement {
    let rig = human();
    let rigging = humanoid::rigging(&rig).expect("the humanoid rigging");
    let posture = rigging.posture(pose).expect("a real posture");
    let light = Reference::light().expect("a real light");
    let lens = Lens::Oblique {
        scale,
        at: (48.0, 92.0),
    };
    let stance = Stance::new(facing, lens, light).expect("a real stance");
    let mut placement = Placement::new();
    posture
        .place(&stance, &[], &mut placement)
        .expect("it places");
    placement
}

/// The shadow is on the ground and the figure stands on it, so it must be
/// under every part rather than over the nearest one.
#[test]
fn the_shadow_is_painted_under_the_whole_figure() {
    let placement = placed(0.8);
    let mut brush = Brush::new();
    let shadow = Placed {
        x: 48.0,
        y: 92.0,
        turn: 0.0,
        shape: Shape::Superellipse {
            rx: 40.0,
            ry: 40.0,
            square: 0.0,
        },
        color: Color::rgb(0x10, 0x10, 0x10),
        seed: 0,
    };

    let mut over = Surface::new(SIDE, SIDE).expect("a surface");
    draw(&mut over, &[shadow], &placement, &mut brush, Veil::NONE);
    let mut bare = Surface::new(SIDE, SIDE).expect("a surface");
    draw(&mut bare, &[], &placement, &mut brush, Veil::NONE);

    let mut covered = 0;
    for y in 0..SIDE {
        for x in 0..SIDE {
            let (a, b) = (
                bare.get(x, y).expect("a pixel"),
                over.get(x, y).expect("a pixel"),
            );
            if a.a == u8::MAX {
                covered += 1;
                assert_eq!(a, b, "the shadow showed through the figure at {x},{y}");
            }
        }
    }
    assert!(covered > 0, "the figure must cover some pixels at all");
}

/// A pixel one surface's outline covers whole is wholly the figure's, however its strips
/// share it, at any size and in any pose.
#[test]
fn nothing_shows_through_where_a_figure_s_strips_meet() {
    for (scale, pose) in [0.35, 0.8, 1.6]
        .into_iter()
        .flat_map(|scale| [(scale, Pose::REST), (scale, bent())])
    {
        let placement = posed(scale, &pose, Facing(0x2000));
        let empty = || Surface::new(SIDE, SIDE).expect("a surface");
        let mut figure = empty();
        draw(&mut figure, &[], &placement, &mut Brush::new(), Veil::NONE);
        let mut checked = 0;
        for side in placement.sides() {
            let mut outline = Outline::default();
            fill_in(&mut outline, round(side));
            let mut whole = empty();
            whole.fill_polygon_subpixel(&outline, Color::rgb(255, 255, 255));
            for (drawn, whole) in figure.pixels().iter().zip(whole.pixels()) {
                if whole.a == u8::MAX {
                    assert_eq!(drawn.a, u8::MAX, "what is behind shows at {scale}");
                    checked += 1;
                }
            }
        }
        assert!(
            checked > 100,
            "{checked} pixels at {scale} are little to go by"
        );
    }
}

/// A figure bent at every joint two of its surfaces meet at.
fn bent() -> Pose {
    let mut bent = Pose::REST;
    for (param, turned) in [
        (Param::SpineBend, 0.8),
        (Param::SpineTwist, 0.6),
        (Param::ElbowBend(Limb::Left), 0.9),
        (Param::ElbowBend(Limb::Right), 0.5),
        (Param::KneeBend(Limb::Left), 0.8),
        (Param::WristAngle(Limb::Right), 0.7),
    ] {
        bent.set(param, turned).expect("a real bend");
    }
    bent
}

/// Both knees and both elbows as far as they go, which folds a limb on itself.
fn doubled() -> Pose {
    let mut doubled = Pose::REST;
    for side in Limb::BOTH {
        for param in [Param::ElbowBend(side), Param::KneeBend(side)] {
            doubled.set(param, 1.0).expect("a real bend");
        }
        doubled
            .set(Param::HipSwing(side), 0.7 * side.across())
            .expect("a real swing");
    }
    doubled
}

/// The least convex outline round `points`.
fn hull(mut points: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    points.sort_unstable();
    points.dedup();
    let turns = |a: (i32, i32), b: (i32, i32), c: (i32, i32)| {
        let [bx, by, cx, cy] = [b.0 - a.0, b.1 - a.1, c.0 - a.0, c.1 - a.1].map(i64::from);
        bx * cy - by * cx
    };
    let half = |points: &mut dyn Iterator<Item = (i32, i32)>| {
        let mut line: Vec<(i32, i32)> = Vec::new();
        for point in points {
            while let [.., a, b] = line[..] {
                if turns(a, b, point) > 0 {
                    break;
                }
                line.pop();
            }
            line.push(point);
        }
        line.pop();
        line
    };
    let mut outline = half(&mut points.iter().copied());
    outline.extend(half(&mut points.iter().rev().copied()));
    outline
}

/// The solid of a surface between two of its rings as `seen` has them, which hides all its
/// outline goes round.
fn solid(seen: &dyn Fn(&Hoop) -> Vec<(i32, i32)>, one: &Hoop, two: &Hoop) -> Vec<(i32, i32)> {
    hull([seen(one), seen(two)].concat())
}

/// Nothing behind a figure shows between two of its surfaces that meet, in every build there
/// is, whichever way it faces and however it is bent: what the solids either side of each
/// seam hide, worked out from their rings whole and by nothing the painter goes by, is wholly
/// the figure's but for the pixels its own edge crosses.
#[test]
fn nothing_shows_through_where_a_figure_s_surfaces_meet() {
    let poses = [Pose::REST, bent(), doubled()];
    let checked: usize = Species::ALL
        .into_iter()
        .flat_map(corners)
        .map(|identity| sealed(&identity, &poses, 0.8, 1))
        .sum();
    assert!(checked > 100_000, "{checked} pixels are little to go by");
    // Drawn larger, what a ring seen whole goes round past the flats between a surface's
    // own points is more than a pixel.
    let checked: usize = corners(Species::Human)
        .map(|identity| sealed(&identity, &poses, 2.0, 2))
        .sum();
    assert!(checked > 100_000, "{checked} pixels are little to go by");
}

/// Hold every seam of `identity`'s figure in each of `poses`, all ways round and drawn
/// `scale` large, to being whole wherever its solids hide what is behind by more than
/// `margin` pixels: how many pixels that was.
fn sealed(identity: &Identity, poses: &[Pose], scale: f64, margin: u32) -> usize {
    const ROUND: u32 = 24;
    let across = mathf::round_i32(140.0 * scale).cast_unsigned();
    let lens = Lens::Oblique {
        scale,
        at: (70.0 * scale, 130.0 * scale),
    };
    let light = Reference::light().expect("a real light");
    let rig = humanoid::rig(identity).expect("a corner of the build space builds");
    let rigging = humanoid::rigging(&rig).expect("the humanoid rigging");
    let (mut brush, mut placement, mut frames) = (Brush::new(), Placement::new(), Frames::new());
    let mut checked = 0;
    for (pose, turn) in poses
        .iter()
        .flat_map(|pose| (0..8u16).map(move |turn| (pose, turn)))
    {
        let posture = rigging.posture(pose).expect("a real posture");
        let facing = Facing(turn * 0x2000 + 0x0900);
        let heading = Heading::of(facing);
        let stance = Stance::new(facing, lens, light).expect("a real stance");
        let placed = posture.place(&stance, &[], &mut placement);
        placed.expect("it places");
        posture.resolve(Resolved::REST, &mut frames);
        let empty = || Surface::new(across, across).expect("a surface");
        let mut drawn = empty();
        draw(&mut drawn, &[], &placement, &mut brush, Veil::NONE);

        // A ring as the lens sees it, whole.
        let seen = |hoop: &Hoop| -> Vec<(i32, i32)> {
            let steps = (0..ROUND).map(|step| f64::from(step) * TAU / f64::from(ROUND));
            let points = steps.map(|angle| {
                let at = lens.land(heading, hoop.surface(angle).0).expect("it lands");
                let snap = |on: f64| mathf::round_i32(on * f64::from(SUBPIXEL));
                (snap(at.x), snap(at.y))
            });
            points.collect()
        };
        let seams = placement
            .sides()
            .flat_map(|side| side.meets().map(move |(other, _)| [side, other]));
        for seam in seams {
            // A part is authored after the one it begins at the end of.
            let mut parts = seam.map(|side| usize::from(side.strip(0).surface));
            parts.sort_unstable();
            let [above, below] =
                parts.map(|part| rig.hoops(&rig.parts()[part], &frames).expect("it carries"));
            let [before, last] = above[above.len() - 2..] else {
                panic!("a part of one ring");
            };
            let fill = |shape: &[&[(i32, i32)]]| {
                let mut mask = empty();
                let white = Color::rgb(255, 255, 255);
                let all = Region {
                    x: 0,
                    y: 0,
                    width: across,
                    height: across,
                };
                mask.fill_interior_subpixel(shape, all, white, &[], &mut ScanScratch::new());
                mask
            };
            let hidden = fill(&[
                &solid(&seen, &before, &last),
                &solid(&seen, &below[0], &below[1]),
            ]);
            // Where each goes on to its next ring is no seam's.
            let beyond = fill(&[&hull(seen(&before)), &hull(seen(&below[1]))]);
            let held = |mask: &Surface, x, y| mask.get(x, y).is_some_and(|held| held.a > 0);
            let within = margin..across - margin;
            for (x, y) in within
                .clone()
                .flat_map(|y| within.clone().map(move |x| (x, y)))
            {
                let inside = || {
                    (y - margin..=y + margin)
                        .flat_map(|y| (x - margin..=x + margin).map(move |x| (x, y)))
                        .all(|(x, y)| held(&hidden, x, y))
                };
                if !held(&hidden, x, y) || held(&beyond, x, y) || !inside() {
                    continue;
                }
                checked += 1;
                let drawn = drawn.get(x, y).expect("a pixel").a;
                assert_eq!(
                    drawn,
                    u8::MAX,
                    "({x}, {y}) of {identity:?} facing {facing:?} in {pose:?}"
                );
            }
        }
    }
    checked
}

/// A figure seen through is no stronger than its tone where its strips or its surfaces meet,
/// which laid twice it would be.
#[test]
fn a_figure_seen_through_is_laid_once() {
    const UPPER: [Ring; 2] = [
        Ring::new(Body::ORIGIN, 12.0, 12.0),
        Ring::new(Body::new(0.0, 0.0, -30.0), 12.0, 12.0).bound(1.0),
    ];
    const LOWER: [Ring; 2] = [
        Ring::new(Body::ORIGIN, 12.0, 12.0),
        Ring::new(Body::new(0.0, 0.0, -25.0), 12.0, 12.0),
    ];
    let tone = Color::rgba(200, 100, 0, 128);
    let limits = Limits::hinge(1.0).expect("a real limit");
    let (top, below) = (JointId::new(0), JointId::new(1));
    let part = |joint, rings| Part::new(joint, Body::ORIGIN, rings, Tint::Skin);
    let rig = Rig::new(
        &[
            Joint::new(None, Body::new(0.0, 0.0, 60.0), limits),
            Joint::new(Some(top), Body::new(0.0, 0.0, -30.0), limits),
        ],
        &[
            part(top, &UPPER).expect("a real part").spanning(below),
            part(below, &LOWER).expect("a real part"),
        ],
        &[],
        Tints::new([tone; Tint::COUNT]),
    )
    .expect("a rig");
    let lens = Lens::Oblique {
        scale: 1.0,
        at: (48.0, 80.0),
    };
    let light = Reference::light().expect("a real light");
    let stance = Stance::new(Facing(0x4000), lens, light).expect("a real stance");
    let mut placement = Placement::new();
    Posture::rest(&rig)
        .place(&stance, &[], &mut placement)
        .expect("it places");
    let meets = placement.sides().flat_map(Side::meets).count();
    assert_eq!(meets, 1, "the two share a seam");
    let mut surface = Surface::new(SIDE, SIDE).expect("a surface");
    draw(&mut surface, &[], &placement, &mut Brush::new(), Veil::NONE);
    let most = surface.pixels().iter().map(|pixel| pixel.a).max();
    assert_eq!(most, Some(tone.a));
}

/// Nothing is drawn where nothing was placed, so an empty placement is not a
/// cleared surface either.
#[test]
fn an_empty_placement_paints_nothing() {
    let mut surface = Surface::new(SIDE, SIDE).expect("a surface");
    let mut brush = Brush::new();
    draw(&mut surface, &[], &Placement::new(), &mut brush, Veil::NONE);
    assert!(surface.pixels().iter().all(|pixel| pixel.a == 0));
}

/// The budget the shipped figure is held to, so a rig cannot quietly become
/// the frame's cost centre.
#[test]
fn the_shipped_figure_stays_inside_its_outline_budget() {
    let measured = cost(&placed(0.8));
    assert!(
        measured.points <= MAX_FIGURE_POINTS,
        "the humanoid traces {} outline points",
        measured.points
    );
    assert!(measured.points > 0 && measured.fill_area > 0.0);
}

/// The cost is the scan converter's, so it scales with the drawn size the
/// way the filling does: twice the scale is four times the area and the same
/// outline points.
#[test]
fn the_fill_cost_follows_the_drawn_size_and_the_point_count_does_not() {
    let measured = |scale| {
        let placement = placed(scale);
        let mut beneath = 0.0;
        for side in placement.sides() {
            beds(
                side,
                &mut <[Outline; BANDS]>::default(),
                |_, within, _, _| {
                    beneath += f64::from(within.width) * f64::from(within.height);
                },
            );
        }
        let cost = cost(&placement);
        (cost.points, cost.fill_area - beneath, beneath)
    };
    let (small, large) = (measured(0.5), measured(1.0));
    assert_eq!(small.0, large.0, "points do not depend on size");
    // Every outline point is snapped to the converter's own sub-pixel grid,
    // so the areas agree to that quantisation rather than exactly.
    let ratio = large.1 / small.1;
    assert!(
        (ratio - 4.0).abs() < 0.05,
        "doubling the scale multiplied the area by {ratio}"
    );
    // What is looked over beneath the seams is whole pixels, so it grows by less.
    assert!(
        small.2 > 0.0 && large.2 > small.2 && large.2 < small.2 * 4.0,
        "{} beside {}",
        large.2,
        small.2
    );
}

/// Every colour the figure paints with is one of its declared tones at one
/// of the painter's own shading steps — which is what keeps the palette from
/// drifting a shade at a time and what lets a harness check it by equality.
#[test]
fn the_figure_paints_only_in_shades_of_its_own_palette() {
    let tints = human().tints();
    for strip in placed(0.8).strips() {
        let known = Tint::ALL
            .iter()
            .map(|tint| tints.get(*tint))
            .flat_map(|base| (0..LEVELS).map(move |level| mesh::shaded(base, level)))
            .any(|tone| tone == strip.color);
        assert!(known, "{:?} is no shade of a declared tone", strip.color);
    }
}

/// A surface turned toward the light is drawn lighter than the same surface
/// turned away from it, which is the whole of what makes a limb read as
/// round rather than flat.
#[test]
fn a_surface_is_lighter_where_it_faces_the_light() {
    let placement = placed(0.8);
    let mut lightest = 0u32;
    let mut darkest = u32::MAX;
    for strip in placement.strips() {
        let sum = u32::from(strip.color.r) + u32::from(strip.color.g) + u32::from(strip.color.b);
        lightest = lightest.max(sum);
        darkest = darkest.min(sum);
    }
    assert!(
        lightest > darkest,
        "every strip came out at one tone, so nothing is shaded"
    );
}

/// A veil mixes every stroke toward its tone by its amount and keeps each
/// stroke's own alpha; clear air changes nothing.
#[test]
fn a_veil_mixes_every_stroke_toward_its_tone() {
    let stroke = Color::rgba(200, 100, 0, 180);
    assert_eq!(Veil::NONE.over(stroke), stroke);
    let mist = Veil {
        tone: Color::rgb(0, 100, 200),
        amount: 255,
    };
    assert_eq!(mist.over(stroke), Color::rgba(0, 100, 200, 180));
    let half = Veil {
        tone: Color::rgb(0, 100, 200),
        amount: 128,
    };
    let seen = half.over(stroke);
    assert!(seen.r < 200 && seen.r > 0 && seen.b > 0 && seen.b < 200);
    assert_eq!((seen.g, seen.a), (100, 180));

    // Drawn through a veil, a figure's pixels move toward the tone.
    let figure = Reference::new(
        &crate::reference::identity(crate::species::Species::Human).expect("a record"),
    )
    .expect("builds");
    let mut placement = Placement::new();
    let cell = crate::reference::Cell {
        kind: crate::motion::Kind::Idle,
        step: 0,
        facing: Facing(0x4000),
    };
    figure
        .place(cell, 0.5, (32.0, 58.0), &mut placement)
        .expect("places");
    let mut clear = Surface::new(64, 64).expect("a surface");
    let mut veiled = Surface::new(64, 64).expect("a surface");
    let mut brush = Brush::new();
    draw(&mut clear, &[], &placement, &mut brush, Veil::NONE);
    draw(&mut veiled, &[], &placement, &mut brush, mist);
    let toward = |surface: &Surface| {
        surface
            .pixels()
            .iter()
            .filter(|pixel| pixel.a == 255)
            .map(|pixel| u64::from(pixel.b))
            .sum::<u64>()
    };
    assert!(
        toward(&veiled) > toward(&clear),
        "the veil did not reach the figure"
    );
}

/// The reference human at rest on level ground, seen through a perspective
/// camera that frames it in a [`SIDE`]-pixel square.
fn seen(camera: &Perspective) -> Placement {
    let rig = human();
    let rigging = humanoid::rigging(&rig).expect("the humanoid rigging");
    let posture = rigging.posture(&Pose::REST).expect("a rest posture");
    let light = Reference::light().expect("a real light");
    let lens = Lens::Perspective {
        camera,
        ground: [0.0, 0.0, 0.0],
        units: 24.0,
    };
    let stance = Stance::new(Facing(0x2000), lens, light).expect("a real stance");
    let mut placement = Placement::new();
    posture
        .place(&stance, &[], &mut placement)
        .expect("it places");
    placement
}

/// A camera six metres south of the origin and above it, looking at it.
fn framing() -> Perspective {
    let (sin, cos) = (mathf::sin(0.5), mathf::cos(0.5));
    let distance = 6144.0;
    Perspective::new(
        [0.0, distance * cos, distance * sin],
        [0.0, -cos, -sin],
        [1.0, 0.0, 0.0],
        [0.0, sin, -cos],
        150.0,
        (96, 140),
        256.0,
    )
    .expect("a camera")
}

/// Make every pixel of `rows` hold the nearest depth there is.
fn nearest_over(depth: &mut DepthBuffer, rows: u32) {
    let corner = |x: u32, y: u32| MeshVertex {
        x: i32::try_from(x * 256).expect("small"),
        y: i32::try_from(y * 256).expect("small"),
        depth: Depth::NEAREST,
    };
    let height = depth.height();
    for mut band in depth.bands_mut(height) {
        for corners in [
            [corner(0, 0), corner(SIDE, 0), corner(0, rows)],
            [corner(SIDE, 0), corner(SIDE, rows), corner(0, rows)],
        ] {
            Triangle::new(corners).expect("a triangle").fill(
                &mut band,
                DepthTest::OPAQUE,
                EdgeRecord::Skip,
                |_| true,
            );
        }
    }
}

/// What lies beneath a surface's strips is hidden wherever one of them is, so it is nowhere
/// nearer than that one at its corners, and is no further behind than the surface is deep.
#[test]
fn what_lies_beneath_a_surface_is_behind_its_every_strip() {
    let camera = framing();
    let placement = seen(&camera);
    for side in placement.sides() {
        for strip in side.strips() {
            for &(x, y) in strip.near.iter().chain(strip.far) {
                let [x, y] = [x, y].map(|at| f64::from(at) / f64::from(SUBPIXEL));
                let (bed, strip) = (side.beneath().over(x, y), strip.plane.over(x, y));
                // A corner is held to an eighth of a pixel, along which a depth turns by
                // less than a surface is deep.
                assert!(bed <= strip * (1.0 + 2e-3), "{bed} is nearer than {strip}");
                assert!(bed >= strip * 0.9, "{bed} is far behind {strip}");
            }
        }
    }
}

/// In a scene a figure is drawn exactly where nothing nearer stands, and
/// not at all where something does.
#[test]
fn a_figure_in_a_scene_hides_behind_what_is_nearer() {
    let camera = framing();
    let placement = seen(&camera);
    assert!(!placement.is_empty());
    let mut brush = Brush::new();
    let mut alone = Surface::new(SIDE, SIDE).expect("a surface");
    figure(&mut alone, &placement, &mut brush, Veil::NONE);

    let mut scene = DepthBuffer::new();
    assert!(scene.reset(SIDE, SIDE));
    let mut open = Surface::new(SIDE, SIDE).expect("a surface");
    figure_occluded(&mut open, &placement, &scene, &mut brush, Veil::NONE);
    assert_eq!(
        open.pixels(),
        alone.pixels(),
        "an empty scene hid something"
    );

    let half = SIDE / 2;
    nearest_over(&mut scene, half);
    let mut hidden = Surface::new(SIDE, SIDE).expect("a surface");
    figure_occluded(&mut hidden, &placement, &scene, &mut brush, Veil::NONE);
    let (mut shown, mut covered) = (0, 0);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let got = hidden.get(x, y).expect("a pixel");
            if y < half {
                assert_eq!(got.a, 0, "drawn behind something nearer at {x},{y}");
                covered += usize::from(alone.get(x, y).expect("a pixel").a > 0);
            } else {
                assert_eq!(got, alone.get(x, y).expect("a pixel"), "at {x},{y}");
                shown += usize::from(got.a > 0);
            }
        }
    }
    assert!(
        shown > 0 && covered > 0,
        "the figure must straddle the split"
    );
}

/// A shadow in a scene lies on its ground and is hidden by anything nearer.
#[test]
fn a_shadow_in_a_scene_hides_behind_what_is_nearer() {
    let shadow = Placed {
        x: 48.0,
        y: 48.0,
        turn: 0.0,
        shape: Shape::Superellipse {
            rx: 30.0,
            ry: 30.0,
            square: 0.0,
        },
        color: Color::rgb(0x10, 0x10, 0x10),
        seed: 0,
    };
    let mut brush = Brush::new();
    let mut scene = DepthBuffer::new();
    assert!(scene.reset(SIDE, SIDE));
    let plane = DepthPlane::flat(Depth(1000));
    let mut alone = Surface::new(SIDE, SIDE).expect("a surface");
    ground(&mut alone, &[shadow], &mut brush, Veil::NONE);
    nearest_over(&mut scene, SIDE / 2);
    let mut hidden = Surface::new(SIDE, SIDE).expect("a surface");
    ground_occluded(
        &mut hidden,
        &[shadow],
        plane,
        &scene,
        &mut brush,
        Veil::NONE,
    );
    for y in 0..SIDE {
        for x in 0..SIDE {
            let got = hidden.get(x, y).expect("a pixel");
            if y < SIDE / 2 {
                assert_eq!(got.a, 0, "a shadow showed through at {x},{y}");
            } else {
                assert_eq!(got, alone.get(x, y).expect("a pixel"), "at {x},{y}");
            }
        }
    }
}
