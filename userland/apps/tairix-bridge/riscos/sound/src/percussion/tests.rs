use super::*;

/// A drum's fall over a default buffer, in codes.
fn codes_a_buffer(drum: Drum) -> f64 {
    f64::from(fall(drum, 48) * 208) / f64::from(1u32 << LEVEL_SHIFT)
}

#[test]
fn the_drums_fall_at_the_recorded_rates() {
    for (drum, recorded) in [
        (SOFT_DRUM, 10.8),
        (MEDIUM_DRUM, 5.0),
        (SNARE_DRUM, 2.4),
        (NOISE_DRUM, 1.2),
    ] {
        let fallen = codes_a_buffer(drum);
        assert!(
            (fallen - recorded).abs() < 0.5,
            "{fallen} against {recorded}"
        );
    }
}

#[test]
fn a_drum_falls_by_time_not_by_samples() {
    let at_fast = fall(SNARE_DRUM, 24) * 416;
    let at_default = fall(SNARE_DRUM, 48) * 208;
    assert!(
        at_fast.abs_diff(at_default) <= 416,
        "{at_fast} {at_default}"
    );
}

#[test]
fn the_noise_stays_within_the_level_struck() {
    let mut noise = Noise::new(SEED);
    let most = i32::from(log::magnitude(SOFT_DRUM.struck));
    for _ in 0..10_000 {
        let drawn = noise.draw(most);
        assert!((-most..=most).contains(&drawn));
    }
    assert_eq!(
        Noise::new(SEED).draw(most),
        Noise::new(SEED).draw(most),
        "the same each run"
    );
}
