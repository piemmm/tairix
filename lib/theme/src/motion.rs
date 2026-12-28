//! Motion timings, density, and contrast — the non-colour, non-geometry axes
//! of a Reactive Alloy theme.
//!
//! Reactive Alloy motion is *magnetic, not liquid*: a control may lift,
//! compress, brighten, or expose a seam, driven by a state change, but never
//! runs an idle decorative loop. The one motion that runs for as long as its
//! state lasts is a busy progress trace's sweep, because the motion is what it
//! says: work is going on. The durations here are the spec §9 timing targets
//! as theme *data*, so a control never hard-codes a timing. A theme's
//! reduced-motion mode collapses every animated transition to an immediate
//! state change while the state itself still changes visibly (through
//! contrast, rail thickness, shape marks, and labels).
//!
//! Density and contrast are likewise data: they change metrics and emphasis,
//! never the *meaning* of a state (spec §6, §14, §15).

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::time::{NANOS_PER_MILLI, NANOS_PER_SEC};

/// One animated interaction, keyed to a spec §9 timing target.
///
/// A control asks the [`MotionTheme`] for the duration of the interaction it
/// is starting; the theme returns the tuned duration, or zero in
/// reduced-motion mode.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MotionInteraction {
    /// Pointer entering a control.
    HoverEnter,
    /// Pointer leaving a control.
    HoverExit,
    /// A press compressing a control.
    PressCompress,
    /// A control settling after release.
    ReleaseSettle,
    /// A panel opening.
    PanelOpen,
    /// A panel closing: quicker than it opened, because the user has already
    /// moved on to what it was opened for.
    PanelClose,
    /// A menu opening.
    MenuOpen,
    /// An event-driven job-progress pulse.
    JobProgressPulse,
    /// A recovery latch revealing itself.
    RecoveryLatchReveal,
    /// A window activating or deactivating.
    WindowActivate,
    /// A window minimizing, restoring, or toggling size.
    WindowSizeTransition,
    /// A scrollbar waking or settling.
    ScrollbarWake,
    /// A selection mark arriving on an item, or leaving one.
    SelectionChange,
    /// One whole view giving way to another — the login screen stepping from
    /// the account chooser to the chosen account's password prompt.
    StageTransition,
    /// The thing an authority refused, shaken to say so.
    AttemptRejected,
    /// A whole session's screen appearing or leaving: the login screen
    /// appearing out of black and fading back to it once a secret is
    /// accepted, and the desktop revealing from that black and dissolving
    /// back into it when the session ends.
    SessionFade,
    /// The desktop's backdrop giving way to another: the wallpaper arriving
    /// over the plain backdrop colour once it has been read and fitted, and
    /// one wallpaper dissolving into the next when the choice changes.
    ///
    /// Longer than the interactions above because it is the whole screen
    /// changing under everything else, not one control answering a gesture.
    BackdropChange,
    /// A shaken pointer growing so it can be found at a glance.
    PointerEnlarge,
    /// A found pointer settling back to its own size once it rests: slower
    /// than it grew, so the eye can follow it home.
    PointerRestore,
    /// One crossing of a busy progress trace's sweep.
    ProgressSweep,
    /// What a drag carries gathering under the pointer from where it stood.
    DragGather,
    /// A notice taking its place among those shown, or giving it up: slower
    /// than a panel answering a press, because nobody asked for it to move
    /// and the eye has to follow.
    NoticePass,
}

impl MotionInteraction {
    /// Every interaction, in the order a [`MotionTheme`]'s duration table
    /// holds them: the table is indexed by the variant, so this order is the
    /// meaning of [`MotionTheme::new`]'s argument.
    pub const ALL: [Self; 22] = [
        Self::HoverEnter,
        Self::HoverExit,
        Self::PressCompress,
        Self::ReleaseSettle,
        Self::PanelOpen,
        Self::PanelClose,
        Self::MenuOpen,
        Self::JobProgressPulse,
        Self::RecoveryLatchReveal,
        Self::WindowActivate,
        Self::WindowSizeTransition,
        Self::ScrollbarWake,
        Self::SelectionChange,
        Self::StageTransition,
        Self::AttemptRejected,
        Self::SessionFade,
        Self::BackdropChange,
        Self::PointerEnlarge,
        Self::PointerRestore,
        Self::ProgressSweep,
        Self::DragGather,
        Self::NoticePass,
    ];

