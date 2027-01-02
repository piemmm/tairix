use super::*;

/// Where `camera` has `place`: across and down its picture, each from less one to one, and how
/// near.
fn seen(camera: &Camera, place: Vec3) -> [f64; 4] {
    let clip = camera.clip();
    let at = [place.x, place.y, place.z, 1.0];
    core::array::from_fn(|row| {
        let parts = clip.iter().zip(at);
        parts.map(|(column, at)| f64::from(column[row]) * at).sum()
    })
}

/// A place ahead is in the middle; one at the right edge at the right; what is over the view's
/// middle lies above it; and the nearer a place the greater its depth, one at the nearest.
#[test]
fn a_place_is_seen_where_it_lies() {
    let eye = Vec3::new(3.0, 20.0, 5.0);
    let camera = Camera::new(eye, Vec3::new(0.0, 0.0, -1.0), 2.0);
    let at = |place: Vec3| {
        let [x, y, z, w] = seen(&camera, place);
        [x / w, y / w, z / w]
    };
    let near = |one: [f64; 3], other: [f64; 3]| {
        let apart = one
            .iter()
            .zip(other)
            .map(|(one, other)| (one - other).abs());
        assert!(apart.fold(0.0, f64::max) < 1e-4, "{one:?} {other:?}");
    };
    let ahead = camera.ahead;
    near(at(eye + ahead * 10.0), [0.0, 0.0, NEAREST / 10.0]);
    near(
        at(eye + (ahead + camera.across) * 4.0),
        [1.0, 0.0, NEAREST / 4.0],
    );
    near(
        at(eye + (ahead + camera.down) * 4.0),
        [0.0, 1.0, NEAREST / 4.0],
    );
    near(at(eye + ahead * NEAREST), [0.0, 0.0, 1.0]);
    assert!(at(eye + ahead + Vec3::new(0.0, 0.1, 0.0))[1] < 0.0);
}

/// A box is seen where any of it is in the picture, and is not where all of it is past one
/// side.
#[test]
fn a_box_is_seen_where_any_of_it_is() {
    let camera = Camera::new(Vec3::splat(0.0), Vec3::new(1.0, 0.0, 0.0), 1.5);
    let about = |middle: Vec3, half: f64| {
        camera.sees(middle - Vec3::splat(half), middle + Vec3::splat(half))
    };
    assert!(about(Vec3::new(50.0, 0.0, 0.0), 1.0));
    assert!(!about(Vec3::new(-50.0, 0.0, 0.0), 1.0));
    assert!(!about(Vec3::new(50.0, 40.0, 0.0), 5.0));
    assert!(about(Vec3::new(50.0, 40.0, 0.0), 25.0));
    assert!(about(Vec3::splat(0.0), 1.0), "all about the eye");
}

/// Mirrored, a place as far under the sea is seen as far down as the place itself is up.
#[test]
fn a_mirrored_view_has_what_is_under_as_it_is_over() {
    let ahead = Vec3::new(0.3, -0.2, -0.9).normalized();
    let camera = Camera::new(Vec3::new(0.0, 12.0, 0.0), ahead, 1.6);
    let mirrored = camera.mirrored();
    for place in [Vec3::new(4.0, 3.0, -40.0), Vec3::new(20.0, 9.0, -30.0)] {
        let under = Vec3::new(place.x, -place.y, place.z);
        let (over, under) = (seen(&camera, place), seen(&mirrored, under));
        for (over, under) in over.iter().zip(under) {
            assert!((over - under).abs() < 1e-3, "{over} {under}");
        }
    }
}
