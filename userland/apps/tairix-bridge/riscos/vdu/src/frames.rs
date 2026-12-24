//! Frames: the screen's vertical syncs on the monotonic clock at the mode's
//! frame rate, the count carried on across a change of rate. The chips
//! latch what they hold for each as the clock passes it, whatever the
//! guest's interrupt mask, as MEMC and VIDC latch at the vertical sync; the
//! clock's interrupt then counts the flashing colours down for each, raises
//! the vertical sync event once, as the hardware does for an interrupt held
//! over frames, so every event follows a frame the chips latched, ends an
//! `OS_Byte` 19 wait and turns the hourglass over. Nothing is timed while
//! nothing waits for a frame: a deadline is given only for a flash due, the
//! event enabled, a change the chips hold, or the hourglass appearing or
//! turning over.

use tairix_riscos_kernel::byte::var;
use tairix_riscos_kernel::os::{Fail, Os, Regs, Unwind};

use crate::state::read;

/// The vertical sync event.
const VSYNC_EVENT: u32 = 4;
/// The most frames one latch latches, or one interrupt counts the flash
/// down for: a guest that masked interrupts for a long while sees the count
/// jump.
const CATCH_UP: u64 = 8;

/// What works through the frames: the chips' latch as the clock passes
/// them, or the clock's interrupt once the guest takes it.
#[derive(Clone, Copy)]
enum Worker {
    Latch,
    Interrupt,
}

/// The frame count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Frames {
    /// The monotonic time the count took its rate at.
    began: u64,
    /// The frames whole by then.
    before: u64,
    /// The frames the interrupt worked through.
    counted: u64,
    /// The frames the chips latched.
    latched: u64,
}

impl Frames {
    pub(crate) const fn new(now: u64) -> Self {
        Self {
            began: now,
            before: 0,
            counted: 0,
            latched: 0,
        }
    }

    /// The frames whole at monotonic time `now`, at `rate` a second since
    /// the count took it.
    const fn whole(&self, now: u64, rate: u32) -> u64 {
        let since = now.saturating_sub(self.began).saturating_mul(rate as u64) / 100;
        self.before.saturating_add(since)
    }

    /// The rate changed at `now` from `old`: the count goes on from the
    /// frames whole then, neither jumping nor holding back.
    pub(crate) const fn rate_changed(&mut self, now: u64, old: u32) {
        self.before = self.whole(now, old);
        self.began = now;
    }

    /// The frames whole at `now` past those `worker` worked through, then
    /// worked through.
    fn take(&mut self, worker: Worker, now: u64, rate: u32) -> u64 {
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

    /// When frame `n` begins, in monotonic centiseconds: when the count took
    /// its rate, for one whole by then.
    const fn time_of(&self, n: u64, rate: u32) -> u64 {
        let rate = if rate == 0 { 1 } else { rate as u64 };
        let frames = n.saturating_sub(self.before).saturating_mul(100);
        self.began.saturating_add(frames.div_ceil(rate))
    }
}

/// The chips latched for each frame the clock has passed by `now` since
/// they last were, whether or not the guest has taken the interrupt for it.
pub(crate) fn latch(os: &mut Os<'_>, now: u64) {
    let passed = read(os, |vdu, _| {
        let rate = vdu.screen.frame_rate;
        vdu.frames.take(Worker::Latch, now, rate)
    });
    for _ in 0..passed.unwrap_or(0).min(CATCH_UP) {
        os.vertical_sync();
    }
}

/// The frames since the last interrupt worked through: those the chips have
/// not latched latched, the flash counted down for each, then the vertical
/// sync event raised once for them all; then the hourglass's frames due.
pub(crate) fn frames(os: &mut Os<'_>) -> Result<(), Unwind> {
    let now = os.now();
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
    crate::hourglass::frames(os, now)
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
pub(crate) fn deadline(os: &mut Os<'_>) -> Option<u64> {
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
        [frame, next_latch, crate::hourglass::due(vdu, os)]
            .into_iter()
            .flatten()
            .min()
    })
    .flatten()
}

/// When the screen's next frame begins on the monotonic clock.
pub(crate) fn next_frame(os: &mut Os<'_>) -> u64 {
    let now = os.now();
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

    #[test]
    fn frames_fall_at_the_rate_from_where_the_count_began() {
        let frames = Frames::new(100);
        assert_eq!(frames.whole(100, 60), 0);
        assert_eq!(
            frames.whole(102, 60),
            1,
            "a sixtieth is under two centiseconds"
        );
        assert_eq!(frames.whole(200, 60), 60);
        assert_eq!(frames.time_of(1, 60), 102);
        assert_eq!(frames.time_of(3, 60), 105);
        assert_eq!(frames.time_of(50, 50), 200);
        assert_eq!(frames.whole(50, 60), 0, "before the count began");
    }

    #[test]
    fn the_chips_latch_the_frames_the_interrupt_has_yet_to_take() {
        let mut frames = Frames::new(100);
        assert!(!frames.waiting());
        assert_eq!(frames.take(Worker::Latch, 104, 50), 2);
        assert_eq!(frames.take(Worker::Latch, 104, 50), 0, "latched once");
        assert!(frames.waiting());
        assert_eq!(frames.take(Worker::Interrupt, 106, 50), 3);
        assert!(!frames.waiting(), "one the chips have yet to latch");
        assert_eq!(frames.take(Worker::Latch, 106, 50), 1);
    }

    #[test]
    fn a_change_of_rate_carries_the_count_on_from_the_frames_whole_then() {
        let ten_minutes = 60_000;
        let mut slower = Frames::new(0);
        assert_eq!(slower.take(Worker::Interrupt, ten_minutes, 60), 36_000);
        slower.rate_changed(ten_minutes, 60);
        assert_eq!(slower.whole(ten_minutes, 50), 36_000, "no frame lost");
        assert_eq!(
            slower.time_of(slower.counted + 1, 50),
            ten_minutes + 2,
            "the next a fiftieth on, not two minutes"
        );
        assert_eq!(slower.take(Worker::Interrupt, ten_minutes + 2, 50), 1);
        let mut faster = Frames::new(0);
        assert_eq!(faster.take(Worker::Latch, ten_minutes, 50), 30_000);
        faster.rate_changed(ten_minutes, 50);
        assert_eq!(
            faster.take(Worker::Latch, ten_minutes + 2, 60),
            1,
            "a sixtieth's frame, not six thousand"
        );
    }

    #[test]
    fn no_rate_or_time_overflows_the_count() {
        let mut frames = Frames::new(0);
        assert_eq!(
            frames.take(Worker::Latch, u64::MAX, u32::MAX),
            u64::MAX / 100,
            "the most frames a time holds"
        );
        assert_eq!(
            frames.time_of(u64::MAX, 1),
            u64::MAX,
            "the latest a frame begins"
        );
    }
}
