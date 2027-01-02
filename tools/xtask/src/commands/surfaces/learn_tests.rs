//! A surface is made of its source's own pieces, and the sky's clouds lie where the picture
//! shows them.

use super::*;

/// A surface `wide` by `tall` of waves that never quite repeat, each pixel from nought to
/// one.
fn waves(wide: usize, tall: usize) -> Grey {
    let of = |at: usize| {
        let (x, y) = (mathf::real(at % wide), mathf::real(at / wide));
        let wave = mathf::sin(0.31 * x + 0.07 * y) + mathf::sin(0.11 * x - 0.27 * y + 1.0);
        mathf::single(0.25 * wave + 0.5)
    };
    Grey {
        wide,
        tall,
        held: (0..wide * tall).map(of).collect(),
    }
}

/// What two pixels beside one another across `of` differ by on the whole: those either side
/// of its edge as it is laid beside itself, and the rest.
fn steps(of: &Grey) -> (f32, f32) {
    let mean = |columns: core::ops::Range<usize>| {
        let count = columns.len() * of.tall;
        let sum: f32 = columns
            .flat_map(|x| (0..of.tall).map(move |y| (x, y)))
            .map(|(x, y)| (of.at(x, y) - of.at((x + 1) % of.wide, y)).abs())
            .sum();
        sum / f32::from(u16::try_from(count).expect("a small square"))
    };
    (mean(of.wide - 1..of.wide), mean(0..of.wide - 1))
}

const HOW: Quilting = Quilting {
    side: 96,
    piece: 32,
    over: 12,
    seed: 9,
};

/// A quilted square is as smooth across its own edges, laid beside itself, as anywhere
/// else, and holds nothing its source does not.
#[test]
fn a_quilted_square_tiles_without_a_seam() {
    let source = waves(140, 90);
    let made = quilted(core::slice::from_ref(&source), HOW);
    assert_eq!((made.wide, made.tall, made.held.len()), (96, 96, 96 * 96));
    let (across, within) = steps(&made);
    let (apart, natural) = steps(&source);
    assert!(
        across < 1.5 * natural && within < 1.2 * natural && apart > 3.0 * natural,
        "{across} over the edge, {within} within; {apart} and {natural} in its source"
    );
    let least = source.held.iter().copied().fold(f32::INFINITY, f32::min);
    let most = source.held.iter().copied().fold(0.0, f32::max);
    assert!(made.held.iter().all(|&held| held >= least && held <= most));
    let again = quilted(core::slice::from_ref(&source), HOW);
    assert!(made.held == again.held, "it is another each time");
}

/// The piece chosen is one of the three nearest what is there, as comparing every one whole
/// says, whichever the draw falls on; and with nothing there it is any.
#[test]
fn a_piece_is_drawn_from_those_that_agree_best() {
    let sources = [waves(60, 41), waves(41, 52).mapped(|_, held| 1.0 - held)];
    let side = 24;
    let held = waves(side, side).mapped(|_, held| 0.8 * held + 0.1);
    let there: Vec<Option<f32>> = (0..side * side)
        .map(|at| (at % side < 9 || at / side < 7).then_some(held.held[at]))
        .collect();
    let mut whole: Vec<(f32, Vec<f32>)> = Vec::new();
    for of in &sources {
        for (x, y) in (0..=of.tall - side).flat_map(|y| (0..=of.wide - side).map(move |x| (x, y))) {
            let cut: Vec<f32> = (0..side * side)
                .map(|at| of.at(x + at % side, y + at / side))
                .collect();
            let apart = (0..side * side)
                .filter(|at| at % side % APART == 0 && at / side % APART == 0)
                .filter_map(|at| there[at].map(|held| (cut[at] - held) * (cut[at] - held)))
                .sum();
            whole.push((apart, cut));
        }
    }
    whole.sort_by(|a, b| a.0.total_cmp(&b.0));
    for draw in 0..2 * BEST {
        let piece = chosen(&sources, (&there, side), draw);
        assert!(piece.held == whole[draw % BEST].1, "draw {draw}");
    }
    let nothing = vec![None; side * side];
    let first = chosen(&sources, (&nothing, side), 1);
    assert_eq!(first.at(0, 0).to_bits(), sources[0].at(1, 0).to_bits());
}

/// A cut follows the least difference down a strip, moving a pixel a row at the most.
#[test]
fn a_cut_follows_the_least_difference() {
    #[rustfmt::skip]
    let differ = [
        9.0, 0.0, 9.0, 9.0,
        9.0, 9.0, 0.0, 9.0,
        9.0, 9.0, 9.0, 0.0,
        9.0, 9.0, 1.0, 9.0,
    ];
    assert_eq!(cut(&differ, 4), [1, 2, 3, 2]);
}

