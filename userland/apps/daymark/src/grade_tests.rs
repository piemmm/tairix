use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};

use super::*;

const RUNNER: Threaded = Threaded::new(4);

fn grades() -> Grades {
    Grades::new(&RUNNER).expect("the tables")
}

/// What `mixed` shows at each place, each part of ten bits.
fn laid(grades: &Grades, mixed: Mixed) -> Vec<[u32; 3]> {
    let mut out = Vec::new();
    grades.lay(mixed, &mut out).expect("laid");
    let parts = |word: [u8; 4]| {
        let word = u32::from_le_bytes(word);
        [word & 1023, word >> 10 & 1023, word >> 20 & 1023]
    };
    out.into_iter().map(parts).collect()
}

/// A grey's place along the table's diagonal.
fn grey(place: usize) -> usize {
    place * (SIDE * SIDE + SIDE + 1)
}

/// Black stays black and all light white at every hour, the lighter a grey the lighter it is
/// shown, and light as it is keeps greys grey.
#[test]
fn every_hour_keeps_black_black_and_light_light() {
    let grades = grades();
    let mut hours: Vec<Mixed> = (-30..90)
        .step_by(7)
        .map(|sine| Mixed::at(0.01 * f64::from(sine)))
        .collect();
    hours.push(Mixed::PLAIN);
    for mixed in hours {
        let table = laid(&grades, mixed);
        let first = table[0];
        assert!(first.iter().all(|&part| part < 24), "{mixed:?}: {first:?}");
        let last = table[grey(SIDE - 1)];
        // By night the whitest light is as warm as the lamp's.
        assert!(last.iter().all(|&part| part > 860), "{mixed:?}: {last:?}");
        for place in 1..SIDE {
            let [darker, lighter] = [table[grey(place - 1)], table[grey(place)]];
            // A tint over the shades may bend the very darkest a step or two.
            let rises = darker
                .iter()
                .zip(lighter)
                .all(|(&darker, lighter)| lighter + 2 >= darker);
            assert!(rises, "{mixed:?}: {darker:?} {lighter:?}");
        }
    }
    let plain = laid(&grades, Mixed::PLAIN);
    for place in 0..SIDE {
        let [red, green, blue] = plain[grey(place)];
        let apart = red.max(green).max(blue) - red.min(green).min(blue);
        assert!(apart <= 1, "{place}: {red} {green} {blue}");
    }
}

/// As the sun sinks one hour passes into the next with no leap.
#[test]
fn the_hours_pass_into_one_another() {
    let grades = grades();
    let mut before: Option<Vec<[u32; 3]>> = None;
    for step in 0..240u16 {
        let sine = 0.9 - 0.005 * f64::from(step);
        let here = laid(&grades, Mixed::at(sine));
        if let Some(before) = before {
            let apart = before.iter().zip(&here).flat_map(|(one, other)| {
                one.iter()
                    .zip(other)
                    .map(|(one, other)| one.abs_diff(*other))
            });
            let most = apart.max().unwrap_or(0);
            assert!(most < 60, "{sine}: {most}");
        }
        before = Some(here);
    }
    assert_ne!(Mixed::at(0.6), Mixed::at(-0.2));
}

/// The tables are the same whichever cores work them out, and their sides' places stand for
/// light from none to the most, each more than the last.
#[test]
fn the_tables_are_any_cores() {
    let (one, many) = (Grades::new(&Serial).expect("the tables"), grades());
    assert_eq!(one.tables, many.tables);
    let lights: Vec<f64> = (0..SIDE).map(stands_for).collect();
    assert!(lights.is_sorted_by(|one, next| one < next));
    assert!(
        lights[0] == 0.0 && (lights[SIDE - 1] - 15.999).abs() < 0.01,
        "{lights:?}"
    );
}
