use super::*;
use tairix_parallel::Threaded;

/// The journey ends where it began, and goes on from there as it did.
#[test]
fn the_journey_comes_round() {
    for into in [0.0, 13.5, 77.0] {
        let (first, later) = (Moment::at(into), Moment::at(into + 3.0 * LENGTH));
        assert_eq!((first.eye, first.ahead), (later.eye, later.ahead));
        assert!((first.seconds - later.seconds).abs() < 1e-9);
    }
    let (last, first) = (Moment::at(LENGTH - 1e-3), Moment::at(0.0));
    assert!((last.eye - first.eye).length() < 0.1);
    assert!((last.ahead - first.ahead).length() < 0.01);
    assert!((last.shown - first.shown).abs() < 0.01);
    assert!(last.lights[0].toward.dot(first.lights[0].toward) > 0.9999);
}

/// Nothing leaps from one frame to the next: not the eye, nor the way it looks, nor a light.
#[test]
fn nothing_in_it_leaps() {
    let mut before = Moment::at(0.0);
    for frame in 1..=7200u16 {
        let here = Moment::at(f64::from(frame) / 60.0);
        let moved = (here.eye - before.eye).length();
        assert!(moved < 1.2, "{frame}: {moved} m");
        let turned = here.ahead.dot(before.ahead);
        assert!(turned > 0.9997, "{frame}: {turned}");
        assert!((here.ahead.length() - 1.0).abs() < 1e-9);
        for (light, (one, other)) in here.lights.iter().zip(&before.lights).enumerate() {
            // One that is down may hurry to where it comes up.
            let cosine = one.toward.dot(other.toward);
            assert!(
                cosine > 0.9999 || one.toward.y < -0.1,
                "{frame}: {light} {cosine}"
            );
        }
        assert!((here.lamp - before.lamp).abs() < 0.1, "{frame}");
        before = here;
    }
}

/// A moment tells how far the eye has come since the frame before, across the join as
/// anywhere, and one with none before it that it has not moved.
#[test]
fn a_moment_tells_how_far_the_eye_has_come() {
    for at in [0.0, 0.01, 12.0, LENGTH - 0.001] {
        let (still, moving) = (Moment::at(at), Moment::at(at).since(0.05));
        assert_eq!(still.come, Vec3::splat(0.0));
        let before = Moment::at(at + LENGTH - 0.05);
        let came = moving.eye - before.eye;
        assert!((moving.come - came).length() < 1e-9, "{at}: {came:?}");
        assert_eq!((still.eye, still.ahead), (moving.eye, moving.ahead));
    }
    let flying = Moment::at(12.0).since(0.05).come.length();
    assert!((0.5..1.5).contains(&flying), "{flying}");
}

/// The eye never goes into the ground or the sea.
#[test]
fn the_eye_stays_over_the_ground() {
    let runner = Threaded::new(4);
    let land = crate::land::Land::new(1024, &runner).expect("the land");
    for step in 0..1200u16 {
        let moment = Moment::at(0.1 * f64::from(step));
        let under = land.height((moment.eye.x, moment.eye.z)).max(0.0);
        let over = moment.eye.y - under;
        assert!(over > 0.9, "{}: {over}", moment.seconds);
    }
}

/// The lamp burns by night and not by day, and both lights are never up at once at their
/// highest.
#[test]
fn the_lamp_burns_by_night() {
    assert!(Moment::at(2.0).lamp < 1e-6);
    assert!(Moment::at(77.0).lamp > 0.99);
    for step in 0..120u16 {
        let moment = Moment::at(f64::from(step));
        let [sun, moon] = moment.lights.map(|light| light.toward.y);
        assert!(sun < 0.3 || moon < 0.3, "{step}: {sun} {moon}");
        assert!(moment.lamp > 0.9 || sun > -0.06, "{step}");
    }
}

/// Looking aside turns the way ahead as far as is asked, never past straight up, and looking
/// nowhere aside changes nothing.
#[test]
fn a_look_aside_turns_the_way_ahead() {
    let moment = Moment::at(10.0);
    let level = |way: Vec3| mathf::atan2(way.z, way.x);
    let aside = moment.aside((0.4, 0.0));
    let turned = level(aside.ahead) - level(moment.ahead);
    let turned = turned - 2.0 * PI * mathf::round(turned / (2.0 * PI));
    assert!((turned - 0.4).abs() < 1e-9, "{turned}");
    assert!((aside.ahead.y - moment.ahead.y).abs() < 1e-9);
    assert_eq!(aside.eye, moment.eye);
    assert_eq!(moment.aside((0.0, 0.0)).ahead, moment.ahead);
    let up = moment.aside((0.0, 9.0)).ahead;
    assert!(up.y > 0.999 && up.y < 1.0, "{up:?}");
}