/// What is laid over nothing shows whole; what lies over a piece already there gives way to
/// it along the edge they meet at, and nowhere past as far as they lie together.
#[test]
fn a_piece_gives_way_along_the_edges_it_meets_others_at() {
    let (side, over) = (24, 8);
    let new = waves(side, side);
    let whole = showing(&vec![None; side * side], &new, over);
    assert!(whole.held.iter().all(|&share| share > 0.999));
    // To its left alone, agreeing exactly five pixels in.
    let there: Vec<Option<f32>> = (0..side * side)
        .map(|at| (at % side, new.held[at]))
        .map(|(x, held)| (x < over).then_some(if x == 5 { held } else { held + 0.5 }))
        .collect();
    let share = showing(&there, &new, over);
    for y in 0..side {
        assert!(share.at(0, y) < 0.01, "the one there shows at its edge");
        assert!(share.at(over + 3, y) > 0.99 && share.at(side - 1, y) > 0.99);
        assert!(share.at(3, y) < share.at(5, y) && share.at(5, y) < share.at(7, y));
    }
}

/// Light that changes slowly over a picture is taken out of it, and what is fine in it is as
/// strong in its dim parts as in its bright.
#[test]
fn a_slow_change_of_light_is_evened_out() {
    let (wide, tall) = (160, 60);
    let lit = Grey {
        wide,
        tall,
        held: (0..wide * tall)
            .map(|at| {
                let (x, y) = (at % wide, at / wide);
                let light = mathf::single(0.2 + 0.6 * mathf::real(x) / mathf::real(wide));
                light * if (x / 2 + y / 2) % 2 == 0 { 1.1 } else { 0.9 }
            })
            .collect(),
    };
    let evened = lit.evened(8.0);
    let of = |from: usize| {
        let held: Vec<f32> = (from..from + 40)
            .flat_map(|x| (20..40).map(move |y| (x, y)))
            .map(|(x, y)| evened.at(x, y))
            .collect();
        let most = held.iter().copied().fold(f32::MIN, f32::max);
        let mean = held.iter().sum::<f32>() / 800.0;
        (mean, most)
    };
    let ((dim, dim_most), (bright, bright_most)) = (of(20), of(100));
    assert!(dim.abs() < 0.05 && bright.abs() < 0.05, "{dim} {bright}");
    assert!((dim_most / bright_most - 1.0).abs() < 0.2);
}

/// As bytes the darkest and the lightest are the ends, and a share is itself.
#[test]
fn bytes_span_all_a_byte_holds() {
    let ramp = Grey {
        wide: 1000,
        tall: 1,
        held: (0..1000u16)
            .map(|at| f32::from(at) / 2000.0 + 0.2)
            .collect(),
    };
    let bytes = ramp.bytes();
    assert!(bytes.is_sorted() && bytes[0] == 0 && bytes[999] == 255);
    assert_eq!(bytes[500], 128);
    let shares = Grey {
        wide: 3,
        tall: 1,
        held: vec![0.0, 0.2, 1.0],
    };
    assert_eq!(shares.shares(), [0, 51, 255]);
}

/// A white cloud in a blue sky is found where it was seen from, and the clear of it is
/// nothing.
#[test]
fn a_cloud_lies_where_the_picture_shows_it() {
    let over = Overhead {
        horizon: 300.0,
        middle: 640.0,
        pixel: 1.0 / 1000.0,
        rows: (60, 260),
        lies: CloudPlane {
            high: 1000.0,
            round: 0.0,
            from: 4000.0,
            covers: (6000.0, 5000.0),
        },
    };
    let (wide, tall) = (1280, 300);
    // A cloud overhead of a place ahead and to the right, as that view sees it.
    let (x, z) = (1000.0, 6000.0);
    let (column, row) = (640.0 + x / z * 1000.0, 300.0 - 1000.0 / z * 1000.0);
    let mut pixels = vec![0; 4 * wide * tall];
    for (at, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (across, down) = (mathf::real(at % wide), mathf::real(at / wide));
        let far = mathf::hypot(across - column, down - row);
        *pixel = if far < 20.0 {
            [255; 4]
        } else {
            [60, 120, 220, 255]
        };
    }
    let sky = Picture {
        wide,
        pixels: &pixels,
    };
    let (across, away) = (120, 100);
    let found = clouds(sky, &over, (across, away));
    let (mut sum, mut at) = (0.0, [0.0; 2]);
    for (place, &cloud) in found.held.iter().enumerate() {
        let cloud = f64::from(cloud);
        let x = 6000.0 * ((mathf::real(place % across) + 0.5) / mathf::real(across) - 0.5);
        let z = 4000.0 + 5000.0 * (mathf::real(place / across) + 0.5) / mathf::real(away);
        sum += cloud;
        at = [at[0] + cloud * x, at[1] + cloud * z];
    }
    let [east, ahead] = at.map(|at| at / sum);
    assert!(
        (east - x).abs() < 60.0 && (ahead - z).abs() < 250.0,
        "it is found at {east}, {ahead}"
    );
    assert!(found.at(10, 20) < 0.01, "clear sky is cloud");
}
