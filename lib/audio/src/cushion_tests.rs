use super::*;

const HZ: u32 = 48_000;
const PERIOD: u32 = 960;
const RING: u32 = 8_192;
const LEAST: u32 = LEAST_FRAMES;
/// Periods in a second.
const SECOND: u32 = HZ / PERIOD;

/// A device taking `period` frames at a time, and a program filling its queue
/// to the target after some of them, told of it as each write moves it.
struct Stream {
    cushion: Cushion,
    period: u32,
    queued: u32,
    gaps: u32,
}

impl Stream {
    fn new(period: u32) -> Self {
        let mut stream = Self {
            cushion: Cushion::new(HZ, RING, Pace::Notices),
            period,
            queued: 0,
            gaps: 0,
        };
        stream.refill();
        stream
    }

    fn take(&mut self) {
        self.gaps += u32::from(self.queued < self.period);
        self.queued = self.queued.saturating_sub(self.period);
    }

    fn write(&mut self, frames: u32) {
        self.queued += self.cushion.refilling(self.queued, frames) + frames;
        self.cushion.refilled(frames, self.queued);
    }

    fn refill(&mut self) {
        while self.queued < self.cushion.target() {
            self.write(self.cushion.target() - self.queued);
        }
    }

    /// `periods` answered at once.
    fn prompt(&mut self, periods: u32) {
        for _ in 0..periods {
            self.take();
            self.refill();
        }
    }

    /// `periods` answered only after the last of them.
    fn late(&mut self, periods: u32) {
        for _ in 0..periods {
            self.take();
        }
        self.refill();
    }
}

#[test]
fn a_program_never_late_keeps_the_least() {
    for period in [128, 441, PERIOD] {
        let mut stream = Stream::new(period);
        stream.prompt(120 * HZ / period);
        assert_eq!(stream.cushion.target(), LEAST, "periods of {period}");
        assert_eq!(stream.gaps, 0);
    }
}

#[test]
fn a_lateness_that_comes_again_is_heard_once() {
    let mut stream = Stream::new(PERIOD);
    for _ in 0..20 {
        stream.prompt(SECOND);
        stream.late(3);
    }
    assert_eq!(stream.gaps, 1, "the first of twenty");
    assert_eq!(stream.cushion.target(), 3 * PERIOD + LEAST / 2);
}

#[test]
fn a_near_miss_deepens_the_queue_before_a_gap() {
    let mut stream = Stream::new(PERIOD);
    stream.late(2);
    assert_eq!(stream.gaps, 0, "two periods were queued");
    assert_eq!(stream.cushion.target(), 2 * PERIOD + LEAST / 2);
    stream.late(2);
    stream.prompt(1);
    stream.late(2);
    assert_eq!(stream.gaps, 0);
    assert_eq!(stream.cushion.target(), 2 * PERIOD + LEAST / 2, "enough");
}

#[test]
fn a_queue_found_dry_is_made_half_as_deep_again() {
    let mut stream = Stream::new(PERIOD);
    let mut targets = [0; 4];
    for target in &mut targets {
        stream.late(20);
        *target = stream.cushion.target();
    }
    assert_eq!(
        targets,
        [3_072, 4_608, 6_912, RING],
        "and no deeper than its ring"
    );
}

#[test]
fn what_no_refill_needs_is_given_back_slowly_down_to_the_least() {
    let mut stream = Stream::new(PERIOD);
    for _ in 0..3 {
        stream.late(4);
    }
    let (deepest, gaps) = (stream.cushion.target(), stream.gaps);
    assert_eq!(deepest, 4 * PERIOD + LEAST / 2);
    stream.prompt(WATCHED_SECS * SECOND);
    assert_eq!(stream.cushion.target(), deepest, "late in what was watched");
    stream.prompt(WATCHED_SECS * SECOND);
    let share = (deepest - LEAST).div_ceil(GIVES_BACK);
    assert_eq!(stream.cushion.target(), deepest - share);
    stream.prompt(10 * 60 * SECOND);
    assert_eq!(stream.cushion.target(), LEAST);
    assert_eq!(stream.gaps, gaps, "none came of giving it back");
}

