//! How often frames are drawn and how large: as large as the window, as often as leaves time
//! for that; or where they may be enlarged, as large as leaves the display a new one at every
//! turn of it, or failing that at every other, or every third.

use tairix_gpu::timing::Spread;

/// The shares of a window's sides frames are drawn at, in eighths: all of it, the least
/// before they are drawn more seldom instead, and the least there is.
const WHOLE: u32 = 8;
const CLEAR: u32 = 5;
const LEAST: u32 = 4;

/// What frames that may be enlarged are drawn at until one has been timed.
const FIRST: u32 = 6;

/// The most turns of the display a frame is given: where smaller ones are drawn before they
/// come more seldom, and where none are.
const SMOOTH: u32 = 3;
const SLOWEST: u32 = 12;

/// The frames heard of before they are judged, and those after a change that say nothing
/// of it: they were begun before it.
const HEARD: usize = 12;
const STALE: usize = 4;

/// The thousandths of its turns a frame's drawing may take, the rest being the desktop's;
/// and of those, what it may take before frames are drawn larger.
const OURS: u64 = 880;
const EASY: u64 = 820;

/// How many times in a row there has to be room for larger frames before they are drawn.
const SURE: u32 = 4;

/// The thousandths of a whole frame's drawing that cost the same whatever size it is drawn:
/// its corners, its shadows, and the images it is made of. What is taken for it until two
/// sizes have been timed, and what it may be.
const FIXED: u64 = 250;
const FIXED_WITHIN: (u64, u64) = (50, 900);

/// How frames are drawn.
#[derive(Copy, Clone, Debug)]
pub struct Pace {
    /// Whether frames may be drawn smaller than the window and enlarged to it.
    upscales: bool,
    eighths: u32,
    turns: u32,
    /// What each frame heard of took the device, and the cores.
    heard: [[u64; HEARD]; 2],
    count: usize,
    stale: usize,
    room: u32,
    /// The part of a whole frame that no smaller size saves.
    fixed: u64,
    /// The last size frames were drawn at, and what they took, until this one is timed.
    before: Option<(u32, u64)>,
}

/// How much of a frame a side of `eighths` makes, in sixty-fourths.
fn area(eighths: u32) -> u64 {
    u64::from(eighths) * u64::from(eighths)
}

impl Default for Pace {
    fn default() -> Self {
        Self::new()
    }
}

impl Pace {
    /// None drawn yet, and none to be enlarged.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            upscales: false,
            eighths: WHOLE,
            turns: 1,
            heard: [[0; HEARD]; 2],
            count: 0,
            stale: STALE,
            room: 0,
            fixed: FIXED,
            before: None,
        }
    }

    /// Whether frames may be drawn smaller than the window and enlarged to it.
    #[must_use]
    pub const fn upscales(&self) -> bool {
        self.upscales
    }

    /// Have frames drawn smaller and enlarged wherever that keeps them coming, or never.
    pub const fn upscale(&mut self, on: bool) {
        *self = Self {
            upscales: on,
            eighths: if on { FIRST } else { WHOLE },
            ..Self::new()
        };
    }

    /// The pixels frames for a window `size` pixels across and down are drawn at.
    #[must_use]
    pub fn extent(&self, size: (u32, u32)) -> (u32, u32) {
        let part = |side: u32| (side.saturating_mul(self.eighths) / WHOLE).max(1);
        (part(size.0), part(size.1))
    }

    /// How many turns of the display each is given.
    #[must_use]
    pub const fn turns(&self) -> u32 {
        self.turns
    }

    /// Hear that a frame took the device `device` nanoseconds and the cores `cores`, the
    /// display turning every `turn` of them: whether frames are drawn otherwise from here.
    pub fn hear(&mut self, device: u64, cores: u64, turn: u64) -> bool {
        if self.stale > 0 {
            self.stale -= 1;
            return false;
        }
        for (heard, took) in self.heard.iter_mut().zip([device, cores]) {
            heard[self.count] = took;
        }
        self.count += 1;
        if self.count < HEARD {
            return false;
        }
        self.count = 0;
        let [took, cores] = self.heard.each_mut().map(|heard| Spread::of(heard).middle);
        self.learn(took);
        let (eighths, turns) = self.best(took, cores, turn, OURS);
        let now = (self.eighths, self.turns);
        let fewer = turns > self.turns || (turns == self.turns && eighths < self.eighths);
        if fewer {
            return self.change((eighths, turns), took);
        }
        let easy = self.best(took, cores, turn, EASY);
        self.room = if easy.1 < now.1 || (easy.1 == now.1 && easy.0 > now.0) {
            self.room + 1
        } else {
            0
        };
        if self.room < SURE {
            return false;
        }
        self.change(easy, took)
    }

    /// The largest frames, in as few turns of the display as will do, that leave each of its
    /// turns no more than `share` thousandths full: where those drawn now take the device
    /// `took`, and the cores `cores` of any size.
    fn best(&self, took: u64, cores: u64, turn: u64, share: u64) -> (u32, u32) {
        let (clear, slowest, least) = if self.upscales {
            (CLEAR, SMOOTH, LEAST)
        } else {
            (WHOLE, SLOWEST, WHOLE)
        };
        for turns in 1..=slowest {
            let ours = turn.saturating_mul(u64::from(turns)) / 1000 * share;
            if cores > ours {
                continue;
            }
            let fits = |&eighths: &u32| self.taking(took, eighths) <= ours;
            if let Some(eighths) = (clear..=WHOLE).rev().find(fits) {
                return (eighths, turns);
            }
        }
        (least, slowest)
    }

    /// What the device takes over a frame `eighths` large, those drawn now taking it `took`.
    fn taking(&self, took: u64, eighths: u32) -> u64 {
        let share = |eighths| self.fixed * area(WHOLE) + (1000 - self.fixed) * area(eighths);
        took.saturating_mul(share(eighths)) / share(self.eighths)
    }

    /// Tell what no smaller frame saves from what the last size took and this one does.
    fn learn(&mut self, took: u64) {
        let Some((eighths, before)) = self.before.take() else {
            return;
        };
        let (large, small) = if eighths > self.eighths {
            ((eighths, before), (self.eighths, took))
        } else {
            ((self.eighths, took), (eighths, before))
        };
        let between = area(large.0) - area(small.0);
        if between == 0 {
            return;
        }
        // What each of a whole frame's parts takes, and what all of them do.
        let each = large.1.saturating_sub(small.1) / between;
        let moving = each * area(WHOLE);
        let whole = large.1.saturating_add(each * (area(WHOLE) - area(large.0)));
        let fixed = whole.saturating_sub(moving).saturating_mul(1000) / whole.max(1);
        self.fixed = fixed.clamp(FIXED_WITHIN.0, FIXED_WITHIN.1);
    }

    /// Draw frames `eighths` large from here, each given `turns`, those until now having
    /// taken `took`: whether that is another way than they were.
    fn change(&mut self, (eighths, turns): (u32, u32), took: u64) -> bool {
        let changed = (eighths, turns) != (self.eighths, self.turns);
        if changed {
            self.before = Some((self.eighths, took));
        }
        (self.eighths, self.turns) = (eighths, turns);
        (self.stale, self.room) = (STALE, 0);
        changed
    }
}

#[cfg(test)]
#[path = "pace_tests.rs"]
mod tests;
