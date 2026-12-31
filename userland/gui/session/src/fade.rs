//! The session's fades: the whole screen up from black when it starts and
//! back down to black when it hands the screen on ([`ScreenFade`], the way
//! down played out by [`fade_to_black`]), and the desktop's backdrop
//! dissolving into the next one ([`BackdropFade`]).
//!
//! The login screen fades to black and exits, so the screen a session
//! inherits is already dark. [`ScreenFade`] drives the compositor's screen
//! reveal ([`Compositor::set_reveal`]) up out of that black over the theme's
//! own [`MotionInteraction::SessionFade`] span, and the same fade the other
//! way when the session logs out or steps aside — so the desktop dissolves
//! into the black the login screen then appears out of, and the two ends of
//! a switch meet on the same colour.
//!
//! It is one [`Fade`]: the shared motion state machine
//! decides how a duration becomes frames, when the next frame is worth
//! drawing, and that a reduced-motion theme's zero duration is complete
//! immediately — so a desktop that is not fading arms no timer and presents
//! no extra frame. Turning a fade around picks up the strength that is
//! actually on screen, so a log-out chosen while the desktop is still
//! revealing dims from where it had got to rather than flashing bright.
//!
//! Reaching full strength is announced, once an arrival, as
//! [`DESKTOP_REVEALED`]: until
//! then the desktop is on screen but dark, so "a frame was presented" is not
//! yet "a user can see the desktop". The record says in how many frames it came,
//! the longest any was waited for, how long the screen stood dark before the
//! first, and how long after it the wallpaper came, so a log tells an arrival that
//! stuttered or kept its user waiting from one that did not, on a board nothing
//! models. A departure never announces it; the
//! witness says the desktop became visible, not that it stopped being. Nor does
//! a screen still waiting for its first backdrop: the wallpaper is prepared on a
//! worker thread, and a frame carrying the backdrop colour in its place is not
//! yet the desktop the user configured
//! ([`ScreenFade::set_awaiting_backdrop`]).

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::NO_TIMEOUT_NS;
use tairix_display::{FrameRing, Presenter};
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};
use tairix_theme::{Fade, MotionInteraction};
use tairix_wm::{Color, Compositor, Surface};

use crate::switchuser::park_within;
use crate::windows::SessionWindows;

/// Range start (inclusive) reserved for the desktop session's event
/// identifiers. Per `lib/log` convention every subsystem owns a 1 000-wide
/// reserved range; the desktop session occupies `20000..21000` (adjacent to
/// the graphical login's `19000..20000`). Once shipped the numeric values
/// must never be re-used or re-numbered.
pub const DESKTOP_SESSION_RANGE_START: u32 = tairix_log::registry::DESKTOP_SESSION.start();
/// Range end (exclusive) reserved for desktop-session event identifiers.
pub const DESKTOP_SESSION_RANGE_END: u32 = tairix_log::registry::DESKTOP_SESSION.end();

/// A composited desktop frame at full reveal strength has reached
/// the display — the witness that the desktop is not merely presenting but
/// visible. Emitted once each time the desktop arrives — at a login, and when a
/// session is brought back to the screen — after the present rather than
/// on the way to it.
pub const DESKTOP_REVEALED: EventId = EventId(20_001);

/// The exact message [`DESKTOP_REVEALED`] is emitted with. A log consumer
/// (the desktop QEMU verticals' host runner gates its scan-out readback on
/// it) keys on this rendered text, so it is defined once beside the id and
/// imported by both sides.
pub const DESKTOP_REVEALED_MESSAGE: &str = "desktop fully revealed on screen";

/// The session's screen fade, in whichever direction it is currently
/// running.
pub struct ScreenFade {
    fade: Fade,
    announced: bool,
    /// Whether the desktop's first backdrop is still being prepared, which
    /// holds the reveal witness back ([`awaiting_backdrop`]).
    ///
    /// [`awaiting_backdrop`]: ScreenFade::awaiting_backdrop
    awaiting_backdrop: bool,
    /// When the screen became this session's, black until it arrives.
    taken_ns: u64,
    steps: Steps,
}

/// The steps the desktop arrived in: its fade's, and its first backdrop's dissolving
/// in.
#[derive(Default)]
struct Steps {
    began_ns: u64,
    /// How long the screen had stood dark before the first.
    dark_ns: u64,
    /// How long after they began the wallpaper came, or zero where it was there.
    papered_ns: u64,
    shown: u64,
    /// The longest one was waited for after the one before, and how long after
    /// they began that wait did.
    longest_ns: u64,
    longest_from_ns: u64,
    /// When the last frame reached the display, while what it showed had further to
    /// go. A frame after one that had not is no step: nothing was waiting for it.
    moving_since_ns: Option<u64>,
}