#[test]
fn a_program_too_slow_to_fill_its_queue_is_given_one_step_more() {
    let mut stream = Stream::new(PERIOD);
    for _ in 0..20 * SECOND {
        stream.take();
        stream.write(PERIOD - 100);
    }
    assert!(stream.gaps > SECOND, "it cannot keep up");
    assert!(stream.cushion.target() <= LEAST + LEAST / 2);
}

#[test]
fn what_drains_while_the_program_rests_is_no_lateness() {
    let mut stream = Stream::new(PERIOD);
    for _ in 0..10 {
        stream.prompt(SECOND);
        stream.cushion.rest();
        stream.late(30);
    }
    assert_eq!(stream.cushion.target(), LEAST);
    stream.late(2);
    assert_eq!(
        stream.cushion.target(),
        2 * PERIOD + LEAST / 2,
        "watched again"
    );
}

#[test]
fn a_device_of_long_periods_is_fed_whole_ones_soon() {
    let mut stream = Stream::new(4_096);
    stream.prompt(10);
    let gaps = stream.gaps;
    assert!(gaps <= 4, "{gaps}");
    stream.prompt(1_000);
    assert_eq!(stream.gaps, gaps, "none once it was learned");
}

/// A program on its own clock: 735 frames sixty times a second, taken from it
/// 882 at a time fifty times, each second in three hundred ticks.
struct Clocked {
    stream: Stream,
    owed: u32,
    tick: u32,
}

impl Clocked {
    fn new() -> Self {
        let stream = Stream {
            cushion: Cushion::new(44_100, RING, Pace::Clock),
            period: 882,
            queued: 0,
            gaps: 0,
        };
        let mut clocked = Self {
            stream,
            owed: 735,
            tick: 0,
        };
        clocked.run(1, true);
        clocked
    }

    /// `ticks` passed, what was made meanwhile written as it is made or, held
    /// up, kept until it next can be.
    fn run(&mut self, ticks: u32, writes: bool) {
        for _ in 0..ticks {
            if writes && self.owed > 0 {
                self.stream.write(core::mem::take(&mut self.owed));
            }
            self.tick += 1;
            if self.tick.is_multiple_of(6) {
                self.stream.take();
            }
            if self.tick.is_multiple_of(5) {
                self.owed += 735;
            }
        }
    }
}

#[test]
fn a_program_on_its_own_clock_has_one_gap_made_good_with_silence() {
    let mut clocked = Clocked::new();
    clocked.run(60 * 300, true);
    assert_eq!(clocked.stream.gaps, 0, "its queue filled as it began");
    clocked.run(18, false);
    let gaps = clocked.stream.gaps;
    assert!((1..=2).contains(&gaps), "{gaps} periods short of sound");
    for _ in 0..10 {
        clocked.run(300, true);
        clocked.run(18, false);
    }
    clocked.run(300, true);
    assert_eq!(clocked.stream.gaps, gaps, "as late again, and unheard");
}

#[test]
fn a_program_its_notices_pace_fills_its_queue_itself() {
    let mut cushion = Cushion::new(HZ, RING, Pace::Notices);
    assert_eq!(cushion.refilling(0, 480), 0);
    let mut clocked = Cushion::new(HZ, RING, Pace::Clock);
    assert_eq!(clocked.refilling(0, 480), LEAST - 480);
    clocked.refilled(480, LEAST);
    assert_eq!(clocked.refilling(1, 480), 0, "not dry");
}

#[test]
fn a_queue_is_as_long_at_any_rate() {
    assert_eq!(asked(HZ), RING);
    assert_eq!(asked(44_100), 7_524);
    let cushion = Cushion::new(44_100, RING, Pace::Notices);
    assert_eq!(cushion.target(), 1_881);
    let shallow = Cushion::new(HZ, 1_024, Pace::Notices);
    assert_eq!(shallow.target(), 1_024, "no more than its ring");
}
