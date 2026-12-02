use super::*;

fn scheduler() -> Scheduler {
    let mut queue = VecDeque::new();
    queue.reserve_exact(MOST_EVENTS);
    let mut due = Vec::new();
    due.reserve_exact(MOST_EVENTS);
    Scheduler {
        workspace: 0,
        tempo: DEFAULT_TEMPO,
        fraction: 0,
        now: 0,
        bar: 0,
        beat: 0,
        bar_start: 0,
        queue,
        groups: 0,
        next_group: 0,
        last: None,
        due,
        automatic: true,
        own: Own::default(),
    }
}

fn event(tag: u32) -> Event {
    Event {
        code: 0,
        values: [tag, 0],
        bits: Bits::Bit32,
    }
}

/// The tags of what falls due over `buffers` buffers.
fn dispatched(scheduler: &mut Scheduler, buffers: usize) -> Vec<u32> {
    let mut tags = Vec::new();
    for _ in 0..buffers {
        scheduler.advance(&Config::default());
        scheduler.take_due();
        tags.extend(scheduler.due.iter().map(|event| event.values[0]));
    }
    tags
}

/// The events that fit, of `count` asked at the periods `period` gives.
fn fitting(count: u32, period: impl Fn(u32) -> u32) -> u32 {
    let mut scheduler = scheduler();
    let fitted = (0..count)
        .take_while(|&n| scheduler.schedule(When::of(period(n)), event(n)))
        .count();
    u32::try_from(fitted).expect("no more than asked")
}

#[test]
fn the_queue_holds_444_units_as_recorded() {
    assert_eq!(fitting(500, |n| 30_000 + n), 148, "a time each");
    assert_eq!(fitting(500, |_| WITH_PREVIOUS), 442, "all with the first");
    assert_eq!(fitting(500, |n| 30_000 + n % 7), 430, "seven times");
}

#[test]
fn qfree_counts_the_events_however_they_cluster() {
    let mut scheduler = scheduler();
    for n in 0..130 {
        assert!(scheduler.schedule(When::of(1000), event(n)));
    }
    assert_eq!(GUARANTEED - len32(scheduler.queue.len()).cast_signed(), -19);
}

#[test]
fn events_fall_due_in_time_order_and_a_time_in_queuing_order() {
    let mut scheduler = scheduler();
    for (period, tag) in [(20, 1), (10, 2), (20, 3), (WITH_PREVIOUS, 4), (5, 5)] {
        assert!(scheduler.schedule(When::of(period), event(tag)));
    }
    assert_eq!(dispatched(&mut scheduler, 30), [5, 2, 1, 3, 4]);
    assert!(scheduler.queue.is_empty());
    assert_eq!(scheduler.groups, 0);
}

#[test]
fn an_event_at_once_waits_behind_those_queued_before_it() {
    let mut scheduler = scheduler();
    assert!(scheduler.schedule(When::of(20), event(1)));
    assert!(scheduler.schedule(When::of(AT_ONCE), event(2)));
    assert_eq!(dispatched(&mut scheduler, 5), []);
    assert_eq!(dispatched(&mut scheduler, 20), [1, 2]);
}

#[test]
fn a_time_past_falls_due_at_the_next_buffer() {
    let mut scheduler = scheduler();
    dispatched(&mut scheduler, 10);
    for (period, tag) in [((-3i32).cast_unsigned(), 1), (WITH_PREVIOUS, 2), (0, 3)] {
        assert!(scheduler.schedule(When::of(period), event(tag)));
    }
    assert_eq!(dispatched(&mut scheduler, 1), [1, 2, 3]);
}

