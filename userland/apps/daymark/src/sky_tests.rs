use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};
use tairix_util::mathf::from_half;

use super::*;

const RUNNER: Threaded = Threaded::new(4);
const NONE: Vec3 = Vec3::splat(0.0);

fn sky() -> Sky {
    Sky::new(&RUNNER).expect("the tables")
}

/// A light `strong`, its sine `sine` and along `x`.
fn light(sine: f64, strong: f64) -> Light {
    Light {
        toward: Vec3::new(sqrt(1.0 - sine * sine), sine, 0.0),
        strength: Vec3::splat(strong),
    }
}

fn dark() -> Light {
    light(0.5, 0.0)
}

fn laid(sky: &Sky, lights: &[Light; 2], glow: Vec3) -> Dome {
    let mut dome = Dome::default();
    sky.lay(lights, glow, &mut dome, &RUNNER).expect("laid");
    dome
}

/// What `dome` shows the way `(x, z)`, as far out as that is of its rim.
fn shown(dome: &Dome, (x, z): (f64, f64)) -> [f64; 3] {
    let at = |from: f64| {
        let at = mathf::round_i32(f64::midpoint(from / RIM, 1.0) * real(DOME) - 0.5);
        usize::try_from(at).expect("in the picture").min(DOME - 1)
    };
    let texel = dome.texels[at(z) * DOME + at(x)];
    let [red, green, blue, _] = texel.map(|part| f64::from(from_half(u16::from_le_bytes(part))));
    [red, green, blue]
}

/// By day the sky overhead is blue; as the sun sets it is red where that stands and dims all
/// over; and it is dark once the sun is well down.
#[test]
fn the_sky_is_blue_by_day_and_red_where_the_sun_sets() {
    let sky = sky();
    let over = (0.0, 0.0);
    let toward = (0.95, 0.0);
    let day = laid(&sky, &[light(0.7, 1.0), dark()], NONE);
    let [red, green, blue] = shown(&day, over);
    assert!(blue > green && green > red, "{red} {green} {blue}");
    let dusk = laid(&sky, &[light(0.0, 1.0), dark()], NONE);
    let [red, green, blue] = shown(&dusk, toward);
    assert!(red > green && green > blue, "{red} {green} {blue}");
    let away = shown(&dusk, (-0.95, 0.0));
    assert!(red > 2.0 * away[0], "{red} {away:?}");
    let night = laid(&sky, &[light(-0.3, 1.0), dark()], NONE);
    let bright = |dome: &Dome| shown(dome, over)[2];
    assert!(bright(&day) > 5.0 * bright(&dusk));
    assert!(bright(&dusk) > 100.0 * bright(&night));
}

/// Two lights' skies are each other's added, and one too faint to be seen beside the other is
/// left out.
#[test]
fn two_lights_make_the_two_skies_they_make_alone() {
    let sky = sky();
    let (one, other) = (light(0.4, 1.0), light(0.1, 0.5));
    let other = Light {
        toward: Vec3::new(0.0, other.toward.y, other.toward.x),
        ..other
    };
    let alone = [one, other].map(|light| laid(&sky, &[light, dark()], NONE));
    let both = laid(&sky, &[one, other], NONE);
    for at in [(0.0, 0.0), (0.5, 0.4), (-0.7, 0.3), (0.0, 0.95)] {
        let [one, other] = [0, 1].map(|which: usize| shown(&alone[which], at));
        for ((both, one), other) in shown(&both, at).into_iter().zip(one).zip(other) {
            let sum = one + other;
            assert!(
                (both - sum).abs() < 2e-3 * sum + 1e-6,
                "{at:?}: {both} {sum}"
            );
        }
    }
    let faint = Light {
        strength: other.strength * 1e-3,
        ..other
    };
    let beside = laid(&sky, &[one, faint], NONE);
    assert_eq!(beside.texels, alone[0].texels);
}

/// What one frame leaves in a dome is nothing to the next, whoever lays it.
#[test]
fn a_dome_laid_again_is_as_one_laid_afresh() {
    let sky = sky();
    let lights = [light(0.3, 1.0), light(0.2, 0.01)];
    let fresh = laid(&sky, &lights, Vec3::splat(1e-4));
    let mut again = laid(&sky, &[light(0.9, 2.0), dark()], NONE);
    sky.lay(&lights, Vec3::splat(1e-4), &mut again, &Serial)
        .expect("laid");
    assert_eq!(again.texels, fresh.texels);
    let apart = again
        .around
        .as_flattened()
        .iter()
        .zip(fresh.around.as_flattened());
    for (one, other) in apart {
        assert!((one - other).abs() < 1e-6, "{one} {other}");
    }
}