    /// How many durations a [`MotionTheme`] carries.
    pub const COUNT: usize = Self::ALL.len();
}

/// The motion timings a theme provides, in milliseconds, plus the
/// reduced-motion policy.
///
/// Durations are stored as the *tuned* value; [`duration`](MotionTheme::duration)
/// returns `0` for every interaction when [`reduced_motion`](MotionTheme::reduced_motion)
/// is set, which is how a control turns animation into an immediate change
/// without a second code path.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct MotionTheme {
    durations: [u16; MotionInteraction::COUNT],
    reduced_motion: bool,
}

impl MotionTheme {
    /// Assemble a motion theme from its per-interaction durations (ms),
    /// indexed by [`MotionInteraction::ALL`].
    ///
    /// A table rather than one parameter per interaction: the durations are
    /// all the same type, so positional arguments could be transposed
    /// silently, and a new interaction would change every call site's
    /// arity.
    ///
    /// `reduced_motion` is off; use [`with_reduced_motion`](Self::with_reduced_motion)
    /// to derive the reduced variant of the same theme.
    #[must_use]
    pub const fn new(durations: [u16; MotionInteraction::COUNT]) -> Self {
        Self {
            durations,
            reduced_motion: false,
        }
    }

    /// This motion theme with reduced motion set to `reduced`.
    #[must_use]
    pub const fn with_reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced_motion = reduced;
        self
    }

    /// Whether animated transitions are suppressed in favour of immediate
    /// state changes.
    #[must_use]
    pub const fn reduced_motion(self) -> bool {
        self.reduced_motion
    }

    /// The duration of an interaction, in milliseconds.
    ///
    /// Returns `0` for every interaction when [`reduced_motion`](Self::reduced_motion)
    /// is set — an immediate state change — so a control needs no separate
    /// reduced-motion branch.
    #[must_use]
    pub const fn duration(self, interaction: MotionInteraction) -> u16 {
        if self.reduced_motion {
            return 0;
        }
        let slot = interaction as usize;
        if slot < self.durations.len() {
            self.durations[slot]
        } else {
            0
        }
    }
}

/// One animation in flight: when it began, and how long it runs for.
///
/// The consumer's counterpart to [`MotionTheme::duration`], and the single
/// definition of how a duration becomes frames. Every animated surface — a
/// selection mark moving between items, one view giving way to another, a
/// refused attempt shaking, a session fading to black — starts a timeline
/// from the theme's duration for its interaction, asks it how far through it
/// is when it paints, and asks it when to wake next. A second such state
/// machine would be a second place for an animation to stall or to leave a
/// timer armed.
///
/// It reads no clock of its own: the embedder passes the monotonic instant it
/// already holds. That is what lets a surface be animated on the host with no
/// kernel, and keeps a surface from acquiring a clock it has no other use
/// for.
///
/// Running and settled are the whole of it. A settled timeline is *complete*,
/// not pending: [`progress`](Self::progress) answers [`u8::MAX`] and
/// [`next_frame_in`](Self::next_frame_in) asks for no wake, so a
/// reduced-motion theme's zero duration renders the finished state immediately
/// and arms nothing. A running one always owes at least one more frame, and
/// stops owing only when its owner [`settle`](Self::settle)s or drops it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Timeline {
    started_ns: u64,
    duration_ns: u64,
}

impl Timeline {
    /// Nothing animating: complete, and asking for no wake.
    pub const SETTLED: Self = Self {
        started_ns: 0,
        duration_ns: 0,
    };

    /// A timeline of `duration_ms` beginning at `now_ns`.
    ///
    /// A zero duration — what a reduced-motion theme answers for every
    /// interaction — is [`SETTLED`](Self::SETTLED): the state change lands
    /// immediately and nothing is left running to wake for.
    #[must_use]
    pub fn start(now_ns: u64, duration_ms: u16) -> Self {
        if duration_ms == 0 {
            return Self::SETTLED;
        }
        Self {
            started_ns: now_ns,
            duration_ns: u64::from(duration_ms).saturating_mul(NANOS_PER_MILLI),
        }
    }

