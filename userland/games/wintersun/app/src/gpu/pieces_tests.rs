//! A figure's strip covers as triangles exactly what its outline goes round.

extern crate std;

use alloc::vec::Vec;

use tairix_wintersun_figure::frame::Lens;
use tairix_wintersun_figure::humanoid;
use tairix_wintersun_figure::pose::{Param, Pose};
use tairix_wintersun_figure::reference::{self, Reference};
use tairix_wintersun_figure::rig::{Placement, Stance};
use tairix_wintersun_figure::socket::Side;
use tairix_wintersun_figure::species::Species;
use tairix_wintersun_net::value::Facing;

use super::*;

/// Twice the area `round` encloses, its sign which way it goes round.
fn twice(round: &[(i32, i32)]) -> i64 {
    let after = round.iter().cycle().skip(1);
    let cross = |(a, b): (&(i32, i32), &(i32, i32))| {
        i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1)
    };
    round.iter().zip(after).map(cross).sum()
}

/// How far apart the furthest two of `corners` are, by the longer of across and down.
fn longest(corners: [(i32, i32); 3]) -> i64 {
    let [a, b, c] = corners;
    let apart = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs().max((a.1 - b.1).abs());
    i64::from(apart(a, b).max(apart(b, c)).max(apart(c, a)))
}

/// Which way `strip` goes round between every two of its rings, or `None` where its two
/// boundaries cross.
fn winds(strip: &Strip<'_>) -> Option<bool> {
    let sides = strip.near.windows(2).zip(strip.far.windows(2));
    let halves = sides.flat_map(|(near, far)| {
        let quad = [near[0], near[1], far[1], far[0]];
        [[0, 1, 2], [0, 2, 3], [0, 1, 3], [1, 2, 3]].map(|at| twice(&at.map(|at| quad[at])))
    });
    let ways: Vec<_> = halves
        .filter(|&area| area != 0)
        .map(|area| area > 0)
        .collect();
    let first = *ways.first()?;
    ways.iter().all(|&way| way == first).then_some(first)
}

/// Every strip's triangles come to what it goes round, its corners turned out of it or in,
/// and where its two boundaries do not cross none of them lies over another by more than a
/// point is rounded by.
#[test]
fn a_strip_is_covered_once_by_its_triangles() {
    let rig = humanoid::rig(&reference::identity(Species::Human).expect("a record"));
    let rig = rig.expect("a rig");
    let rigging = humanoid::rigging(&rig).expect("a rigging");
    let mut pose = Pose::REST;
    for side in Side::BOTH {
        for (param, turned) in [
            (Param::ElbowBend(side), 0.7),
            (Param::KneeBend(side), 0.6),
            (Param::WristAngle(side), -0.5),
        ] {
            pose.set(param, turned).expect("a real bend");
        }
    }
    let posture = rigging.posture(&pose).expect("a posture");
    let light = Reference::light().expect("a light");
    let lens = Lens::Oblique {
        scale: 1.5,
        at: (100.0, 200.0),
    };
    let mut placement = Placement::new();
    let (mut ends, mut inward) = ([0; 2], 0);
    for turn in 0..16u16 {
        let stance = Stance::new(Facing(turn * 0x1000 + 0x0500), lens, light).expect("a stance");
        posture
            .place(&stance, &[], &mut placement)
            .expect("it places");
        for strip in placement.strips() {
            for (end, corner) in ends.iter_mut().zip(strip.corners) {
                *end += usize::from(corner.is_some());
            }
            let [whole, plain] = [strip.corners, [None; 2]].map(|corners| {
                let outline: Vec<_> = (strip.near.iter().copied())
                    .chain(corners[1])
                    .chain(strip.far.iter().rev().copied())
                    .chain(corners[0])
                    .collect();
                twice(&outline)
            });
            inward += usize::from(whole.abs() < plain.abs());
            let held: Vec<_> = points(&strip).collect();
            let drawn: Vec<_> = triangles(&strip)
                .map(|triangle| triangle.map(|at| held[usize::try_from(at).expect("small")]))
                .collect();
            let sum: i64 = drawn.iter().map(|triangle| twice(triangle)).sum();
            assert_eq!(sum.abs(), whole.abs(), "turned {turn}");
            let Some(clockwise) = winds(&strip) else {
                continue;
            };
            for triangle in drawn {
                let area = twice(&triangle);
                let over = (area > 0) != clockwise && area.abs() > longest(triangle);
                assert!(!over, "{triangle:?} of {strip:?}");
            }
        }
    }
    assert!(
        ends.iter().all(|&end| end > 100),
        "{ends:?} ends have corners"
    );
    assert!(inward > 50, "{inward} strips are turned in");
}
