use alloc::vec::Vec;

use tairix_parallel::{Serial, Threaded};
use tairix_util::mathf::{cos, sin};

use super::*;

const WIND: Wind = Wind {
    speed: 6.2,
    fetch: 55_000.0,
    heading: 0.55,
};

const RUNNER: Threaded = Threaded::new(4);

fn sea(side: usize) -> Sea {
    Sea::new(side, &WIND, &RUNNER).expect("a sea")
}

fn at(sea: &Sea, seconds: f64) -> Surface {
    let mut surface = Surface::default();
    sea.at(seconds, &mut surface, &RUNNER).expect("worked out");
    surface
}

/// What a place of a square is by its waves: how far it is moved across and away, how high
/// it stands, and how it slopes across and away.
type Place = [f64; 5];

/// That of `square` at the place `(x, z)` metres, `seconds` on, each of its waves added to the
/// last: a wave is twice the real part of `h e^(i(k·x - wt))`.
fn summed(square: &Square, (x, z): (f64, f64), seconds: f64) -> Place {
    let mut sum = [0.0; 5];
    for (at, waves) in square.waves.iter().enumerate() {
        let (band, row) = (at / square.kept, at % square.kept);
        for lane in (0..LANES).take(square.kept - band * LANES) {
            let kx = square.wavenumber(band * LANES + lane);
            let kz = square.wavenumber(row);
            let [re, im, _, _, turns, _] = waves.each_ref().map(|part| f64::from(part.0[lane]));
            let phase = kx * x + kz * z - TAU * turns * seconds / PERIOD;
            let (sine, cosine) = (sin(phase), cos(phase));
            let (crest, slope) = (
                2.0 * (re * cosine - im * sine),
                -2.0 * (re * sine + im * cosine),
            );
            let by = 1.0 / fmax(hypot(kx, kz), 1e-9);
            for (sum, part) in sum.iter_mut().zip([
                kx * by * slope,
                kz * by * slope,
                crest,
                kx * slope,
                kz * slope,
            ]) {
                *sum += part;
            }
        }
    }
    sum
}

/// Each place of each square is where its waves, added one by one, have it.
#[test]
fn a_place_is_where_its_waves_have_it() {
    let sea = sea(64);
    let seconds = 17.3;
    let surface = at(&sea, seconds);
    for (which, square) in sea.squares.iter().enumerate() {
        let side = square.side;
        for at in [0, 3, side + 1, side * side / 2 + 5, side * side - 1] {
            let (row, column) = (at / side, at % side);
            let metres = |at: usize| square.length * real(at) / real(side);
            let [x, z, high, across, away] = summed(square, (metres(column), metres(row)), seconds);
            let tilt = surface.tilts[which].0[at].parts();
            for (held, (slope, most)) in
                tilt.iter().zip([across, away].into_iter().zip(MOST[which]))
            {
                let held = f64::from(held * most);
                assert!(
                    (held - slope).abs() < f64::from(most) / 127.0,
                    "{which} {at}: {held} {slope}"
                );
            }
            if let Some(lifts) = surface.lifts.get(which) {
                let chop = f64::from(CHOP);
                let wanted = [chop * x, high, chop * z];
                for (held, wanted) in lifts.0[at].parts().into_iter().zip(wanted) {
                    assert!(
                        (f64::from(held) - wanted).abs() < 2e-3,
                        "{which} {at}: {held} {wanted}"
                    );
                }
            }
        }
    }
}