    /// Whether this timeline still has a span to run over. A settled one does
    /// not; one whose span has merely elapsed still does, until a consumer
    /// [`settle`](Self::settle)s it.
    #[must_use]
    pub const fn running(self) -> bool {
        self.duration_ns != 0
    }

    /// How far through the span `now_ns` is: `0` at the start, [`u8::MAX`] at
    /// the end.
    ///
    /// A settled timeline, an instant at or past the end, and an instant
    /// *before* the start are all complete. The last of those is a clock that
    /// jumped backwards, which settles an animation rather than stalling it on
    /// its first frame.
    #[must_use]
    pub fn progress(self, now_ns: u64) -> u8 {
        if self.duration_ns == 0 {
            return u8::MAX;
        }
        let Some(elapsed) = now_ns.checked_sub(self.started_ns) else {
            return u8::MAX;
        };
        if elapsed >= self.duration_ns {
            return u8::MAX;
        }
        let scaled = elapsed.saturating_mul(u64::from(u8::MAX)) / self.duration_ns;
        u8::try_from(scaled).unwrap_or(u8::MAX)
    }

    /// [`progress`](Self::progress) shaped so the animation starts and ends
    /// gently instead of beginning and stopping at full speed.
    ///
    /// The smoothstep of the linear progress, which is what makes a travelling
    /// element read as having weight; a fade whose *strength* is what matters
    /// takes the linear progress instead. One definition, so two animations
    /// cannot ease differently by accident.
    #[must_use]
    pub fn eased(self, now_ns: u64) -> u8 {
        smoothstep(self.progress(now_ns))
    }

    /// Whether `now_ns` has reached the end of the span, so a consumer holding
    /// this timeline has nothing left to animate and should
    /// [`settle`](Self::settle) it.
    #[must_use]
    pub fn finished(self, now_ns: u64) -> bool {
        self.progress(now_ns) == u8::MAX
    }

    /// Stop running: this timeline becomes [`SETTLED`](Self::SETTLED).
    pub const fn settle(&mut self) {
        *self = Self::SETTLED;
    }

    /// Nanoseconds until the next frame is worth drawing on a display
    /// refreshing at `refresh`, or `None` when this timeline is settled and
    /// owes nothing.
    ///
    /// A running timeline always asks for one: the nearer of the display's
    /// next frame and what remains of the span, and `0` — draw it now — once
    /// the span has run out or the clock has jumped behind the start, because
    /// that frame is the end state and nothing has drawn it yet. A finer step
    /// than the display's would compose frames nobody sees. The owner draws
    /// the frame it is given and then [`settle`](Self::settle)s or drops the
    /// timeline; that, not the clock, is what ends the asking.
    #[must_use]
    pub fn next_frame_in(self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        if self.duration_ns == 0 {
            return None;
        }
        // A clock behind the start reads as complete, so what is left of the
        // span is nothing rather than all of it.
        let remaining = now_ns
            .checked_sub(self.started_ns)
            .map_or(0, |elapsed| self.duration_ns.saturating_sub(elapsed));
        Some(remaining.min(refresh.frame_ns()))
    }
}

/// `3t² − 2t³` over the byte range: slow to leave its start and slow to
/// reach its end. [`Timeline::eased`] is this of its progress.
#[must_use]
pub fn smoothstep(progress: u8) -> u8 {
    let t = u32::from(progress);
    let max = u32::from(u8::MAX);
    // The widest term is well inside 32 bits.
    let shaped = t * t * (3 * max - 2 * t) / (max * max);
    u8::try_from(shaped.min(max)).unwrap_or(u8::MAX)
}

/// `1 − (1 − t)³` over the byte range: fast at first, settling as it
/// arrives.
#[must_use]
pub fn ease_out(progress: u8) -> u8 {
    let left = u32::from(u8::MAX - progress);
    let cubed = left * left * left / (u32::from(u8::MAX) * u32::from(u8::MAX));
    u8::MAX - u8::try_from(cubed).unwrap_or(u8::MAX)
}

