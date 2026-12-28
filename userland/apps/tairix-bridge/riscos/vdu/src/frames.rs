//! Frames: the screen's vertical syncs on the session's clock at the mode's
//! frame rate, each where it falls between RISC OS's centiseconds, the count
//! carried on across a change of rate. The chips latch what they hold for each
//! as the clock passes it, whatever the guest's interrupt mask, as MEMC and
//! VIDC latch at the vertical sync; the interrupt then counts the flashing
//! colours down for each, raises the vertical sync event once, as the hardware
//! does for an interrupt held over frames, so every event follows a frame the
//! chips latched, ends an `OS_Byte` 19 wait and turns the hourglass over.
//! Nothing is timed while nothing waits for a frame: a deadline is given only
//! for a flash due, the event enabled, a change the chips hold, or the
//! hourglass appearing or turning over.

use tairix_riscos_kernel::byte::var;
use tairix_riscos_kernel::clock::{Moment, SECOND_NS};
use tairix_riscos_kernel::os::{Fail, Os, Regs, Unwind};

use crate::state::read;

/// The vertical sync event.
const VSYNC_EVENT: u32 = 4;
/// The most frames one latch latches, or one interrupt counts the flash
/// down for: a guest that masked interrupts for a long while sees the count
/// jump.
const CATCH_UP: u64 = 8;

/// What works through the frames: the chips' latch as the clock passes
/// them, or the interrupt once the guest takes it.
#[derive(Clone, Copy)]
enum Worker {
    Latch,
    Interrupt,
}

/// The frame count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Frames {
    /// When the count took its rate.
    began: Moment,
    /// The frames whole by then.
    before: u64,
    /// The frames the interrupt worked through.
    counted: u64,
    /// The frames the chips latched.
    latched: u64,
}

impl Frames {
    pub(crate) const fn new(now: Moment) -> Self {
        Self {
            began: now,
            before: 0,
            counted: 0,
            latched: 0,
        }
    }

    /// The frames whole at `now`, at `rate` a second since the count took
    /// it.
    const fn whole(&self, now: Moment, rate: u32) -> u64 {
        let rate = rate as u64;
        let since = now.nanos().saturating_sub(self.began.nanos());
        // The seconds and the rest of one apart, so neither product passes a
        // word.
        let seconds = (since / SECOND_NS).saturating_mul(rate);
        let rest = since % SECOND_NS * rate / SECOND_NS;
        self.before.saturating_add(seconds).saturating_add(rest)
    }

    /// The rate changed at `now` from `old`: the count goes on from the
    /// frames whole then, neither jumping nor holding back.
    pub(crate) const fn rate_changed(&mut self, now: Moment, old: u32) {
        self.before = self.whole(now, old);
        self.began = now;
    }

    /// The frames whole at `now` past those `worker` worked through, then
    /// worked through.
    fn take(&mut self, worker: Worker, now: Moment, rate: u32) -> u64 {
        let whole = self.whole(now, rate);
        let done = match worker {
            Worker::Latch => &mut self.latched,
            Worker::Interrupt => &mut self.counted,
        };
        let passed = whole.saturating_sub(*done);
        *done = whole;
        passed
    }

    /// Whether the chips latched a frame the interrupt has yet to work
    /// through.
    pub(crate) const fn waiting(&self) -> bool {
        self.latched > self.counted
    }

    /// When frame `n` begins: when the count took its rate, for one whole by
    /// then.
    const fn time_of(&self, n: u64, rate: u32) -> Moment {
        let rate = if rate == 0 { 1 } else { rate as u64 };
        let frames = n.saturating_sub(self.before);
        let seconds = (frames / rate).saturating_mul(SECOND_NS);
        let rest = (frames % rate * SECOND_NS).div_ceil(rate);
        let since = seconds.saturating_add(rest);
        Moment::from_nanos(self.began.nanos().saturating_add(since))
    }
}

/// The chips latched for each frame the clock has passed by `now` since
/// they last were, whether or not the guest has taken the interrupt for it;
/// whether the interrupt has any to work through.
pub(crate) fn latch(os: &mut Os<'_>, now: Moment) -> bool {
    let passed = read(os, |vdu, _| {
        let rate = vdu.screen.frame_rate;
        vdu.frames.take(Worker::Latch, now, rate)
    });
    let passed = passed.unwrap_or(0).min(CATCH_UP);
    for _ in 0..passed {
        os.vertical_sync();
    }
    if passed > 0 {
        os.frame_latched();
    }
    crate::hardware::sync_waiting(os)
}