/// How far a place's surface has folded together and how it bends light are its
/// neighbours' moves' and slopes' differences.
#[test]
fn a_fold_is_where_places_draw_together() {
    let sea = sea(64);
    let surface = at(&sea, 41.0);
    let square = &sea.squares[1];
    let side = square.side;
    let lifts = &surface.lifts[1].0;
    let moved = |column: usize, row: usize| {
        let parts = lifts[(row % side) * side + column % side].parts();
        [parts[0], parts[2]]
    };
    let step = 0.5 * single(real(side) / square.length);
    for (row, column) in [(0, 0), (5, 9), (side - 1, side - 1)] {
        let [left, right] = [moved(column + side - 1, row), moved(column + 1, row)];
        let [before, after] = [moved(column, row + side - 1), moved(column, row + 1)];
        let across = 1.0 + step * (right[0] - left[0]);
        let away = 1.0 + step * (after[1] - before[1]);
        let turned = step * (after[0] - before[0]);
        let folded = across * away - turned * turned - 1.0;
        let held = surface.tilts[1].0[row * side + column].parts()[2] * MOST[1][2];
        assert!(
            (held - folded).abs() < 0.02,
            "{row} {column}: {held} {folded}"
        );
    }
}

/// After its period the sea is as it was, whoever works it out.
#[test]
fn the_sea_comes_round() {
    let sea = sea(64);
    let first = at(&sea, 0.0);
    let round = at(&sea, PERIOD);
    let mut alone = Surface::default();
    sea.at(0.0, &mut alone, &Serial).expect("worked out");
    let later = at(&sea, 1.0);
    for which in 0..SQUARES {
        let of = |surface: &Surface| surface.tilts[which].bytes().to_vec();
        assert_eq!(of(&first), of(&round));
        assert_eq!(of(&first), of(&alone));
        assert_ne!(of(&first), of(&later));
    }
}

/// A square's texels and those of each halving of it, `side` of the first across.
fn levels_of<T>(Halvings(texels): &Halvings<T>, mut side: usize) -> Vec<&[T]> {
    let (mut levels, mut rest) = (Vec::new(), texels.as_slice());
    while !rest.is_empty() {
        let (level, more) = rest.split_at(side * side);
        levels.push(level);
        (rest, side) = (more, side / 2);
    }
    levels
}

/// Each halving's texel but the last's is the mean of four, to the rounding of what they are
/// held by.
#[test]
fn each_halving_is_the_mean_of_four() {
    let sea = sea(64);
    let surface = at(&sea, 8.0);
    for (square, tilts) in sea.squares.iter().zip(&surface.tilts) {
        let levels = levels_of(tilts, square.side);
        for pair in levels[..levels.len() - 1].windows(2) {
            let (fine, coarse) = (pair[0], pair[1]);
            let side = coarse.len().isqrt();
            for (at, texel) in coarse.iter().enumerate() {
                let (row, column) = (2 * (at / side), 2 * (at % side));
                for (part, held) in texel.parts().into_iter().enumerate() {
                    let four = [(0, 0), (0, 1), (1, 0), (1, 1)];
                    let four = four.map(|(down, over)| {
                        fine[(row + down) * 2 * side + column + over].parts()[part]
                    });
                    let mean = 0.25 * four.iter().sum::<f32>();
                    assert!((held - mean).abs() < 1.1 / 127.0, "{held} {mean}");
                }
            }
        }
    }
}

/// Where a pixel covers a quarter of a square or more, all of its waves are in it and it finds
/// the sea level, wherever it lies and at every moment: anything left of them would be another
/// tilt for every pixel, and the far sea's light would flicker.
#[test]
fn from_far_off_the_sea_is_level() {
    for side in [64, 256] {
        let sea = sea(side);
        for seconds in [4.0, 51.0] {
            let surface = at(&sea, seconds);
            for (square, tilts) in sea.squares.iter().zip(&surface.tilts) {
                let levels = levels_of(tilts, square.side);
                let kept = super::levels(square.side.try_into().expect("small"));
                assert_eq!(u32::try_from(levels.len()).expect("few"), kept);
                assert_eq!(levels.last(), Some(&&[Tilt::NOUGHT; 16][..]));
                // No finer one is as empty, or there would be a step in how rough it looks.
                assert!(levels[levels.len() - 2]
                    .iter()
                    .any(|&tilt| tilt != Tilt::NOUGHT));
            }
            for (square, lifts) in sea.squares.iter().zip(&surface.lifts) {
                let levels = levels_of(lifts, square.side);
                assert_eq!(levels.last(), Some(&&[Lift::NOUGHT; 16][..]));
            }
        }
    }
}