/// One strength ramp in flight: a [`Timeline`] carrying a value from where it
/// started to where it is going.
///
/// A timeline answers *how far through*; a fade answers *what the strength
/// is*. Every surface that dissolves between two strengths — the login
/// screen's veil covering the screen and lifting off it again, a session's
/// screen revealing from black and going back to it — is this one state
/// machine, so the two directions cannot drift apart and a fade that
/// interrupts another resumes from what is actually on screen instead of
/// snapping somewhere it never was.
///
/// The direction is nothing more than the two ends: a ramp to [`u8::MAX`]
/// covers, a ramp to `0` uncovers, and one begun part-way simply names the
/// strength it starts from. The interpolation is linear, like every fade's,
/// because the strength is what the eye reads, not the travel.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Fade {
    timeline: Timeline,
    from: u8,
    to: u8,
}

impl Fade {
    /// Standing at `strength`: no span to run, and no frame owed.
    #[must_use]
    pub const fn at(strength: u8) -> Self {
        Self {
            timeline: Timeline::SETTLED,
            from: strength,
            to: strength,
        }
    }

    /// A fade from `from` to `to` over `duration_ms`, beginning at `now_ns`.
    ///
    /// A zero duration — a reduced-motion theme's answer for every
    /// interaction — is complete from the first read: the strength is `to`
    /// and no frame is ever owed.
    #[must_use]
    pub fn start(now_ns: u64, duration_ms: u16, from: u8, to: u8) -> Self {
        Self {
            timeline: Timeline::start(now_ns, duration_ms),
            from,
            to,
        }
    }

    /// The strength at `now_ns`: [`from`](Self::start) at the start of the
    /// span, [`to`](Self::target) at its end and ever after.
    #[must_use]
    pub fn strength(self, now_ns: u64) -> u8 {
        let progress = i64::from(self.timeline.progress(now_ns));
        let max = i64::from(u8::MAX);
        let span = i64::from(self.to) - i64::from(self.from);
        let moved = i64::from(self.from) + span * progress / max;
        u8::try_from(moved.clamp(0, max)).unwrap_or(self.to)
    }

    /// The strength this fade ends on, which is also its direction.
    #[must_use]
    pub const fn target(self) -> u8 {
        self.to
    }

    /// Whether this fade still has a span to run over — see
    /// [`Timeline::running`].
    #[must_use]
    pub const fn running(self) -> bool {
        self.timeline.running()
    }

    /// Whether `now_ns` has reached the end of the span — see
    /// [`Timeline::finished`].
    #[must_use]
    pub fn finished(self, now_ns: u64) -> bool {
        self.timeline.finished(now_ns)
    }

    /// Nanoseconds until the next frame is worth drawing on a display
    /// refreshing at `refresh`, or `None` when this fade owes nothing — see
    /// [`Timeline::next_frame_in`].
    #[must_use]
    pub fn next_frame_in(self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        self.timeline.next_frame_in(now_ns, refresh)
    }

    /// Stop running, having arrived: the strength becomes
    /// [`target`](Self::target) and stays there, and no further frame is
    /// owed. What an owner calls once it has drawn the end state.
    pub const fn settle(&mut self) {
        self.timeline.settle();
    }
}

/// One movement in flight: a [`Timeline`] carrying a position from where it
/// started to where it is going.
///
/// A [`Fade`] answers a strength; a glide answers a place — how far a surface
/// still stands from its resting place as it rises into it. It eases out
/// ([`ease_out`]): an entrance answering a gesture sets off at speed and
/// settles into place, where a start as slow as a smoothstep's reads as lag.
///
/// Retargeted part-way, a glide sets off from where it actually stands, so an
/// interrupted movement never snaps back to its old start.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Glide {
    timeline: Timeline,
    from: i32,
    to: i32,
}

impl Glide {
    /// Standing still at `at`: no span to run, and no frame owed.
    #[must_use]
    pub const fn at(at: i32) -> Self {
        Self {
            timeline: Timeline::SETTLED,
            from: at,
            to: at,
        }
    }

    /// A glide from `from` to `to` over `duration_ms`, beginning at `now_ns`.
    ///
    /// A zero duration — a reduced-motion theme's answer for every
    /// interaction — stands at `to` from the first read and owes no frame.
    #[must_use]
    pub fn start(now_ns: u64, duration_ms: u16, from: i32, to: i32) -> Self {
        Self {
            timeline: Timeline::start(now_ns, duration_ms),
            from,
            to,
        }
    }