/// The frames since the last interrupt worked through: those the chips have
/// not latched latched, the flash counted down for each, then the vertical
/// sync event raised once for them all; then the hourglass's frames due.
pub(crate) fn frames(os: &mut Os<'_>) -> Result<(), Unwind> {
    let now = os.moment();
    latch(os, now);
    let Some((elapsed, flashing)) = read(os, |vdu, _| {
        let rate = vdu.screen.frame_rate;
        let elapsed = vdu.frames.take(Worker::Interrupt, now, rate);
        let format = vdu.screen.format;
        (elapsed, vdu.palette.flashing(&format))
    }) else {
        return Ok(());
    };
    if flashing {
        for _ in 0..elapsed.min(CATCH_UP) {
            flash_frame(os);
        }
    }
    if elapsed > 0 {
        os.raise_event(&mut Regs::new([
            VSYNC_EVENT,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]))?;
    }
    crate::hourglass::frames(os, now.tick())
}

/// One frame of the flash: the counter down, the flashing colours' state
/// changed where it reaches nought, the counter then the new state's
/// duration. A state lasting for ever holds.
fn flash_frame(os: &mut Os<'_>) {
    let second = read(os, |vdu, _| vdu.palette.second).unwrap_or(false);
    let lasting = os.byte_var(if second {
        var::SECOND_DURATION
    } else {
        var::FIRST_DURATION
    });
    if lasting == 0 {
        return;
    }
    let left = os.byte_var(var::FLASH_COUNTER).saturating_sub(1);
    if left > 0 {
        os.set_byte_var(var::FLASH_COUNTER, left);
        return;
    }
    let next = if second {
        var::FIRST_DURATION
    } else {
        var::SECOND_DURATION
    };
    let duration = os.byte_var(next);
    os.set_byte_var(var::FLASH_COUNTER, duration);
    let _ = read(os, |vdu, _| vdu.palette.second = !second);
}

/// When the drivers' next timed work falls due: the frame the flash changes
/// at, or the next frame while the vertical sync event is enabled; else the
/// next the chips latch at while they hold a change for it; and the
/// hourglass appearing or turning over.
pub(crate) fn deadline(os: &mut Os<'_>) -> Option<Moment> {
    let event = os.event_enabled(VSYNC_EVENT);
    let chips = !event && os.chips_waiting();
    let counter = u64::from(os.byte_var(var::FLASH_COUNTER).max(1));
    read(os, |vdu, os| {
        let rate = vdu.screen.frame_rate;
        let count = vdu.frames;
        let next_latch = chips.then(|| count.time_of(count.latched.saturating_add(1), rate));
        let frame = if event {
            Some(count.time_of(count.counted.saturating_add(1), rate))
        } else {
            let format = vdu.screen.format;
            let lasting = os.byte_var(if vdu.palette.second {
                var::SECOND_DURATION
            } else {
                var::FIRST_DURATION
            });
            (vdu.palette.flashing(&format) && lasting != 0)
                .then(|| count.time_of(count.counted.saturating_add(counter), rate))
        };
        let hourglass = crate::hourglass::due(vdu, os).map(Moment::of_tick);
        [frame, next_latch, hourglass].into_iter().flatten().min()
    })
    .flatten()
}

/// When the screen's next frame begins.
pub(crate) fn next_frame(os: &mut Os<'_>) -> Moment {
    let now = os.moment();
    read(os, |vdu, _| {
        let rate = vdu.screen.frame_rate;
        let next = vdu.frames.whole(now, rate).saturating_add(1);
        vdu.frames.time_of(next, rate)
    })
    .unwrap_or_else(|| tairix_riscos_kernel::output::next_tick(os))
}

