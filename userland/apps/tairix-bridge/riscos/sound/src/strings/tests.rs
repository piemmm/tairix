use super::*;
use crate::config::RATES;

const STRING: Kind = Kind {
    blend: 5,
    drum: false,
};
const DRUM: Kind = Kind {
    blend: 3,
    drum: true,
};

/// The rate whose period reads as `period` microseconds.
fn rate(period: u32) -> &'static Rate {
    RATES
        .iter()
        .find(|rate| rate.period == period)
        .expect("a rate")
}

#[test]
fn the_clocks_and_a_drums_phase_keep_time_at_every_rate_recorded() {
    for (period, centisecond, string, drum, phase) in [
        (24, 629, 314, 512, 128),
        (32, 838, 419, 682, 171),
        (40, 1048, 524, 853, 213),
        // 45.35 µs, the compact disc's halved.
        (45, 1188, 594, 967, 242),
        (48, 1258, 629, 1024, 256),
        (56, 1468, 734, 1194, 299),
        (64, 1677, 838, 1365, 341),
        (80, 2097, 1048, 1706, 427),
        (96, 2516, 1258, 2048, 512),
        (112, 2936, 1468, 2389, 597),
        (128, 3355, 1677, 2730, 683),
    ] {
        let of_string = Pace::of(STRING, rate(period));
        let of_drum = Pace::of(DRUM, rate(period));
        assert_eq!(
            (of_string.centisecond, of_string.smoothing),
            (centisecond, string),
            "{period}"
        );
        assert_eq!(
            (of_drum.centisecond, of_drum.smoothing, of_drum.drum),
            (centisecond, drum, phase),
            "{period}"
        );
    }
}

#[test]
fn a_clock_comes_round_as_it_passes_nought() {
    let mut clock = HALF;
    assert!(
        !come_round(&mut clock, HALF),
        "down to nought is not past it"
    );
    assert_eq!(clock, 0);
    assert!(come_round(&mut clock, 1));
    assert_eq!(clock, u16::MAX);
}

#[test]
fn a_string_starts_at_its_amplitudes_magnitude_and_the_excess_recorded() {
    for (amplitude, magnitude, excess) in [
        (0, 0, 0),
        (1, 1, 0),
        (16, 16, 1),
        (32, 48, 4),
        (48, 112, 12),
        (64, 240, 32),
        (80, 496, 80),
        (96, 1008, 192),
        (112, 2032, 448),
        (127, 3952, 448),
    ] {
        assert_eq!(level(amplitude), (magnitude << 19) + excess, "{amplitude}");
    }
}

#[test]
fn every_note_starts_alike() {
    let mut line = Line::STILL;
    line.strike(DRUM, 100);
    let first = line.steps;
    for _ in 0..5 {
        line.smooth(DRUM);
    }
    line.strike(DRUM, 100);
    assert_eq!(line.steps, first);
}