    /// Set off from wherever this glide stands at `now_ns` towards `to`, over
    /// `duration_ms`.
    pub fn retarget(&mut self, now_ns: u64, duration_ms: u16, to: i32) {
        *self = Self::start(now_ns, duration_ms, self.value(now_ns), to);
    }

    /// Where the glide stands at `now_ns`: `from` at the start of the span,
    /// [`target`](Self::target) at its end and ever after.
    #[must_use]
    pub fn value(self, now_ns: u64) -> i32 {
        let progress = i64::from(ease_out(self.timeline.progress(now_ns)));
        let span = i64::from(self.to) - i64::from(self.from);
        let moved = i64::from(self.from) + span * progress / i64::from(u8::MAX);
        i32::try_from(moved).unwrap_or(self.to)
    }

    /// The place this glide ends at.
    #[must_use]
    pub const fn target(self) -> i32 {
        self.to
    }

    /// Whether this glide still has a span to run over — see
    /// [`Timeline::running`].
    #[must_use]
    pub const fn running(self) -> bool {
        self.timeline.running()
    }

    /// Whether `now_ns` has reached the end of the span — see
    /// [`Timeline::finished`].
    #[must_use]
    pub fn finished(self, now_ns: u64) -> bool {
        self.timeline.finished(now_ns)
    }

    /// Nanoseconds until the next frame is worth drawing on a display
    /// refreshing at `refresh`, or `None` when this glide owes nothing — see
    /// [`Timeline::next_frame_in`].
    #[must_use]
    pub fn next_frame_in(self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        self.timeline.next_frame_in(now_ns, refresh)
    }

    /// Stop running, having arrived: the glide stands at its target and owes
    /// no further frame.
    pub const fn settle(&mut self) {
        self.timeline.settle();
        self.from = self.to;
    }
}

/// The information density of a theme (spec §14).
///
/// Density changes metrics, never state semantics: a denser layout is a
/// different [`Metrics`](crate::Metrics) table
/// ([`Metrics::at_density`](crate::Metrics::at_density)), not a sibling
/// control implementation.
///
/// The enum itself is `tairix_abi::desktop::Density`, imported rather than
/// restated for the same reason [`Appearance`](crate::Appearance) is: the
/// session reports the density it composites at to every application over
/// the window channel.
pub use tairix_abi::desktop::Density;

/// The contrast policy of a theme (spec §15).
///
/// High contrast increases rim, rail, and text contrast before adding glow;
/// a monochrome-safe policy additionally requires every semantic role to be
/// distinguished by shape, not colour. Contrast never changes the meaning of
/// a state.
///
/// Imported from `tairix_abi::desktop` rather than restated, like
/// [`Density`] and [`Appearance`](crate::Appearance).
pub use tairix_abi::desktop::Contrast;

/// Whether the desktop animates a state change or steps straight to it, as
/// the window channel spells it.
///
/// [`MotionTheme`] is where a theme *holds* the policy, as the
/// [`reduced_motion`](MotionTheme::reduced_motion) flag its duration table
/// reads; this is the same decision as one value, which is what a settings
/// document stores and the session publishes.
pub use tairix_abi::desktop::Motion;

/// The clock an idle scene moves by — a screensaver, the login screen's
/// backdrop, never a control: when its next frame is due, and how far a
/// frame moves it, so every scene is paced alike.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SceneClock {
    /// When it last moved, and the seconds it had moved for by then; `None`
    /// while it holds still.
    moving: Option<(u64, f64)>,
    /// When its next frame is due.
    next_ns: u64,
    /// How long each of its frames stands.
    frame_ns: u64,
}

impl SceneClock {
    /// The fastest a moving scene draws, in millihertz: nothing in one moves
    /// fast enough for a finer step to show.
    pub const FASTEST_MHZ: u32 = 30_000;

    /// The most frames one step carries a scene, however late it came: a late
    /// wake moves it a few frames on rather than all the way to the clock.
    pub const MOST_FRAMES: u64 = 4;