/// `OS_Byte` 19: waits for the next frame.
pub(crate) fn wait_for_frame(os: &mut Os<'_>) -> Result<(), Fail> {
    let at = next_frame(os);
    os.wait_until(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tick` on RISC OS's clock and `nanos` past it.
    fn at(tick: u64, nanos: u64) -> Moment {
        Moment::from_nanos(Moment::of_tick(tick).nanos() + nanos)
    }

    #[test]
    fn frames_fall_at_the_rate_from_where_the_count_began() {
        let frames = Frames::new(at(100, 0));
        assert_eq!(frames.whole(at(100, 0), 60), 0);
        assert_eq!(
            frames.whole(at(101, 6_666_666), 60),
            0,
            "not yet a sixtieth"
        );
        assert_eq!(frames.whole(at(101, 6_666_667), 60), 1);
        assert_eq!(frames.whole(at(200, 0), 60), 60);
        assert_eq!(frames.time_of(1, 60), at(101, 6_666_667));
        assert_eq!(frames.time_of(3, 60), at(105, 0));
        assert_eq!(frames.time_of(50, 50), at(200, 0));
        assert_eq!(frames.whole(at(50, 0), 60), 0, "before the count began");
    }

    /// Each frame's time is the first at which it is whole, so a wait for it
    /// ends with it counted, and frames are a rate's period apart however far
    /// from a centisecond's edge they fall.
    #[test]
    fn frames_are_evenly_apart_and_whole_as_they_begin() {
        for rate in [50, 56, 60, 70, 72, 75, 100] {
            let frames = Frames::new(at(7, 1_234_567));
            let period = SECOND_NS / u64::from(rate);
            for n in 1..=2 * u64::from(rate) + 1 {
                let begins = frames.time_of(n, rate);
                assert_eq!(frames.whole(begins, rate), n, "{rate} Hz, frame {n}");
                let before = Moment::from_nanos(begins.nanos() - 1);
                assert_eq!(frames.whole(before, rate), n - 1, "{rate} Hz, frame {n}");
                let apart = begins.nanos() - frames.time_of(n - 1, rate).nanos();
                assert!((period..=period + 1).contains(&apart), "{rate} Hz: {apart}");
            }
        }
    }

    #[test]
    fn the_chips_latch_the_frames_the_interrupt_has_yet_to_take() {
        let mut frames = Frames::new(at(100, 0));
        assert!(!frames.waiting());
        assert_eq!(frames.take(Worker::Latch, at(104, 0), 50), 2);
        assert_eq!(
            frames.take(Worker::Latch, at(104, 0), 50),
            0,
            "latched once"
        );
        assert!(frames.waiting());
        assert_eq!(frames.take(Worker::Interrupt, at(106, 0), 50), 3);
        assert!(!frames.waiting(), "one the chips have yet to latch");
        assert_eq!(frames.take(Worker::Latch, at(106, 0), 50), 1);
    }

    #[test]
    fn a_change_of_rate_carries_the_count_on_from_the_frames_whole_then() {
        let ten_minutes = 60_000;
        let mut slower = Frames::new(at(0, 0));
        assert_eq!(
            slower.take(Worker::Interrupt, at(ten_minutes, 0), 60),
            36_000
        );
        slower.rate_changed(at(ten_minutes, 0), 60);
        assert_eq!(
            slower.whole(at(ten_minutes, 0), 50),
            36_000,
            "no frame lost"
        );
        assert_eq!(
            slower.time_of(slower.counted + 1, 50),
            at(ten_minutes + 2, 0),
            "the next a fiftieth on, not two minutes"
        );
        assert_eq!(
            slower.take(Worker::Interrupt, at(ten_minutes + 2, 0), 50),
            1
        );
        let mut faster = Frames::new(at(0, 0));
        assert_eq!(faster.take(Worker::Latch, at(ten_minutes, 0), 50), 30_000);
        faster.rate_changed(at(ten_minutes, 0), 50);
        assert_eq!(
            faster.take(Worker::Latch, at(ten_minutes + 2, 0), 60),
            1,
            "a sixtieth's frame, not six thousand"
        );
    }

    #[test]
    fn no_rate_or_time_overflows_the_count() {
        let last = Moment::from_nanos(u64::MAX);
        let mut frames = Frames::new(Moment::START);
        let most = u128::from(u64::MAX) * u128::from(u32::MAX) / u128::from(SECOND_NS);
        assert_eq!(
            frames.take(Worker::Latch, last, u32::MAX),
            u64::try_from(most).unwrap_or(u64::MAX),
            "the most frames a time holds"
        );
        assert_eq!(
            frames.time_of(u64::MAX, 1),
            last,
            "the latest a frame begins"
        );
        assert_eq!(
            Frames::new(Moment::START).time_of(1, 0),
            at(100, 0),
            "no rate"
        );
    }
}