impl Steps {
    fn note(&mut self, now_ns: u64, moving: bool) {
        if let Some(last) = self.moving_since_ns {
            self.shown += 1;
            let waited = now_ns.saturating_sub(last);
            if waited > self.longest_ns {
                self.longest_ns = waited;
                self.longest_from_ns = last.saturating_sub(self.began_ns);
            }
        }
        self.moving_since_ns = moving.then_some(now_ns);
    }

    fn fields(&self) -> [Field<'static>; 5] {
        [
            ("frames", self.shown),
            ("longest_us", self.longest_ns / 1000),
            ("longest_from_us", self.longest_from_ns / 1000),
            ("dark_us", self.dark_ns / 1000),
            ("papered_us", self.papered_ns / 1000),
        ]
        .map(|(key, value)| Field {
            key,
            value: FieldValue::UnsignedInt(value),
        })
    }
}

impl ScreenFade {
    /// `compositor`'s screen as the login authority hands it over, black, until the
    /// session, whose it became at `taken_ns`, [arrives](Self::arrive) on it.
    #[must_use]
    pub fn dark(taken_ns: u64, compositor: &mut Compositor) -> Self {
        compositor.set_reveal(0);
        Self {
            fade: Fade::at(0),
            announced: false,
            awaiting_backdrop: false,
            taken_ns,
            steps: Steps::default(),
        }
    }

    /// The screen, handed back cleared, is this session's again from `now_ns`.
    pub fn retaken(&mut self, now_ns: u64) {
        self.taken_ns = now_ns;
    }

    /// Fade the screen up to the composed desktop from wherever it is now,
    /// applying the first frame's strength before the caller presents it.
    ///
    /// Begun once the session has nothing left to do but draw: the span is
    /// wall-clock, so whatever else is done meanwhile is steps of the fade nobody
    /// sees.
    ///
    /// A session resumed from the background does the same: it was dimmed to
    /// black on its way out and the login screen has handed the seat back
    /// cleared, so it appears exactly as a fresh session does.
    pub fn arrive(&mut self, now_ns: u64, compositor: &mut Compositor) {
        self.announced = false;
        self.steps = Steps {
            began_ns: now_ns,
            dark_ns: now_ns.saturating_sub(self.taken_ns),
            ..Steps::default()
        };
        self.turn(now_ns, compositor, u8::MAX);
    }

    /// Fade the screen down to black from wherever it is now, applying the
    /// first frame's strength before the caller presents it.
    ///
    /// What logging out and stepping aside do, before the seat is handed on
    /// cleared.
    pub fn depart(&mut self, now_ns: u64, compositor: &mut Compositor) {
        self.turn(now_ns, compositor, 0);
    }

    /// Whether the screen has reached this fade's end, so nothing more is
    /// owed and no timer is armed for it.
    #[must_use]
    pub const fn settled(&self) -> bool {
        !self.fade.running()
    }

    /// Step the fade to `now_ns`, returning whether the screen changed (and
    /// so owes a present). A settled fade is no work at all.
    ///
    /// Time drives this alone: reaching the end of the span puts the screen
    /// at that end and settles, whatever became of any frame presented on
    /// the way, so a refused present cannot leave the desktop stuck part-lit.
    /// A clock that jumped backwards settles it too, rather than stalling.
    pub fn advance(&mut self, now_ns: u64, compositor: &mut Compositor) -> bool {
        self.fade.running() && self.apply(now_ns, compositor)
    }

    /// `park_ns` shortened to this fade's next frame on a display refreshing
    /// at `refresh`, or left exactly as it is when nothing is fading — an idle
    /// desktop arms no timer of its own.
    ///
    /// A fade whose span ran out while the loop was presenting shortens it to
    /// nothing rather than leaving it alone: the frame that completes the
    /// fade is still owed, and only [`advance`](Self::advance) drawing it
    /// settles the fade.
    #[must_use]
    pub fn park_deadline_ns(&self, now_ns: u64, park_ns: u64, refresh: RefreshRate) -> u64 {
        park_within(park_ns, self.fade.next_frame_in(now_ns, refresh))
    }

    /// The wallpaper came at `now_ns`, into an arrival already under way.
    pub fn papered(&mut self, now_ns: u64) {
        self.steps.papered_ns = now_ns.saturating_sub(self.steps.began_ns);
    }

