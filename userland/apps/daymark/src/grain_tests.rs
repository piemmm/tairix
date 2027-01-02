use tairix_parallel::{Serial, Threaded};

use super::*;

/// Every layer comes round at its sides, so squares of it laid side by side show no seam; and
/// what was learnt of the wallpaper is neither flat nor bare.
#[test]
fn every_layer_tiles() {
    for of in LAYERS {
        for step in 0..16u16 {
            let along = f64::from(step) / 16.0;
            for (near, far) in [((along, 0.0), (along, 1.0)), ((0.0, along), (1.0, along))] {
                let ((high, light), (high_far, light_far)) = (of.at(near), of.at(far));
                assert!((high - high_far).abs() < 1e-6, "{of:?} {near:?}");
                assert!((light - light_far).abs() < 1e-6, "{of:?} {near:?}");
            }
        }
        let lights: Vec<f64> = (0..400u16)
            .map(|at| {
                of.at((f64::from(at % 20) / 20.0, f64::from(at / 20) / 20.0))
                    .1
            })
            .collect();
        let most = lights.iter().copied().fold(0.0, f64::max);
        let least = lights.iter().copied().fold(1.0, f64::min);
        assert!(
            (0.0..=1.0).contains(&least) && most <= 1.0,
            "{of:?}: {least} {most}"
        );
        assert!(most - least > 0.08, "{of:?}: {least} {most}");
    }
}

/// A layer's surface tilts as its heights rise and fall about it, and is level all told.
#[test]
fn a_layer_tilts_as_its_heights_rise() {
    let side = 64;
    let runner = Threaded::new(4);
    let grain = Grain::new(side, &runner).expect("made");
    assert_eq!(
        grain.levels(),
        Grain::new(side, &Serial).expect("made").levels()
    );
    let whole = &grain.levels()[0];
    assert_eq!(whole.len(), LAYERS.len() * side * side);
    for (layer, texels) in whole.chunks(side * side).enumerate() {
        let high =
            |column: usize, row: usize| i32::from(texels[(row % side) * side + column % side][3]);
        let mut tilts = 0i64;
        for (at, texel) in texels.iter().enumerate() {
            let (row, column) = (at / side, at % side);
            tilts += i64::from(texel[0]) - 128;
            let falls = high(column + side - 1, row) - high(column + 1, row);
            // A rise of several steps tilts it the way it falls.
            if falls.abs() > 6 {
                assert_eq!(falls > 0, texel[0] > 127, "{layer}: {at}");
            }
        }
        let mean = tilts / i64::try_from(texels.len()).expect("few");
        assert!(mean.abs() <= 2, "{layer}: {mean}");
    }
    let last = grain.levels().last().expect("a level");
    assert_eq!(last.len(), LAYERS.len());
}

#[test]
fn a_side_that_halves_to_no_whole_is_refused() {
    for side in [0, 1, 48] {
        let refused = Grain::new(side, &Serial).err();
        assert_eq!(refused, Some(Refused::Shape), "{side}");
    }
}
