use super::*;
use crate::frame::Camera;

/// The far coast lies across the water, as far off as it is told to, hills over cliffs; and a
/// view that looks its way has it in sight, and one that looks away has not.
#[test]
fn the_coast_lies_across_the_water() {
    let mesh = coast().expect("a coast");
    assert!(mesh
        .order
        .iter()
        .all(|&at| (at as usize) < mesh.corners.len()));
    let (mut near, mut high) = (f64::MAX, f64::MIN);
    for corner in &mesh.corners {
        let [x, y, z, _] = corner.at.map(f64::from);
        near = near.min(hypot(x, z));
        high = high.max(y);
    }
    assert!((near - COASTS[0].far.0).abs() < 1.0, "{near}");
    assert!((300.0..1_700.0).contains(&high), "{high}");

    let looks = |degrees: f64| {
        let round = degrees * PI / 180.0;
        let ahead = Vec3::new(sin(round), 0.0, -cos(round));
        let camera = Camera::new(Vec3::new(0.0, 60.0, 0.0), ahead, 16.0 / 9.0);
        let shown = seen(camera.ahead, camera.across);
        // Whether any of its corners falls in the picture is what that has to be right about.
        let inside = mesh.corners.iter().any(|corner| {
            let [x, y, z, _] = corner.at.map(f64::from);
            let at = Vec3::new(x, y, z);
            y > 0.0 && camera.sees(at, at)
        });
        assert!(shown || !inside, "{degrees}");
        shown
    };
    for degrees in 0..36u16 {
        looks(10.0 * f64::from(degrees));
    }
    assert!(looks(50.0) && !looks(230.0));
}