    /// Note whether the desktop's first backdrop is still being prepared.
    ///
    /// The witness below says a *user can see the desktop*, so it must not fire
    /// while the wallpaper they chose is still being read and decoded: the frame
    /// on screen would carry the backdrop colour, not their desktop. Set while
    /// the first preparation is in flight and cleared once it resolves —
    /// installed, refused, or never wanted. It gates the announcement only; the
    /// fade itself, and every frame it draws, are unaffected.
    pub fn set_awaiting_backdrop(&mut self, awaiting: bool) {
        self.awaiting_backdrop = awaiting;
    }

    /// Announce, once an arrival, that the frame just handed to the display
    /// carried the fully-revealed screen.
    ///
    /// Call this after a present that actually reached the display: a session
    /// holding no screen has shown nothing and may not claim it. Anything
    /// still fading is dark to a degree, so nothing is said until the fade
    /// has settled; a reduced-motion theme is settled from its first frame,
    /// which is where its witness lands. A fade heading for black says
    /// nothing at all, whichever end it reaches. Nor does a screen still
    /// waiting for its first backdrop ([`set_awaiting_backdrop`]).
    ///
    /// `now_ns` is when the frame reached it, and `dissolving` whether the backdrop in
    /// it had further to go: every frame of the arrival is one of the steps the
    /// announcement counts.
    ///
    /// [`set_awaiting_backdrop`]: Self::set_awaiting_backdrop
    pub fn presented<S: Sink + ?Sized>(&mut self, now_ns: u64, dissolving: bool, sink: &S) {
        if !self.announced {
            self.steps.note(now_ns, dissolving || self.fade.running());
        }
        if self.announced
            || self.awaiting_backdrop
            || self.fade.running()
            || self.fade.target() != u8::MAX
        {
            return;
        }
        self.announced = true;
        log(
            sink,
            &Event {
                level: Level::Info,
                id: DESKTOP_REVEALED,
                message: DESKTOP_REVEALED_MESSAGE,
                fields: &self.steps.fields(),
            },
        );
    }

    /// Whether the reveal witness above has been given for this arrival, so a
    /// frame the screen has since presented is one a user can see the desktop in.
    ///
    /// The precondition anything announcing a *later* bring-up milestone needs:
    /// a surface reaching the display says nothing about whether the screen it
    /// went out on was still dark, or still carrying the backdrop colour in
    /// place of the wallpaper.
    #[must_use]
    pub const fn revealed(&self) -> bool {
        self.announced
    }

    /// Point the fade at `to`, starting from the strength on screen now, and
    /// put that first frame up.
    ///
    /// The span is the compositor's own theme's session-fade duration, so
    /// the desktop cannot fade at a rate the screen it is drawn on disagrees
    /// with. Under a reduced-motion theme that duration is zero, which is
    /// already complete: the screen is at `to` here and no frame, and no
    /// timer, is ever owed.
    fn turn(&mut self, now_ns: u64, compositor: &mut Compositor, to: u8) {
        let span = compositor
            .theme()
            .motion()
            .duration(MotionInteraction::SessionFade);
        self.fade = Fade::start(now_ns, span, self.fade.strength(now_ns), to);
        self.apply(now_ns, compositor);
    }

    /// Put this fade's strength at `now_ns` on the screen, settling once it
    /// has arrived, and report whether the screen changed.
    fn apply(&mut self, now_ns: u64, compositor: &mut Compositor) -> bool {
        let strength = self.fade.strength(now_ns);
        if strength == self.fade.target() {
            self.fade.settle();
        }
        compositor.set_reveal(strength)
    }
}

/// Dissolve the screen to black on `ring`, presenting every frame of `fade`'s
/// departure, and return once it is dark.
///
/// Each frame takes the ring's latches first, so a window's present that
/// reaches the screen meanwhile is still finished as shown. Paced by `now`
/// and `park`, a timed sleep, rather than a wait-set whose unserved sources
/// would report ready on every re-park. A refused present stops the dim where
/// it got to: the seat is handed on cleared either way.
pub fn fade_to_black<R: Presenter + FrameRing>(
    fade: &mut ScreenFade,
    compositor: &mut Compositor,
    ring: &mut R,
    windows: &mut SessionWindows,
    mut now: impl FnMut() -> u64,
    mut park: impl FnMut(u64),
) {
    fade.depart(now(), compositor);
    loop {
        windows.take_latches(ring);
        if compositor.present(ring).is_err() || fade.settled() {
            return;
        }
        park(fade.park_deadline_ns(now(), NO_TIMEOUT_NS, compositor.refresh_rate()));
        fade.advance(now(), compositor);
    }
}