/// A wave is the same one, as high and as far on its way, at whatever fineness the sea is
/// summed.
#[test]
fn a_wave_is_the_same_however_finely_it_is_summed() {
    let (coarse, fine) = (sea(64), sea(128));
    for (coarse, fine) in coarse.squares.iter().zip(&fine.squares) {
        let held = |square: &Square, (column, row): (usize, usize)| {
            let waves = &square.waves[column / LANES * square.kept + row];
            waves
                .each_ref()
                .map(|part| part.0[column % LANES].to_bits())
        };
        // The finer keeps as many of no wavenumber and above it, and then those below.
        let among = |at: usize| {
            if 2 * at < coarse.kept {
                at
            } else {
                fine.kept - coarse.kept + at
            }
        };
        let mut waves = 0;
        for column in 0..coarse.kept {
            for row in 0..coarse.kept {
                // The very last wavenumber a square can hold stands for two of a finer one's.
                let ends = |at: usize| 2 * at == coarse.side;
                if ends(kept_at((coarse.side, coarse.kept), column))
                    || ends(kept_at((coarse.side, coarse.kept), row))
                {
                    continue;
                }
                // What lies past the longest it holds each way, the finer alone does.
                let (one, other) = (
                    held(coarse, (column, row)),
                    held(fine, (among(column), among(row))),
                );
                if one[0] != 0 {
                    assert_eq!(one, other, "{column} {row}");
                    waves += 1;
                }
            }
        }
        assert!(waves > 100, "{waves}");
    }
}

/// How rough what a pixel cannot show is, is what the slopes of the waves it cannot show come
/// to; and the longer those may be, the more there is of it.
#[test]
fn what_is_too_short_to_show_is_told_as_rough() {
    let sea = sea(64);
    let lengths = [0.1, 0.5, 2.0, 20.0, 400.0];
    let rough = lengths.map(|length| sea.rough(length));
    assert!(rough.is_sorted(), "{rough:?}");
    let shown = rough[4] - sea.rough(LENGTHS[SQUARES - 1] * 2.0 / 64.0);
    let moments = [3.0, 31.0, 59.0, 97.0];
    let mut slopes = 0.0;
    for seconds in moments {
        let surface = at(&sea, seconds);
        for (which, square) in sea.squares.iter().enumerate() {
            let whole = &surface.tilts[which].0[..square.side * square.side];
            let squares = whole.iter().map(|tilt| {
                let [across, away, ..] = tilt.parts();
                let slope = hypot(
                    f64::from(across * MOST[which][0]),
                    f64::from(away * MOST[which][1]),
                );
                slope * slope
            });
            slopes += squares.sum::<f64>() / real(whole.len());
        }
    }
    let slopes = slopes / real(moments.len());
    assert!((slopes / shown - 1.0).abs() < 0.15, "{slopes} {shown}");
}

/// The waves' turns are followed by short series of their own, to a millionth.
#[test]
fn a_turn_s_sine_and_cosine_are_its_own() {
    for band in 0..500u16 {
        let turns: [f32; LANES] = core::array::from_fn(|lane| {
            f32::from(band) * 0.731 - 180.0 + single(real(lane)) * 0.113
        });
        let (sines, cosines) = turned(Lanes(turns));
        for ((turns, sine), cosine) in turns.into_iter().zip(sines.0).zip(cosines.0) {
            let angle = TAU * (f64::from(turns) - mathf::round(f64::from(turns)));
            assert!((f64::from(sine) - sin(angle)).abs() < 1e-6, "{turns}");
            assert!((f64::from(cosine) - cos(angle)).abs() < 1e-6, "{turns}");
        }
    }
}

#[test]
fn a_sea_of_no_power_of_two_is_refused() {
    for side in [0, LEAST_SIDE / 2, 96, 2 * MOST_SIDE] {
        let refused = Sea::new(side, &WIND, &Serial).err();
        assert_eq!(refused, Some(Refused::Shape), "{side}");
    }
}
