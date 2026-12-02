use super::*;

#[test]
fn a_line_is_a_period_long() {
    assert_eq!(period(0x336), 80, "middle C, 79.7 samples");
    assert_eq!(period(0x1000), 16);
    assert_eq!(period(0), MOST_LINE, "no pitch sounds the lowest");
    assert_eq!(period(1), MOST_LINE);
    assert_eq!(period(0xFFFF), LEAST_LINE);
}

#[test]
fn each_string_starts_from_noise_as_bright_as_it_is() {
    let mut strings = Strings::new().expect("strings");
    let span = |strings: &mut Strings, excitation| {
        (0..4_000)
            .map(|_| strings.excite(excitation))
            .fold((0, 0), |(low, high), sample| {
                (low.min(sample), high.max(sample))
            })
    };
    let (low, high) = span(&mut strings, Excitation::Soft);
    assert!(-FULL / 2 <= low && high <= FULL / 2);
    let (low, high) = span(&mut strings, Excitation::Steel);
    assert!(
        low < -FULL / 2 && high > FULL / 2,
        "a full draw reaches past half"
    );
    for _ in 0..100 {
        let sample = strings.excite(Excitation::Hard);
        assert!(matches!(sample.abs(), 0 | FULL), "{sample}");
    }
}

#[test]
fn every_channel_has_a_line_of_the_longest() {
    let strings = Strings::new().expect("strings");
    assert_eq!(strings.lines.len(), CHANNELS as usize);
    assert!(strings
        .lines
        .iter()
        .all(|line| line.samples.len() == MOST_LINE));
}
