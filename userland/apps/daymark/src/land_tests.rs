use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};

use super::*;

const RUNNER: Threaded = Threaded::new(4);

fn plan() -> Plan {
    Plan::new(&RUNNER).expect("a plan")
}

/// Places all over the land's square, no two rows of them in step.
fn places() -> impl Iterator<Item = Place> {
    (0..4000u16).map(|at| {
        let at = f64::from(at);
        let share = |by: f64| {
            let turn = at * by;
            turn - mathf::floor(turn)
        };
        (
            CORNER.0 + SIDE * share(0.754_877_666),
            CORNER.1 + SIDE * share(0.569_840_291),
        )
    })
}

#[test]
fn a_place_is_as_near_a_line_as_its_nearest_point() {
    let line = Line::new((1.0, 2.0), (5.0, 2.0));
    for (at, far, along) in [
        ((3.0, 4.0), 2.0, 0.5),
        ((0.0, 2.0), 1.0, 0.0),
        ((8.0, 6.0), 5.0, 1.0),
        ((5.0, 2.0), 0.0, 1.0),
    ] {
        let (square, held) = line.near(at);
        assert!((sqrt(square) - far).abs() < 1e-9, "{at:?}");
        assert!((held - along).abs() < 1e-9, "{at:?}");
    }
}

/// A place is inside an outline by how far it is from its edge, and outside it by as much the
/// other way, whichever way round the outline goes.
#[test]
fn inside_an_outline_is_told_from_outside() {
    let corners = [
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 6.0),
        (4.0, 6.0),
        (4.0, 3.0),
        (0.0, 3.0),
    ];
    let round = |corners: &[Place]| -> Vec<Line> {
        let next = corners.iter().cycle().skip(1);
        corners
            .iter()
            .zip(next)
            .map(|(&from, &to)| Line::new(from, to))
            .collect()
    };
    let mut other = corners;
    other.reverse();
    for outline in [round(&corners), round(&other)] {
        for (at, far) in [
            ((7.0, 3.0), 3.0),
            ((2.0, 1.0), 1.0),
            ((2.0, 5.0), -2.0),
            ((-3.0, 1.5), -3.0),
            ((7.0, 3.000_001), 2.999_999),
            ((13.0, 10.0), -5.0),
        ] {
            let held = inside(&outline, at);
            assert!((held - far).abs() < 1e-6, "{at:?}: {held} {far}");
        }
    }
}

/// The grid that tells the road is not near is never wrong: wherever the ground is moved for
/// it, the road is looked for and found.
#[test]
fn the_road_is_found_wherever_it_moves_the_ground() {
    let plan = plan();
    let mut near = 0;
    let along = plan.road.iter().flat_map(|(line, ..)| {
        // Places about each line of it, out to where it stops mattering and past that.
        (0..40u16).map(move |step| {
            let (turn, off) = (f64::from(step) * 2.4, 0.4 * f64::from(step));
            let (x, z) = (line.from.0 + 0.5 * line.by.0, line.from.1 + 0.5 * line.by.1);
            (x + off * mathf::cos(turn), z + off * mathf::sin(turn))
        })
    });
    for at in along.chain(places()) {
        let found = plan.road(at);
        let (far, high) = nearest(&plan.road, at);
        let wanted = (far < MOVED).then_some((far, high));
        assert_eq!(found, wanted, "{at:?}");
        near += usize::from(found.is_some());
    }
    assert!(near > 1000, "{near}");
}

/// A cart could be driven all along the road: it climbs no steeper than one in eight, and is
/// level from side to side.
#[test]
fn the_road_is_one_a_cart_could_take() {
    let land = Land::new(1024, &RUNNER).expect("the land");
    let plan = plan();
    for (line, _, climb) in &plan.road {
        let long = hypot(line.by.0, line.by.1);
        assert!(climb.abs() / long < 0.125, "{climb} over {long}");
        let middle = (line.from.0 + 0.5 * line.by.0, line.from.1 + 0.5 * line.by.1);
        let side = (-line.by.1 / long, line.by.0 / long);
        let at = |off: f64| land.height((middle.0 + off * side.0, middle.1 + off * side.1));
        let lean = (at(1.5) - at(-1.5)).abs() / 3.0;
        // The tower's own level ground, which the road starts from, is not its.
        if hypot(middle.0 - TOWER.0, middle.1 - TOWER.1) > APRON + BANKED {
            assert!(lean < 0.12, "{middle:?} leans {lean}");
        }
    }
}

/// The land passes near the heights the wallpaper shows, stands over the sea where the coast
/// says and under it where that does not, and is the same whichever cores work it out.
#[test]
fn the_land_lies_as_its_plan_has_it() {
    let land = Land::new(256, &RUNNER).expect("the land");
    let alone = Land::new(256, &Serial).expect("the land");
    assert_eq!(land.heights(), alone.heights());
    assert_eq!(land.covers(), alone.covers());
    for &(x, z, high) in &HEIGHTS {
        let held = land.height((x, z));
        assert!((held - high).abs() < 16.0, "{x} {z}: {held} {high}");
    }
    let plan = plan();
    for at in places() {
        let (inland, sand) = (plan.inland(at), plan.sand(at));
        // Rocks carve the edge in and out by no more than this.
        if inland > 32.0 && sand < -34.0 {
            assert!(land.height(at) > 0.0, "{at:?}");
        } else if inland < -32.0 && sand < -34.0 {
            assert!(land.height(at) < 0.0, "{at:?}");
        }
    }
    let over = land.height((TOWER.0, TOWER.1));
    assert!((over - TOWER_GROUND).abs() < 0.5, "{over}");
}

/// What covers a place is shares of one, the road where the road is and sand on the beach.
#[test]
fn the_ground_is_covered_by_what_lies_there() {
    let land = Land::new(1024, &RUNNER).expect("the land");
    let plan = plan();
    let middle = plan.road.len() / 2;
    let (line, ..) = plan.road[middle];
    let cover = land.cover(land.nearest(line.from));
    assert!(cover.road > 0.9 && cover.rock < 0.1, "{cover:?}");
    let sand = land.cover(land.nearest((112.0, -262.0)));
    assert!(sand.sand > 0.8, "{sand:?}");
    for [rock, sand, road] in land.covers() {
        let sum = [rock, sand, road]
            .map(|&share| u16::from(share))
            .iter()
            .sum::<u16>();
        assert!(sum <= 2 * 255 + 1, "{rock} {sand} {road}");
    }
}

/// The ground faces straight up where it is level and away from a slope where it is not.
#[test]
fn the_ground_faces_away_from_its_slope() {
    let mut land = Land::new(64, &RUNNER).expect("the land");
    let cell = land.cell();
    for (at, height) in land.heights.iter_mut().enumerate() {
        *height = mathf::single(0.5 * cell * real(at % 64));
    }
    let facing = land.facing((20, 20));
    let wanted = Vec3::new(-0.5, 1.0, 0.0).normalized();
    assert!((facing - wanted).length() < 1e-6, "{facing:?}");
    land.heights.fill(3.0);
    assert_eq!(land.facing((0, 63)), Vec3::new(0.0, 1.0, 0.0));
    assert!((land.height((CORNER.0 - 50.0, CORNER.1)) - 3.0).abs() < 1e-6);
}