/// What the desktop layer is painted over.
pub struct Ground {
    /// The backdrop colour, showing wherever the picture does not reach.
    pub colour: Color,
    /// The wallpaper, fitted to the screen, where there is one.
    pub picture: Option<Surface>,
}

/// The desktop's backdrop dissolving into another: how far the one arriving has come,
/// and the ground being left.
///
/// A backdrop arriving between one frame and the next is the one change on a
/// desktop nobody can miss — it is the whole screen. So every ground change
/// dissolves over the theme's own [`MotionInteraction::BackdropChange`] span:
/// the wallpaper appearing at login once it has been read and fitted, one
/// wallpaper giving way to another when the choice changes, and a wallpaper
/// giving way back to the plain backdrop colour.
///
/// The desktop is painted whole once over the arriving ground, and the compositor mixes
/// that with the layer already on screen at the strength each step has reached
/// ([`Compositor::dissolve_desktop`]), so a step paints nothing. The ground being left is
/// kept to repaint what changes on that layer meanwhile.
///
/// A change arriving while a dissolve is still running leaves the ground that was
/// arriving, which is what the screen predominantly shows.
pub struct BackdropFade {
    fade: Fade,
    /// The arriving ground's strength on screen now: what the last
    /// [`advance`](Self::advance) showed rather than what the clock says, since the
    /// desktop is repainted from gestures that carry no time.
    strength: u8,
    left: Option<Left>,
}

struct Left {
    ground: Ground,
    /// Whether the desktop has been painted over the arriving ground.
    begun: bool,
}

impl Default for BackdropFade {
    fn default() -> Self {
        Self {
            // Settled on nothing: a desktop that has not changed its
            // backdrop yet paints the plain ground and arms no timer.
            fade: Fade::at(u8::MAX),
            strength: u8::MAX,
            left: None,
        }
    }
}

impl BackdropFade {
    /// Leave `ground` for the one just installed, over `span_ms`.
    ///
    /// A zero span — what a reduced-motion theme answers with — arrives at once, and
    /// `ground` is let go.
    pub fn begin(&mut self, now_ns: u64, span_ms: u16, ground: Ground) {
        self.fade = Fade::start(now_ns, span_ms, 0, u8::MAX);
        self.strength = self.fade.strength(now_ns);
        self.left = Some(Left {
            ground,
            begun: false,
        });
        if !self.fade.running() {
            self.arrive();
        }
    }

    /// Whether the backdrop has arrived, so the desktop owes no step and no timer is
    /// armed for one.
    #[must_use]
    pub const fn settled(&self) -> bool {
        !self.fade.running()
    }

    /// Whether the desktop is still to be painted over the arriving ground. Asked once:
    /// whoever is told so paints it.
    #[must_use]
    pub fn take_unpainted(&mut self) -> bool {
        self.left
            .as_mut()
            .is_some_and(|left| !core::mem::replace(&mut left.begun, true))
    }

    /// The ground being left, or `None` once the arriving one has replaced it.
    #[must_use]
    pub fn left(&self) -> Option<&Ground> {
        self.left.as_ref().map(|left| &left.ground)
    }

    /// The arriving ground's strength on screen, out of 255.
    #[must_use]
    pub const fn strength(&self) -> u8 {
        self.strength
    }

    /// Step to `now_ns`, answering the arriving ground's strength where it changed. An
    /// arrived backdrop is no work at all.
    ///
    /// Time drives this alone: reaching the end of the span arrives, whatever
    /// became of any frame drawn on the way. A clock that jumped backwards arrives
    /// too, rather than stalling.
    pub fn advance(&mut self, now_ns: u64) -> Option<u8> {
        if !self.fade.running() {
            return None;
        }
        let strength = self.fade.strength(now_ns);
        let changed = strength != self.strength;
        self.strength = strength;
        if strength == self.fade.target() {
            self.arrive();
        }
        changed.then_some(strength)
    }

    /// `park_ns` shortened to this fade's next frame on a display refreshing
    /// at `refresh`, or left exactly as it is when nothing is dissolving — an
    /// idle desktop arms no timer.
    #[must_use]
    pub fn park_deadline_ns(&self, now_ns: u64, park_ns: u64, refresh: RefreshRate) -> u64 {
        park_within(park_ns, self.fade.next_frame_in(now_ns, refresh))
    }

    /// Arrive now, letting the ground being left go: a desktop must not carry a picture
    /// it has finished with.
    pub fn arrive(&mut self) {
        self.fade.settle();
        self.strength = u8::MAX;
        self.left = None;
    }
}

#[cfg(test)]
#[path = "fade_tests.rs"]
mod tests;