#[test]
fn what_dispatching_queues_waits_for_the_next_buffer() {
    let mut scheduler = scheduler();
    assert!(scheduler.schedule(When::of(0), event(1)));
    scheduler.advance(&Config::default());
    scheduler.take_due();
    assert!(scheduler.schedule(When::of(0), event(2)));
    assert_eq!(
        scheduler
            .due
            .iter()
            .map(|event| event.values[0])
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(dispatched(&mut scheduler, 1), [2]);
}

/// The beats each of `buffers` buffers advances at `tempo` under `config`.
fn increments(tempo: u32, config: Config, automatic: bool, buffers: usize) -> Vec<u64> {
    let mut scheduler = scheduler();
    scheduler.tempo = tempo;
    scheduler.automatic = automatic;
    (0..buffers)
        .map(|_| {
            let before = scheduler.now;
            scheduler.advance(&config);
            scheduler.now - before
        })
        .collect()
}

fn samples(samples: u16) -> Config {
    Config {
        samples,
        ..Config::default()
    }
}

/// Whether every increment of `beats` is `low` or one more, and a `low`
/// follows a `low` somewhere: the step is just short of a half.
fn alternating_just_short(beats: &[u64], low: u64) -> bool {
    beats.iter().all(|&beat| beat == low || beat == low + 1)
        && beats.windows(2).any(|pair| pair == [low, low])
}

#[test]
fn automatic_tuning_counts_beats_by_the_buffers_length() {
    let default = Config::default();
    assert_eq!(increments(0x1000, samples(416), true, 4), [1, 2, 2, 2]);
    assert!(increments(0x1000, samples(104), true, 8)
        .iter()
        .all(|&beats| beats <= 1));
    assert_eq!(
        increments(0x1000, samples(104), true, 200)
            .iter()
            .sum::<u64>(),
        99
    );
    assert!(alternating_just_short(
        &increments(0x8800, default, true, 40),
        8
    ));
    assert!(alternating_just_short(
        &increments(0x1800, default, true, 40),
        1
    ));
    assert!(alternating_just_short(
        &increments(0xE800, default, true, 40),
        14
    ));
    assert!((195..=196).contains(&increments(0x8800, default, true, 23).iter().sum::<u64>()));
}

#[test]
fn more_than_fifteen_beats_a_buffer_are_fifteen() {
    let default = Config::default();
    for tempo in [0xF7FF, 0xF800, 0xFFFF] {
        assert!(
            increments(tempo, default, true, 40)
                .iter()
                .all(|&beats| beats == 15),
            "{tempo:#X}"
        );
    }
    assert_eq!(increments(0x8000, samples(416), true, 6), [15; 6]);
    let f000 = increments(0xF000, default, true, 23);
    assert_eq!(f000[0], 14);
    assert!(f000[1..].iter().all(|&beats| beats == 15), "as recorded");
}

#[test]
fn manual_tuning_counts_the_tempo_through_sixteen_bits() {
    let default = Config::default();
    assert_eq!(increments(0x1000, samples(416), false, 3), [1; 3]);
    assert_eq!(increments(0x8000, default, false, 3), [8; 3]);
    assert_eq!(increments(0xFFFF, default, false, 4), [15, 0, 0, 0]);
}

#[test]
fn qtempo_ignores_a_word_too_large_and_keeps_sixteen_bits() {
    for (asked, now) in [
        (0, 0x1000),
        (1, 1),
        (0xFFFF, 0xFFFF),
        (0x1_0000, 0x1000),
        (0xF_FFFF, 0x1000),
        (u32::MAX, 0xFFFF),
        (u32::MAX - 1, 0xFFFE),
        (0x8000_0000, 0),
    ] {
        let mut scheduler = scheduler();
        assert_eq!(tempo(&mut scheduler, asked), 0x1000);
        assert_eq!(scheduler.tempo, now, "{asked:#X}");
    }
}

#[test]
fn qbeat_keeps_sixteen_bits_of_a_bar_and_overflow_turns_it_off() {
    for (asked, bar) in [
        (0xFFFF_u32, 0xFFFF),
        (0x1_0000, 0),
        (0x1_0001, 1),
        (0x7_FFFF, 0xFFFF),
        (0x8_0000, 0),
        (0x7FFF_F000, 0xF000),
        (0x7FFF_FFFF, 0),
        (0x8000_0000, 0),
        (0xFFFF_F000, 0),
    ] {
        let mut scheduler = scheduler();
        scheduler.beat_call(7);
        assert_eq!(scheduler.beat_call(asked.cast_signed()), 7, "{asked:#X}");
        assert_eq!(scheduler.beat_call(-1), bar, "{asked:#X}");
    }
}

#[test]
fn a_bar_shrunk_below_the_beat_starts_again_at_the_next_beat() {
    let mut scheduler = scheduler();
    scheduler.beat_call(100);
    for _ in 0..70 {
        scheduler.advance(&Config::default());
    }
    let beat = scheduler.beat_call(0);
    assert!(beat >= 50, "{beat}");
    assert_eq!(scheduler.beat_call(50), 100);
    assert_eq!(scheduler.beat_call(0), beat, "the beat is kept");
    while scheduler.beat_call(0) == beat {
        scheduler.advance(&Config::default());
    }
    assert_eq!(scheduler.beat_call(0), 0);
}

#[test]
fn with_the_counter_on_a_period_counts_from_the_bar() {
    let mut scheduler = scheduler();
    scheduler.beat_call(20);
    while scheduler.now < 25 {
        scheduler.advance(&Config::default());
    }
    assert_eq!(scheduler.beat_call(0), 5);
    assert!(scheduler.schedule(When::of(10), event(1)));
    assert_eq!(scheduler.queue.front().map(|queued| queued.at), Some(30));
    assert!(scheduler.schedule(When::of(3), event(2)));
    assert_eq!(dispatched(&mut scheduler, 1), [2], "a time past");
}

#[test]
fn qinit_empties_the_queue_and_turns_the_counter_off() {
    let mut scheduler = scheduler();
    scheduler.tempo = 0x2000;
    scheduler.beat_call(10);
    assert!(scheduler.schedule(When::of(5), event(1)));
    scheduler.reset();
    assert!(scheduler.queue.is_empty());
    assert_eq!(
        (scheduler.tempo, scheduler.bar, scheduler.groups),
        (DEFAULT_TEMPO, 0, 0)
    );
    assert!(scheduler.schedule(When::of(WITH_PREVIOUS), event(2)));
}