    /// The share of a frame's time a scene's exposure spans: a moving thing is
    /// drawn across the ground it covered in that time, so motion reads as
    /// continuous at the pace frames are drawn, and blurs alike in every scene.
    pub const SHUTTER: f64 = 0.5;

    /// A scene setting off at `now_ns` on a display refreshing at `refresh`,
    /// or holding still when `still`.
    #[must_use]
    pub fn new(now_ns: u64, still: bool, refresh: RefreshRate) -> Self {
        let frame_ns = Self::frame_on(refresh);
        Self {
            moving: (!still).then_some((now_ns, 0.0)),
            next_ns: now_ns.saturating_add(frame_ns),
            frame_ns,
        }
    }

    /// How long a scene's frame stands on a display refreshing at `refresh`:
    /// [`whole_frames_ns`] of it at [`FASTEST_MHZ`](Self::FASTEST_MHZ).
    #[must_use]
    pub const fn frame_on(refresh: RefreshRate) -> u64 {
        whole_frames_ns(refresh, Self::FASTEST_MHZ)
    }

    /// How long each of this scene's frames stands.
    #[must_use]
    pub const fn frame_ns(&self) -> u64 {
        self.frame_ns
    }

    /// When the next frame is due, or `None` while the scene holds still.
    #[must_use]
    pub fn due_ns(&self) -> Option<u64> {
        self.moving.map(|_| self.next_ns)
    }

    /// Whether a frame is due at `now_ns`.
    #[must_use]
    pub fn frame_due(&self, now_ns: u64) -> bool {
        self.moving.is_some() && now_ns >= self.next_ns
    }

    /// The seconds of motion the scene stood at when it last moved: nought
    /// before its first frame, and always while it holds still.
    #[must_use]
    pub fn moved(&self) -> f64 {
        self.moving.map_or(0.0, |(_, moved_for)| moved_for)
    }

    /// Move on to `now_ns` on a display now refreshing at `refresh`,
    /// answering the seconds of motion the scene stands at, with its next
    /// frame due a frame later. A scene holding still stays at the start of
    /// its time.
    pub fn advance(&mut self, now_ns: u64, refresh: RefreshRate) -> f64 {
        let Some((last_ns, moved_for)) = self.moving.as_mut() else {
            return 0.0;
        };
        self.frame_ns = Self::frame_on(refresh);
        let step = now_ns
            .saturating_sub(*last_ns)
            .min(Self::MOST_FRAMES * self.frame_ns);
        *last_ns = now_ns;
        *moved_for += seconds(step);
        self.next_ns = now_ns.saturating_add(self.frame_ns);
        *moved_for
    }
}

/// How far past its cap a capped animation may draw, as a fraction of the
/// cap: the rounding a real timing's nominal rate carries, so a "60 Hz"
/// output that computes 60.003 Hz still draws every other frame at thirty.
pub(crate) const CAP_SLACK_DIVISOR: u32 = 200;

/// How long one frame of an animation held to at most `fastest_mhz` stands on
/// a display refreshing at `refresh`: the fewest whole display frames that
/// keep it there, so every frame lands on the display's own cadence rather
/// than beating against it.
#[must_use]
pub const fn whole_frames_ns(refresh: RefreshRate, fastest_mhz: u32) -> u64 {
    let cap = fastest_mhz.saturating_add(fastest_mhz / CAP_SLACK_DIVISOR);
    let cap = if cap == 0 { 1 } else { cap };
    refresh.mhz().div_ceil(cap) as u64 * refresh.frame_ns()
}

/// The longest a serve loop works through a slice of its own work before it
/// turns back to its input, on a display refreshing at `refresh`: half a
/// frame, so input and every client are still answered within the frame,
/// and never more than half of [`RefreshRate::ASSUMED`]'s, so a slow display
/// does not slow the answer.
#[must_use]
pub const fn work_slice_ns(refresh: RefreshRate) -> u64 {
    let frame = refresh.frame_ns();
    let ceiling = RefreshRate::ASSUMED.frame_ns();
    (if frame < ceiling { frame } else { ceiling }) / 2
}

/// `whole` nanoseconds as seconds.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "a monotonic span; microsecond precision is ample for motion"
)]
pub fn seconds(whole: u64) -> f64 {
    whole as f64 / f64::from(NANOS_PER_SEC)
}
