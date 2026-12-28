//! How much sound a program making it as it goes keeps queued: all of it is
//! latency, so the least until the program has been late, and then as much as
//! that lateness drained of it and a margin over.
//!
//! A refill finds what the device has not yet taken. What it took since the
//! queue was full is how late the program can be, whatever the device takes
//! at a time, so neither the device's period nor a clock is asked. A program
//! too slow to fill its queue again is given one step more and no other: a
//! longer queue would not make it faster.

use crate::mailbox::Pace;

/// The least kept queued, in frames at [`AT_HZ`]: two of the longest periods
/// the audio service runs a device at, and a little over.
const LEAST_FRAMES: u32 = 2_048;
/// The rate the least is told at, in hertz.
const AT_HZ: u32 = 48_000;
/// The most a queue grows to, in its least: a sixth of a second, past which
/// the lateness would be heard whatever was queued.
const GROWS: u32 = 4;
/// How long a queue is watched before some of what it never needed is given
/// back, in seconds of its sound.
const WATCHED_SECS: u32 = 10;
/// The share of it given back: slowly, so a lateness that comes again soon
/// finds most of the queue it needed.
const GIVES_BACK: u32 = 8;

/// The latency a stream at `hz` is asked for, so its ring holds the longest
/// queue kept in it.
pub(crate) fn asked(hz: u32) -> u32 {
    least(hz).saturating_mul(GROWS)
}

/// The least kept queued at `hz`.
fn least(hz: u32) -> u32 {
    let frames = u64::from(LEAST_FRAMES) * u64::from(hz) / u64::from(AT_HZ);
    u32::try_from(frames).unwrap_or(u32::MAX)
}

/// A stream's queue, as deep as its program has been late.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Cushion {
    pace: Pace,
    least: u32,
    most: u32,
    target: u32,
    /// The fullest it has been since it last rested, up to its target.
    full: u32,
    /// The deepest a refill showed it had to be, over the sound watched.
    needed: u32,
    /// The frames watched at a time, and those of them still to come.
    watched: u32,
    ahead: u32,
}

impl Cushion {
    /// The queue of a stream at `hz` whose ring holds `ring` frames, written
    /// by a program paced by `pace`.
    pub(crate) fn new(hz: u32, ring: u32, pace: Pace) -> Self {
        let least = least(hz).min(ring);
        let watched = hz.saturating_mul(WATCHED_SECS);
        Self {
            pace,
            least,
            most: ring,
            target: least,
            full: 0,
            needed: 0,
            watched,
            ahead: watched,
        }
    }

    /// The frames to keep queued.
    pub(crate) const fn target(&self) -> u32 {
        self.target
    }

    /// A refill of `written` frames comes, `found` still queued: the target
    /// made what that shows it needs, where it was less, and the frames of
    /// silence to play ahead of it.
    ///
    /// A program keeping its own clock makes no more sound than time passes,
    /// so silence fills its queue where it ran dry: one gap, where a queue
    /// left shallow would run dry again and again.
    pub(crate) fn refilling(&mut self, found: u32, written: u32) -> u32 {
        let need = self.need(found).min(self.most);
        self.needed = self.needed.max(need);
        self.target = self.target.max(need);
        match self.pace {
            Pace::Clock if found == 0 => self.target.saturating_sub(written),
            Pace::Clock | Pace::Notices => 0,
        }
    }

    /// The refill made, `written` frames of it, and `holds` queued.
    pub(crate) fn refilled(&mut self, written: u32, holds: u32) {
        self.full = self.full.max(holds).min(self.target);
        self.ahead = self.ahead.saturating_sub(written);
        if self.ahead == 0 {
            self.give_back();
        }
    }

    /// How deep a queue `found` this low should have been: what was taken of
    /// it, and half the least over, a device's longest period, so a refill
    /// that much later still leaves no gap. One found dry says only that it
    /// was not enough, so half as much again is tried.
    fn need(&self, found: u32) -> u32 {
        let margin = self.least / 2;
        let over = if found == 0 {
            margin.max(self.full / 2)
        } else {
            margin
        };
        self.full.saturating_sub(found).saturating_add(over)
    }

    /// Some of what no refill watched had needed given back, and the next
    /// watched.
    fn give_back(&mut self) {
        let spare = self.target.saturating_sub(self.needed.max(self.least));
        self.target -= spare.div_ceil(GIVES_BACK);
        self.full = self.full.min(self.target);
        self.needed = 0;
        self.ahead = self.watched;
    }

    /// The program stops for now: what drains until its next refill is no
    /// lateness of its.
    pub(crate) const fn rest(&mut self) {
        self.full = 0;
    }
}

#[cfg(test)]
#[path = "cushion_tests.rs"]
mod tests;
