//! A popover's window rising into place as it opens and sinking away as it
//! closes, so the launcher and the notification popover arrive and leave
//! alike.
//!
//! A reduced-motion theme, every duration zero, lands each movement at its
//! end and asks for no frame.

use tairix_abi::driver::display::RefreshRate;
use tairix_geometry::{to_i32, Scale};
use tairix_theme::{Fade, Glide};

/// How far a window rises as it opens, in logical pixels.
pub(crate) const RISE: u32 = 16;

/// How far a window sinks as it closes, in logical pixels.
pub(crate) const SINK: u32 = 8;

/// How far from its place a window stands, and how strongly it is drawn. It
/// stands in place, whole, until it is first moved.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Surfacing {
    window: Glide,
    opacity: Fade,
    departing: bool,
}

impl Surfacing {
    /// In place, and whole.
    pub(crate) const RESTING: Self = Self {
        window: Glide::at(0),
        opacity: Fade::at(u8::MAX),
        departing: false,
    };

    /// Rise into place and fade in over `duration_ms`: from below it, or from
    /// wherever the window stands while it is still leaving.
    pub(crate) fn open(&mut self, now_ns: u64, duration_ms: u16, scale: Scale) {
        let (from, strength) = if self.departing {
            self.placement(now_ns)
        } else {
            (to_i32(scale.scale_length(RISE)), 0)
        };
        self.window = Glide::start(now_ns, duration_ms, from, 0);
        self.opacity = Fade::start(now_ns, duration_ms, strength, u8::MAX);
        self.departing = false;
    }

    /// Sink and fade away over `duration_ms` from wherever the window stands.
    pub(crate) fn close(&mut self, now_ns: u64, duration_ms: u16, scale: Scale) {
        let (from, strength) = self.placement(now_ns);
        self.window = Glide::start(now_ns, duration_ms, from, to_i32(scale.scale_length(SINK)));
        self.opacity = Fade::start(now_ns, duration_ms, strength, 0);
        self.departing = duration_ms != 0;
    }

    /// Land a departure at its end at once, answering whether one was
    /// leaving.
    pub(crate) fn finish(&mut self) -> bool {
        if !self.departing {
            return false;
        }
        self.window.settle();
        self.opacity.settle();
        self.departing = false;
        true
    }

    /// Whether the closed window is still leaving the screen.
    pub(crate) const fn departing(&self) -> bool {
        self.departing
    }

    /// Whether the window is still moving or fading.
    pub(crate) const fn moving(&self) -> bool {
        self.window.running() || self.opacity.running()
    }

    /// How far toward the bar the window stands at `at_ns`, and how strongly
    /// it is drawn.
    pub(crate) fn placement(&self, at_ns: u64) -> (i32, u8) {
        (self.window.value(at_ns), self.opacity.strength(at_ns))
    }

    /// Step to `now_ns`, answering whether this frame places the window
    /// anew. A movement that has run out is drawn at its end in this frame
    /// and owes nothing after it.
    pub(crate) fn advance(&mut self, now_ns: u64) -> bool {
        let moved = self.moving();
        if self.window.finished(now_ns) {
            self.window.settle();
        }
        if self.opacity.finished(now_ns) {
            self.opacity.settle();
        }
        self.departing &= self.moving();
        moved
    }

    /// Nanoseconds until the next frame is worth drawing on a display
    /// refreshing at `refresh`, or `None` while nothing moves.
    pub(crate) fn next_frame_in(&self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        [
            self.window.next_frame_in(now_ns, refresh),
            self.opacity.next_frame_in(now_ns, refresh),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}
