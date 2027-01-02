use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};

use super::*;

const RUNNER: Threaded = Threaded::new(4);
const SIDE: usize = 64;
const CELL: f64 = 4.0;

/// How much of a light `toward` which it lies reaches each place of a level land with a wall
/// `high` across its middle, along `x` or along `z`.
fn walled(high: f32, along_x: bool, toward: Vec3) -> Vec<u8> {
    let heights: Vec<f32> = (0..SIDE * SIDE)
        .map(|at| {
            let across = if along_x { at / SIDE } else { at % SIDE };
            if across == SIDE / 2 {
                high
            } else {
                0.0
            }
        })
        .collect();
    let mut out = Vec::from([0; SIDE * SIDE]);
    shadowed(&heights, (SIDE, CELL), toward.normalized(), &mut out);
    out
}

/// A wall throws its shadow away from the light, as far as the light is low, and nowhere else.
#[test]
fn a_wall_s_shadow_lies_as_long_as_the_light_is_low() {
    for (along_x, turned) in [(false, false), (false, true), (true, false), (true, true)] {
        for slope in [0.5, 1.0] {
            // The light lies over the wall from one side or the other.
            let from = if turned { -1.0 } else { 1.0 };
            let toward = if along_x {
                Vec3::new(0.0, slope, from)
            } else {
                Vec3::new(from, slope, 0.0)
            };
            let out = walled(20.0, along_x, toward);
            let at = |off: i32| {
                let across =
                    i32::try_from(SIDE / 2).expect("small") - off * if turned { -1 } else { 1 };
                let across = usize::try_from(across).expect("on the land");
                let index = if along_x {
                    across * SIDE + 9
                } else {
                    9 * SIDE + across
                };
                out[index]
            };
            let long = 20.0 / slope / CELL;
            for off in 1..30 {
                let held = at(off);
                if f64::from(off) < long - 1.0 {
                    assert_eq!(held, 0, "{along_x} {turned} {slope}: {off}");
                } else if f64::from(off) > long + 1.0 {
                    assert_eq!(held, 255, "{along_x} {turned} {slope}: {off}");
                }
                assert_eq!(at(-off), 255, "before the wall: {off}");
            }
        }
    }
}

/// A shadow thrown slantwise lies where the light's own slant takes it.
#[test]
fn a_slanting_light_slants_its_shadow() {
    let mut heights = Vec::from([0.0f32; SIDE * SIDE]);
    for z in 28..=36 {
        heights[z * SIDE + 32] = 30.0;
    }
    let mut out = Vec::from([0; SIDE * SIDE]);
    shadowed(
        &heights,
        (SIDE, CELL),
        Vec3::new(1.0, 0.8, 0.5).normalized(),
        &mut out,
    );
    // Six places from it along `x` its shadow is three along `z`, and as wide as it is.
    let at = |z: usize| out[z * SIDE + 26];
    assert_eq!([26, 29, 32].map(at), [0; 3]);
    assert_eq!([23, 35].map(at), [255; 2]);
    assert_eq!(out[32 * SIDE + 38], 255, "before it");
}

/// The times are the same whichever cores work them out, and weighed they say where the light
/// still is: at first on all but the steepest ground, and on less and less until it sets.
#[test]
fn a_place_is_lit_while_its_light_reaches_it() {
    let land = Land::new(128, &RUNNER).expect("a land");
    let lit = Lit::new(&land, SIDE, &RUNNER).expect("lit");
    let alone = Lit::new(&land, SIDE, &Serial).expect("lit");
    assert_eq!(lit.texels, alone.texels);
    let share = |seconds: f64, by_moon: bool| {
        let weighed = Lit::weighed(seconds, by_moon);
        let held = lit.texels.iter().map(|texel| {
            let sum = (0..3).map(|part| weighed[part] * f64::from(texel[part]) / 255.0);
            clamp(sum.sum::<f64>() + weighed[3], 0.0, 1.0)
        });
        held.sum::<f64>() / real(lit.texels.len())
    };
    let evening = [1.0, 20.0, 40.0, 50.0, EVENING.1].map(|seconds| share(seconds, false));
    assert!(evening[0] > 0.9 && evening[4] < 0.5, "{evening:?}");
    assert!(evening.is_sorted_by(|one, next| one > next), "{evening:?}");
    assert!(share(LENGTH, false) > 0.9, "{}", share(LENGTH, false));
    let moon = share(84.0, true);
    assert!((0.3..1.0).contains(&moon), "{moon}");
    // As the journey comes round nothing jumps.
    let (last, first) = (share(LENGTH, false), share(0.0, false));
    assert!((last - first).abs() < 0.01, "{last} {first}");
}
