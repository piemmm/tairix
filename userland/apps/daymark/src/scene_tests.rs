use tairix_parallel::{Serial, Threaded};

use super::*;
use crate::land;
use crate::sea::LEAST_SIDE;

const RUNNER: Threaded = Threaded::new(4);

const COARSE: Fineness = Fineness {
    land: 256,
    sea: LEAST_SIDE,
    grain: 16,
};

/// How open a place lies, worked out a look at a time as it is meant: the steepest the land
/// about it rises each way, and what of the sky that leaves.
fn open(land: &Land, here: (f64, f64)) -> f64 {
    let height = land.height(here);
    let ways = (0..WAYS).map(|way| {
        let angle = core::f64::consts::TAU * (real(way) + 0.5) / real(WAYS);
        let steepest = (0..LOOKS).fold(0.0, |steepest: f64, look| {
            let far = 1.4 * mathf::power(1.75, real(look));
            let there = (
                here.0 + far * mathf::cos(angle),
                here.1 + far * mathf::sin(angle),
            );
            steepest.max((land.height(there).max(0.0) - height) / far)
        });
        1.0 - steepest / mathf::sqrt(1.0 + steepest * steepest)
    });
    ways.sum::<f64>() / real(WAYS)
}

/// How open every place lies is what looking about it one look at a time tells, at the land's
/// edge too.
#[test]
fn how_open_the_land_lies_is_what_looking_about_tells() {
    let land = Land::new(COARSE.land, &RUNNER).expect("a land");
    let lies = openness(&land, &RUNNER).expect("worked out");
    let side = COARSE.land / 2;
    assert_eq!(lies.len(), side * side);
    let mut least: f64 = 1.0;
    for at in (0..lies.len())
        .step_by(97)
        .chain([0, side - 1, lies.len() - 1])
    {
        let place = |at: usize, corner: f64| corner + SIDE * (real(at) + 0.5) / real(side);
        let here = (
            place(at % side, land::CORNER.0),
            place(at / side, land::CORNER.1),
        );
        let (held, wanted) = (f64::from(lies[at]), open(&land, here));
        assert!((held - wanted).abs() < 2e-3, "{here:?}: {held} {wanted}");
        least = least.min(held);
    }
    assert!(least < 0.8, "{least}");
}

/// Between the places it is worked out at it is theirs in shares.
#[test]
fn what_lies_between_is_a_share_of_each() {
    let lies: Vec<f32> = (0..16u8).map(f32::from).collect();
    assert!((between(&lies, 8, (3, 3)) - (5.0 + 0.25 + 1.0)).abs() < 1e-6);
    let corner = between(&lies, 8, (0, 0));
    assert!(corner.abs() < 1e-6, "{corner}");
    let level = between(&[2.0; 16], 8, (5, 6));
    assert!((level - 2.0).abs() < 1e-6, "{level}");
}

/// A frame is the same whichever cores work it out and whatever it held before, and is told
/// along the way how much of the scene is made.
#[test]
fn a_frame_is_its_moment_s_alone() {
    let mut told = Vec::new();
    let (scene, _) = Scene::new(COARSE, &RUNNER, &mut |share| told.push(share)).expect("a scene");
    assert!(told.is_sorted() && told.last() == Some(&1.0), "{told:?}");
    let wanted = Wanted::whole((320, 180));
    let mut again = Frame::default();
    for at in [44.0, 2.0] {
        scene
            .work_out(&Moment::at(at), &wanted, &mut again, &RUNNER)
            .expect("worked out");
    }
    let mut fresh = Frame::default();
    scene
        .work_out(&Moment::at(2.0), &wanted, &mut fresh, &Serial)
        .expect("worked out");
    for (one, other) in again.surface.tilts.iter().zip(&fresh.surface.tilts) {
        assert_eq!(one.bytes(), other.bytes());
    }
    assert_eq!(again.dome.texels, fresh.dome.texels);
    assert_eq!(
        (&again.patches, &again.mirrored),
        (&fresh.patches, &fresh.mirrored)
    );
    assert_eq!(
        (&again.rings, &again.standing),
        (&fresh.rings, &fresh.standing)
    );
    assert_eq!(
        (&again.rocks.lying, &again.rocks.runs),
        (&fresh.rocks.lying, &fresh.rocks.runs)
    );
    assert_eq!(again.grade, fresh.grade);
}

/// By night the moon casts the shadows, the lamp's light is told and stars are drawn; by day
/// the sun does and neither is.
#[test]
fn the_night_is_told_from_the_day() {
    let (scene, _) = Scene::new(COARSE, &RUNNER, &mut |_| ()).expect("a scene");
    let wanted = Wanted::whole((320, 180));
    let mut frame = Frame::default();
    let mut told = |at: f64| {
        let moment = Moment::at(at);
        scene
            .work_out(&moment, &wanted, &mut frame, &RUNNER)
            .expect("worked out");
        let told = frame.told.as_ref().expect("told");
        let toward = told.view.toward.map(f32::to_bits);
        (told.night, told.moon, toward, moment.lights)
    };
    let (night, moon, toward, [sun, _]) = told(2.0);
    assert!(!night && !moon);
    let bits = |of: Vec3| [of.x, of.y, of.z].map(|part| single(part).to_bits());
    assert_eq!(toward, bits(sun.toward));
    let (night, moon, toward, [_, moon_light]) = told(84.0);
    assert!(night && moon);
    assert_eq!(toward, bits(moon_light.toward));
}
