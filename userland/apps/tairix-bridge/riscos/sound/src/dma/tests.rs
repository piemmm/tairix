use super::*;

#[test]
fn rate_indices_run_from_one_to_twenty_one() {
    assert_eq!(rate_index(0), None);
    assert_eq!(rate_index(1), Some(0));
    assert_eq!(rate_index(21), Some(20));
    assert_eq!(rate_index(22), None);
    assert_eq!(rate_index(u32::MAX), None);
}

#[test]
fn the_default_buffer_lasts_just_short_of_a_centisecond() {
    let (length, per) = Config::default().centiseconds();
    assert_eq!(length * 10_000 / per, 9_984);
    let five_k = Config {
        rate: 0,
        ..Config::default()
    };
    let (length, per) = five_k.centiseconds();
    assert_eq!(length * 100 / per, 416, "208 samples of 200 µs");
}

#[test]
fn a_buffer_the_speaker_did_not_hear_is_paced_by_the_clock() {
    let wanting = Speaker {
        rate: 48_000,
        wanted: 4_096,
    };
    let full = Speaker {
        wanted: 0,
        ..wanting
    };
    let clock = Clock {
        anchor: Moment::of_tick(100),
        filled: 3,
    };
    let config = Config::default();
    let by_clock = clock.next(config);
    assert!(by_clock > clock.anchor, "{by_clock:?}");
    assert_eq!(falls_due(Some(wanting), true, clock, config), Some(AT_ONCE));
    assert_eq!(falls_due(Some(full), true, clock, config), None);
    assert_eq!(
        falls_due(Some(wanting), false, clock, config),
        Some(by_clock),
        "not at once, filling for ever"
    );
    assert_eq!(falls_due(None, true, clock, config), Some(by_clock));
}
