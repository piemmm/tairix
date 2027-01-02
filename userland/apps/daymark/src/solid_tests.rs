use alloc::vec::Vec;

use super::*;

fn place(corner: &Corner) -> Vec3 {
    let [x, y, z, _] = corner.at.map(f64::from);
    Vec3::new(x, y, z)
}

/// The tower stands on its foot as high as it should, every corner of every triangle is one it
/// has, and each face looks the way its corners go round.
#[test]
fn the_tower_is_whole_and_faces_outward() {
    let foot = Vec3::new(10.0, 40.0, -7.0);
    let mesh = tower(foot).expect("a tower");
    let places: Vec<Vec3> = mesh
        .corners
        .iter()
        .map(|corner| place(corner) - foot)
        .collect();
    let high = places.iter().map(|at| at.y).fold(f64::MIN, f64::max);
    assert!(high > LAMP + 2.0 && high < LAMP + 9.0, "{high}");
    assert!(places
        .iter()
        .all(|at| at.y > -2.0 && at.x.hypot(at.z) < 7.5));
    let mut outward = 0;
    for three in mesh.order.as_chunks::<3>().0 {
        let [first, second, third] = three.map(|at| places[at as usize]);
        let facing = (second - first).cross(third - first);
        let told = mesh.corners[three[0] as usize].facing;
        let told = Vec3::new(told[0].into(), told[1].into(), told[2].into());
        if facing.length() < 1e-9 {
            continue;
        }
        assert!((told.length() / 127.0 - 1.0).abs() < 0.03, "{told:?}");
        let along = facing.normalized().dot(told.normalized());
        assert!(along.abs() > 0.5, "{three:?}: {along}");
        let middle = (first + second + third) * (1.0 / 3.0);
        let out = Vec3::new(middle.x, 0.0, middle.z);
        outward += usize::from(told.dot(out) > 0.0);
    }
    assert!(outward > mesh.order.len() / 3 / 2, "{outward}");
}

/// The wall is drawn in as it rises, without a step.
#[test]
fn the_wall_narrows_as_it_rises() {
    let radii: Vec<f64> = (0..=20u16)
        .map(|at| wall(WALL * f64::from(at) / 20.0))
        .collect();
    assert!(
        radii.is_sorted_by(|lower, higher| lower > higher),
        "{radii:?}"
    );
    assert!((radii[0] - 5.15).abs() < 1e-9 && radii[20] > 3.5);
}

#[test]
fn a_corner_s_bytes_are_its_parts_in_order() {
    let mut mesh = Mesh::default();
    let paint = Paint::plain(Vec3::new(1.0, 0.0, 0.5));
    let at = mesh.corner(Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 1.0, 0.0), &paint);
    assert_eq!(at, Ok(0));
    let bytes = mesh.corners[0].bytes();
    let word = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|by| bytes[at + by]));
    let place = [1.0f32, 2.0, 3.0, 0.0].map(f32::to_bits);
    assert_eq!([0, 4, 8, 12].map(word), place);
    assert_eq!(bytes[16..], [0, 127, 0, 127, 255, 0, 128, 255]);
}
