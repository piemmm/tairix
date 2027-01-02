//! The squares hold what is about them, and their texels lie still.

use super::*;

const LIGHT: Vec3 = Vec3::new(0.62, 0.38, -0.686);

fn light() -> Vec3 {
    LIGHT.normalized()
}

#[test]
fn a_square_sees_what_is_about_it_and_nothing_far_aside() {
    let eye = Vec3::new(-120.0, 4.0, -430.0);
    let near = Cast::near(eye, Vec3::new(0.0, 0.0, -1.0), light());
    let ahead = eye + Vec3::new(0.0, 0.0, -10.0);
    assert!(near.reaches(ahead, 0.0) && near.sees(ahead, 0.0));
    // A rock between it and the sun throws a shadow into it, and has none thrown on it.
    let between = ahead + light() * (2.0 * NEAR);
    assert!(near.sees(between, 0.5) && !near.reaches(between, 0.5));
    let beyond = ahead - light() * (2.0 * NEAR);
    assert!(!near.sees(beyond, 0.5) && near.reaches(beyond, 0.5));
    let aside = ahead + Vec3::new(0.0, 60.0, 0.0);
    assert!(!near.sees(aside, 1.0) && !near.reaches(aside, 1.0));
}

/// A place a program takes from one square to the other is where that one sees it itself.
#[test]
fn a_place_is_taken_from_one_square_to_the_other() {
    let eye = Vec3::new(-120.0, 4.0, -430.0);
    let near = Cast::near(eye, Vec3::new(0.6, 0.0, -0.8), light());
    let far = Cast::far((Vec3::new(-40.0, 12.0, -470.0), 90.0), light());
    let [times, x, y, z] = far.onto(&near).map(f64::from);
    let place = Vec3::new(-117.0, 2.5, -441.0);
    let (wide, fine) = (far.seen(place - far.middle), near.seen(place - near.middle));
    for ((wide, fine), more) in wide.into_iter().zip(fine).zip([x, y, z]) {
        assert!((wide * times + more - fine).abs() < 1e-3, "{wide} {fine}");
    }
    assert!(fine.iter().all(|part| part.abs() < 1.0));
}

/// Where a texel's edge lies on the ground moves by less than a tenth of it from one frame to
/// the next, as the eye moves and the sun turns, but where the square takes a new place to
/// lie from.
#[test]
fn texels_lie_still_as_the_eye_moves_and_the_sun_turns() {
    let place = Vec3::new(-118.0, 1.0, -436.0);
    let share = |frame: u32| {
        let t = f64::from(frame) / 60.0;
        // As fast as the journey goes, and as its sun sinks.
        let eye = Vec3::new(-142.0 + 5.0 * t, 3.2, -420.0 - 9.0 * t);
        let high = 0.16 - 0.0075 * t;
        let toward = Vec3::new(mathf::cos(high), mathf::sin(high), 0.0);
        let near = Cast::near(eye, Vec3::new(0.3, 0.0, -0.95).normalized(), toward);
        let [x, y, _] = near.seen(place - near.middle);
        [x, y].map(|at| {
            let texels = 0.5 * at * f64::from(SIDE);
            texels - mathf::floor(texels)
        })
    };
    let mut jumps = 0;
    for frame in 0..120 {
        let (before, after) = (share(frame), share(frame + 1));
        let moved = before.iter().zip(after).map(|(before, after)| {
            let by = (after - before).abs();
            by.min(1.0 - by)
        });
        jumps += u32::from(moved.fold(0.0, f64::max) > 0.1);
    }
    assert!(jumps <= 6, "{jumps} jumps in two seconds");
}

/// The far square's size holds while what is looked at comes a little nearer, and is never
/// less than it takes to hold it.
#[test]
fn the_far_square_reaches_by_steps() {
    let over = |off: f64| Cast::far((Vec3::splat(0.0), off), light()).over;
    let mut sizes = alloc::vec::Vec::new();
    for step in 0..400 {
        let off = 40.0 + f64::from(step);
        let reach = 1.0 / over(off);
        assert!(reach >= clamp(0.62 * off, FAR.0, FAR.1) - 1e-6, "{off}");
        assert!(reach <= FAR.1 + 1e-6);
        if sizes.last() != Some(&reach) {
            sizes.push(reach);
        }
    }
    assert!(sizes.len() <= 6, "{sizes:?}");
}
