//! Whoever watches: where in the journey they are, whether it goes on, and which way they
//! look aside from it.

use tairix_abi::input::PointerButtonCode;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::PointerAction;
use tairix_util::mathf::{self, clamp};

use crate::journey::{around, Moment};

/// The most seconds passed over at once: a machine held up for longer goes on from where it
/// was, or it would leap.
const MOST_AT_ONCE: f64 = 0.25;

/// How far a drag across all of the window turns whoever watches, in radians, and how far up
/// or down they may look.
const TURN: f64 = 1.6;
const STEEPEST: f64 = 1.2;

/// The seconds the way ahead takes to draw half of a look aside back to it.
const BACK: f64 = 0.7;

/// The aside less than which is none.
const NONE: f64 = 1e-4;

/// Where they are, and how they look.
#[derive(Copy, Clone, Debug)]
pub struct Watch {
    /// The seconds since the journey began.
    at: f64,
    held: bool,
    /// When it was last worked out how far along it is.
    last: Option<u64>,
    /// How far round and up they look from the way ahead.
    aside: (f64, f64),
    /// Where a drag that turns them has reached.
    drag: Option<(u32, u32)>,
}

impl Watch {
    /// At `at` seconds, `held` there or not.
    #[must_use]
    pub const fn new(at: f64, held: bool) -> Self {
        Self {
            at,
            held,
            last: None,
            aside: (0.0, 0.0),
            drag: None,
        }
    }

    /// The seconds since the journey began.
    #[must_use]
    pub const fn at(&self) -> f64 {
        self.at
    }

    /// Whether it is held.
    #[must_use]
    pub const fn held(&self) -> bool {
        self.held
    }

    /// Hold it, or let it go on from there: none of the time it was held for is behind.
    pub const fn hold(&mut self, held: bool) {
        (self.held, self.last) = (held, None);
    }

    /// Be `by` seconds further along it, or back, past either end to the other.
    pub fn skip(&mut self, by: f64) {
        self.at = around(self.at + by);
    }

    /// From its start.
    pub const fn restart(&mut self) {
        self.at = 0.0;
    }

    /// Let no time pass until the next [`Self::go_on`]: nothing was shown meanwhile.
    pub const fn away(&mut self) {
        self.last = None;
        self.drag = None;
    }

    /// Be as far along it as the clock's reading `now_ns` makes it.
    pub fn go_on(&mut self, now_ns: u64) {
        let last = self.last.replace(now_ns).unwrap_or(now_ns);
        let gone = seconds(now_ns.saturating_sub(last));
        if self.held {
            return;
        }
        let gone = clamp(gone, 0.0, MOST_AT_ONCE);
        self.at = around(self.at + gone);
        if self.drag.is_none() {
            let left = mathf::exp2(-gone / BACK);
            let drawn = |by: f64| if by.abs() < NONE { 0.0 } else { by * left };
            self.aside = (drawn(self.aside.0), drawn(self.aside.1));
        }
    }

    /// Take in the pointer at `(x, y)` of a window `size` pixels: a drag turns whoever
    /// watches, as it would draw the picture with it. Whether that changed what they see.
    pub fn pointer(&mut self, (x, y): (u32, u32), size: (u32, u32), did: PointerAction) -> bool {
        match did {
            PointerAction::Pressed(PointerButtonCode::Primary) => self.drag = Some((x, y)),
            PointerAction::Released(PointerButtonCode::Primary) | PointerAction::Cancelled => {
                self.drag = None;
            }
            PointerAction::Moved => {
                let Some(from) = self.drag.replace((x, y)) else {
                    self.drag = None;
                    return false;
                };
                let wide = f64::from(size.0.max(1));
                let by = |from: u32, to: u32| (f64::from(from) - f64::from(to)) / wide * TURN;
                let (round, up) = self.aside;
                let round = round + by(from.0, x);
                self.aside = (round, clamp(up - by(from.1, y), -STEEPEST, STEEPEST));
                return from != (x, y);
            }
            _ => {}
        }
        false
    }

    /// The moment they see where frames come `beat_ns` nanoseconds apart: held, the same one
    /// again and again.
    #[must_use]
    pub fn moment(&self, beat_ns: u64) -> Moment {
        let moment = Moment::at(self.at).aside(self.aside);
        if self.held {
            moment
        } else {
            moment.since(seconds(beat_ns))
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "a frame's nanoseconds, which a double counts exactly"
)]
fn seconds(ns: u64) -> f64 {
    ns as f64 / NANOS_PER_SEC_U64 as f64
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
