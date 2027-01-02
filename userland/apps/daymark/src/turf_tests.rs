use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use tairix_parallel::Threaded;

use super::*;

const RUNNER: Threaded = Threaded::new(4);

/// Each cut is the first tufts of the one nearer, its blades thinned to fewer corners; and a
/// tuft is gone no farther off than where the cuts that hold it end.
#[test]
fn a_farther_cut_is_part_of_the_nearer() {
    let cuts = [0, 1, 2].map(|which| Blades::new(which).expect("blades"));
    for (cut, blades) in CUTS.iter().zip(&cuts) {
        assert_eq!(blades.corners.len(), cut.tufts * BLADES * cut.corners);
        assert!(!blades.order.is_empty() && blades.order.len().is_multiple_of(3));
        let most = blades.order.iter().max().copied().map(usize::from);
        assert!(most < Some(blades.corners.len()));
    }
    let root = |which: usize, blade: usize| {
        let corner = cuts[which].corners[blade * CUTS[which].corners];
        [corner[0], corner[1], corner[2], corner[3]]
    };
    for blade in 0..CUTS[2].tufts * BLADES {
        assert_eq!(root(0, blade), root(1, blade));
        assert_eq!(root(0, blade), root(2, blade));
    }
    for tuft in 0..CUTS[0].tufts {
        let far = gone(tuft);
        let held = CUTS.iter().filter(|cut| tuft < cut.tufts);
        let last = held.map(|cut| cut.far).fold(0.0, f64::max);
        assert!((4.5..=last).contains(&far), "{tuft}: {far} {last}");
    }
}

/// Turf is laid on the ground about the eye, each square once, and none on rock, sand, the
/// road or the sea's edge; nor where the eye is too high to see a blade.
#[test]
fn turf_is_laid_once_where_it_grows() {
    let land = Land::new(1024, &RUNNER).expect("a land");
    let moment = crate::journey::Moment::at(44.0);
    let camera = Camera::new(moment.eye, moment.ahead, 16.0 / 9.0);
    let mut turf = Laid::default();
    turf.lay(&land, &camera, |at, _| at.x > moment.eye.x)
        .expect("laid");
    let mut middles = BTreeSet::new();
    for (cut, lists) in turf.0.iter().enumerate() {
        for (shaded, list) in lists.iter().enumerate() {
            for square in list {
                let (x, z) = (f64::from(square[0]), f64::from(square[1]));
                assert!(
                    middles.insert([square[0].to_bits(), square[1].to_bits()]),
                    "{x} {z}"
                );
                assert_eq!(x > moment.eye.x, shaded == 1, "{x} {z}");
                let ground = land.height((x, z));
                let away = (Vec3::new(x, ground, z) - moment.eye).length() - 0.7 * SQUARE;
                assert!(away < CUTS[cut].far, "{x} {z}: {away}");
                assert!(cut == 0 || away >= CUTS[cut - 1].far, "{x} {z}: {away}");
                assert!(ground >= 3.0 && !bare(&land, (x, z)), "{x} {z}");
                // Its sides lie along the ground's, a square long.
                let [across, down] = [[square[4], square[5]], [square[6], square[7]]];
                let sides: f32 = across
                    .iter()
                    .zip(down)
                    .map(|(one, other)| one * other)
                    .sum();
                assert!(sides.abs() < 1e-3);
                let long = across.iter().map(|part| part.abs()).sum::<f32>();
                assert!((f64::from(long) - SQUARE).abs() < 1e-3);
            }
        }
    }
    assert!(middles.len() > 40, "{}", middles.len());
    let high = Camera::new(moment.eye + Vec3::new(0.0, 60.0, 0.0), moment.ahead, 1.8);
    turf.lay(&land, &high, |_, _| false).expect("laid");
    let all: Vec<usize> = turf.0.iter().flatten().map(Vec::len).collect();
    assert!(all.iter().all(|&count| count == 0), "{all:?}");
}
