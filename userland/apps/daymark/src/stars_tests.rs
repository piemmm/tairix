use super::*;

/// Every star is a way to look, a colour and a brightness, the brightest known ones first and
/// most of the rest faint; and they are thickest along the Milky Way.
#[test]
fn the_stars_are_few_bright_and_many_faint() {
    let stars = all().expect("stars");
    assert_eq!(stars.len(), BRIGHTEST.len() + STREWN + MILKY);
    for [x, y, z, bright, red, green, blue, twinkle] in &stars {
        assert!((x * x + y * y + z * z - 1.0).abs() < 1e-5);
        assert!(*bright > 0.0 && *bright <= 7.0);
        assert!([red, green, blue, twinkle]
            .iter()
            .all(|&&part| (0.0..=1.0).contains(&part)));
    }
    let bright = stars.iter().filter(|star| star[3] > 1.0).count();
    assert!((5..60).contains(&bright), "{bright}");
    let milky = Frame::around(way(12.857, 27.13));
    let near = stars[BRIGHTEST.len()..].iter().filter(|star| {
        let dir = Vec3::new(star[0].into(), star[1].into(), star[2].into());
        dir.dot(milky.z).abs() < 0.2
    });
    // A fifth of the sky lies so near it.
    assert!(2 * near.count() > STREWN + MILKY);
}

/// The pole star's place stands as high as the land is far north, and the sky turns about it.
#[test]
fn the_sky_stands_over_the_cove_as_it_would() {
    let pole = way(0.0, 90.0);
    assert!((pole.y - 0.82).abs() < 1e-6 && pole.z < 0.0, "{pole:?}");
    for hour in 0..24u16 {
        let level = way(f64::from(hour), 0.0);
        assert!(level.dot(pole).abs() < 1e-6, "{hour}");
    }
}