/// A sky as bright every way lights what faces up by all of it, and what faces down by no
/// more than the ground throws back.
#[test]
fn an_even_sky_lights_what_faces_it() {
    let sky = sky();
    let glow = Vec3::new(0.2, 0.3, 0.4);
    let dome = laid(&sky, &[dark(), dark()], glow);
    let [even, _, up, _] = dome.around;
    let wanted = singles(glow * TINT);
    for (part, wanted) in wanted.into_iter().enumerate() {
        let (above, below) = (even[part] + up[part], even[part] - up[part]);
        assert!((above / wanted - 1.0).abs() < 0.02, "{above} {wanted}");
        let bounced = singles(BOUNCED)[part] * wanted;
        assert!((below - bounced).abs() < 0.02 * wanted, "{below} {bounced}");
    }
}

/// The lower a light the less and the redder what reaches the sea; and the clouds are lit for
/// a while once the sea no longer is.
#[test]
fn a_low_light_reaches_the_sea_red_and_then_only_the_clouds() {
    let sky = sky();
    let sea = |sine| sky.reaching(&light(sine, 1.0))[0];
    let (high, low) = (sea(0.8), sea(0.03));
    assert!(high.x > low.x && high.z > low.z, "{high:?} {low:?}");
    assert!(low.x / low.z > 2.0 * high.x / high.z, "{high:?} {low:?}");
    let [sea, clouds] = sky.reaching(&light(-0.02, 1.0));
    assert_eq!(sea, NONE);
    assert!(clouds.x > 0.01, "{clouds:?}");
    let [_, clouds] = sky.reaching(&light(-0.2, 1.0));
    assert_eq!(clouds, NONE);
}

/// How much of a light comes through the air is what its depth takes, worked out again far
/// more finely than the table was.
#[test]
fn what_comes_through_is_what_the_air_leaves() {
    const STEPS: usize = 4000;
    let through = Through::new(&RUNNER).expect("the table");
    for (height, sine) in [(0.05, 0.9), (0.05, 0.2), (3.0, 0.5), (9.0, 0.05)] {
        let (far, stopped) = reach(height, sine);
        assert!(!stopped);
        let depth = (0..STEPS).fold(NONE, |depth, step| {
            let along = far * (real(step) + 0.5) / real(STEPS);
            depth + air(height_along(height, sine, along)).taken
        });
        let wanted = (depth * (-far / real(STEPS))).exp();
        let held = through.at(height, sine);
        for (held, wanted) in [(held.x, wanted.x), (held.y, wanted.y), (held.z, wanted.z)] {
            assert!(
                (held - wanted).abs() < 0.02,
                "{height} {sine}: {held} {wanted}"
            );
        }
    }
}

/// A ray from the sea's level leaves the air above it, and one that looks down meets the
/// ground.
#[test]
fn a_ray_goes_as_far_as_the_air_or_the_ground() {
    assert_eq!(reach(0.0, 1.0), (TOP - GROUND, false));
    let (down, stopped) = reach(2.0, -1.0);
    assert!(stopped && (down - 2.0).abs() < 1e-6, "{down}");
    let (level, stopped) = reach(0.0, 0.0);
    assert!(!stopped && level > 1000.0, "{level}");
    let risen = height_along(0.0, 1.0, 12.0);
    assert!((risen - 12.0).abs() < 1e-6, "{risen}");
}

/// Each texel's look is a unit vector, the zenith in the middle and the horizon round the rim,
/// and their shares are half of all directions.
#[test]
fn the_dome_s_looks_are_the_half_of_all_there_are() {
    let looks: Vec<Look> = (0..DOME * DOME)
        .map(|at| Look::of((at % DOME, at / DOME)))
        .collect();
    let mut up = 0.0;
    let mut wide = 0.0;
    for look in &looks {
        let [x, y, z] = look.dir;
        assert!((x * x + y * y + z * z - 1.0).abs() < 1e-5, "{look:?}");
        up += look.wide * y;
        wide += look.wide;
    }
    // Over a half sphere the mean sine is a half.
    assert!((up / wide - 0.5).abs() < 0.01, "{}", up / wide);
    let middle = looks[DOME / 2 * DOME + DOME / 2];
    assert!(middle.dir[1] > 0.95, "{middle:?}");
    assert!(looks[DOME / 2 * DOME].dir[1] < 1e-3);
}
