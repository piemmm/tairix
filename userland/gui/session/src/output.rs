//! The session following its display's output (`plans/DISPLAY.md` D12).
//!
//! The output is the display service's: it moves when a sink arrives or
//! leaves, or the output runs another mode, and the service announces each
//! move on [`NoticeTopic::DisplayOutput`](tairix_abi::NoticeTopic). The
//! session re-reads the output on that edge and on a present the service
//! refused for frames that no longer describe it, and converges once.

use tairix_abi::driver::display::DisplayMode;
use tairix_abi::{DriverError, NANOS_PER_SEC_U64};
use tairix_log::EventId;

/// Event id of the display's device found not to answer: the desktop's frames
/// wait for it.
pub const DISPLAY_SILENT: EventId = EventId(20_060);

/// The exact message [`DISPLAY_SILENT`] is emitted with.
pub const DISPLAY_SILENT_MESSAGE: &str = "the display's device does not answer; frames wait for it";

/// Event id of the display's device answering again.
pub const DISPLAY_ANSWERED: EventId = EventId(20_061);

/// The exact message [`DISPLAY_ANSWERED`] is emitted with.
pub const DISPLAY_ANSWERED_MESSAGE: &str = "the display's device answers again";

/// How long the display's device may be asked for a frame and not answer before
/// the session ends over it: a machine that was stopped, or whose host was short
/// of time, has come round well within it.
pub const SILENCE_BORNE_NS: u64 = 10 * NANOS_PER_SEC_U64;

/// The most that passes between two askings that counts as asking, as long as a
/// driver may fairly wait for its device. Past it the machine was stopped, or the
/// screen was dark, and nobody was asked.
const ASKED_WITHIN_NS: u64 = NANOS_PER_SEC_U64;

/// What the output asks of the session's frames.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Follow {
    /// There is no output: give the frames back and compose nothing.
    Release,
    /// The output runs the mode the frames are shaped for: show the whole
    /// screen again, for the sink that may be new.
    Repaint,
    /// The output runs `mode`: establish frames for it and re-lay everything
    /// mode-sized.
    Reconfigure(DisplayMode),
}

impl Follow {
    /// What `output` asks of a session holding frames shaped for `held`, if
    /// any. `forgotten` says the service refused those frames as unknown — a
    /// restarted service holds no configuration — so they are established
    /// again even for the mode they are shaped for.
    #[must_use]
    pub fn of(output: Option<DisplayMode>, held: Option<DisplayMode>, forgotten: bool) -> Self {
        match output {
            None => Self::Release,
            Some(mode) if held == Some(mode) && !forgotten => Self::Repaint,
            Some(mode) => Self::Reconfigure(mode),
        }
    }
}

/// What a refused present means for the session.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The seat's lease is gone: the session is over.
    SeatLost,
    /// The frames do not describe the output any more: re-read it.
    /// `forgotten` when the service holds no configuration for them at all.
    Follow {
        /// The service knows nothing of the frames.
        forgotten: bool,
    },
    /// The display is still taking the last frame, or its device is behind: the
    /// damage waits for the next.
    Owed,
    /// The display's device did not answer, and may yet: the damage waits for
    /// it.
    Silent,
    /// The display failed.
    Failed,
}

impl Refusal {
    /// What the service's refusal `err` of a present means.
    #[must_use]
    pub const fn of(err: DriverError) -> Self {
        match err {
            DriverError::SeatRevoked | DriverError::PermissionDenied => Self::SeatLost,
            DriverError::Stale => Self::Follow { forgotten: false },
            DriverError::NotFound => Self::Follow { forgotten: true },
            DriverError::Busy => Self::Owed,
            DriverError::DeviceOffline => Self::Silent,
            _ => Self::Failed,
        }
    }
}

/// Whether the session's frames reach the display.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FrameReach {
    /// Frames the service refused wait for the output to be followed: whether
    /// it had forgotten them.
    follows: Option<bool>,
    /// What is known of the display's device not answering, while it has taken no
    /// frame since.
    unanswered: Option<Unanswered>,
}

/// The display's device not answering.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Unanswered {
    /// When it was first found so.
    since: u64,
    /// When it last was.
    last: u64,
    /// How long it has been asked.
    asked_ns: u64,
}

/// What the display's device not answering asks of the session.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Silence {
    /// It has just begun.
    Began,
    /// It goes on, and is borne.
    Borne,
    /// It has outlasted [`SILENCE_BORNE_NS`] of asking: the display failed.
    Outlasted,
}

impl FrameReach {
    /// Whether frames wait for the output to be followed.
    #[must_use]
    pub const fn is_suspended(&self) -> bool {
        self.follows.is_some()
    }

    /// What of the `display` held takes frames: none while they wait for the
    /// output to be followed.
    #[must_use]
    pub fn through<'display, D>(&self, display: Option<&'display D>) -> Option<&'display D> {
        display.filter(|_| !self.is_suspended())
    }

    /// Hold frames until the output is followed, the service having
    /// `forgotten` them or not.
    pub fn suspend(&mut self, forgotten: bool) {
        self.follows = Some(forgotten);
    }

    /// The output is followed now, or read afresh: answers whether the service
    /// had forgotten the frames held.
    pub fn follow(&mut self) -> bool {
        self.follows.take().unwrap_or(false)
    }

    /// The display's device did not answer at `now_ns`.
    pub fn silent(&mut self, now_ns: u64) -> Silence {
        let Some(unanswered) = &mut self.unanswered else {
            self.unanswered = Some(Unanswered {
                since: now_ns,
                last: now_ns,
                asked_ns: 0,
            });
            return Silence::Began;
        };
        let passed = now_ns.saturating_sub(unanswered.last);
        unanswered.asked_ns += passed.min(ASKED_WITHIN_NS);
        unanswered.last = now_ns;
        if unanswered.asked_ns < SILENCE_BORNE_NS {
            Silence::Borne
        } else {
            Silence::Outlasted
        }
    }

    /// The display's device has answered by `now_ns`, though it has yet to take a
    /// frame: how long it is asked for nothing counts from there.
    pub fn heard(&mut self, now_ns: u64) {
        if let Some(unanswered) = &mut self.unanswered {
            unanswered.last = now_ns;
            unanswered.asked_ns = 0;
        }
    }

    /// The display took a frame at `now_ns`: answers how long its device had
    /// not answered, where it had not.
    pub fn answered(&mut self, now_ns: u64) -> Option<u64> {
        let unanswered = self.unanswered.take()?;
        Some(now_ns.saturating_sub(unanswered.since))
    }
}

#[cfg(test)]
mod tests {
    use tairix_abi::driver::display::{DisplayFormat, DisplayMode};
    use tairix_abi::{DriverError, NANOS_PER_SEC_U64};

    use super::{Follow, FrameReach, Refusal, Silence, SILENCE_BORNE_NS};

    const SMALL: DisplayMode = DisplayMode {
        width_px: 1024,
        height_px: 768,
        stride_bytes: 4096,
        format: DisplayFormat::Bgra8888,
    };

    const LARGE: DisplayMode = DisplayMode {
        width_px: 1920,
        height_px: 1080,
        stride_bytes: 7680,
        format: DisplayFormat::Bgra8888,
    };

    #[test]
    fn no_output_gives_the_frames_back_whatever_they_are() {
        for held in [None, Some(SMALL)] {
            for forgotten in [false, true] {
                assert_eq!(Follow::of(None, held, forgotten), Follow::Release);
            }
        }
    }

    #[test]
    fn the_mode_the_frames_hold_is_repainted_rather_than_rebuilt() {
        assert_eq!(Follow::of(Some(SMALL), Some(SMALL), false), Follow::Repaint);
    }

    #[test]
    fn another_mode_or_no_frames_establishes_frames_for_the_output() {
        assert_eq!(
            Follow::of(Some(LARGE), Some(SMALL), false),
            Follow::Reconfigure(LARGE)
        );
        assert_eq!(
            Follow::of(Some(SMALL), None, false),
            Follow::Reconfigure(SMALL)
        );
    }

    #[test]
    fn frames_a_restarted_service_forgot_are_established_again() {
        assert_eq!(
            Follow::of(Some(SMALL), Some(SMALL), true),
            Follow::Reconfigure(SMALL)
        );
    }

    #[test]
    fn a_refused_present_is_read_for_what_it_says() {
        assert_eq!(Refusal::of(DriverError::SeatRevoked), Refusal::SeatLost);
        assert_eq!(
            Refusal::of(DriverError::PermissionDenied),
            Refusal::SeatLost
        );
        assert_eq!(
            Refusal::of(DriverError::Stale),
            Refusal::Follow { forgotten: false }
        );
        assert_eq!(
            Refusal::of(DriverError::NotFound),
            Refusal::Follow { forgotten: true }
        );
        assert_eq!(Refusal::of(DriverError::DeviceFault), Refusal::Failed);
        assert_eq!(
            Refusal::of(DriverError::Busy),
            Refusal::Owed,
            "a frame the display is still taking never ends the session"
        );
        assert_eq!(Refusal::of(DriverError::DeviceOffline), Refusal::Silent);
    }

    /// Ask a device that answers nothing every `every_ns` from `from_ns` on, until
    /// that is borne no longer: how many more times it was asked, and when last.
    fn asked_until_outlasted(reach: &mut FrameReach, from_ns: u64, every_ns: u64) -> (u64, u64) {
        let asked = (1..1000).find(|at| reach.silent(from_ns + at * every_ns) != Silence::Borne);
        let asked = asked.expect("at last");
        (asked, from_ns + asked * every_ns)
    }

    #[test]
    fn a_device_that_stops_answering_is_borne_while_it_is_asked_for_ten_seconds() {
        for every_ns in [16 * 1_000_000, 250 * 1_000_000, NANOS_PER_SEC_U64] {
            let mut reach = FrameReach::default();
            assert_eq!(reach.silent(100), Silence::Began);
            let (_, last) = asked_until_outlasted(&mut reach, 100, every_ns);
            let borne = last - 100;
            assert!(
                (SILENCE_BORNE_NS..SILENCE_BORNE_NS + every_ns).contains(&borne),
                "{borne} asked every {every_ns}"
            );
        }
    }

    #[test]
    fn an_answer_ends_the_silence_and_the_next_is_borne_as_long() {
        let mut reach = FrameReach::default();
        assert_eq!(reach.answered(50), None, "it was never silent");
        assert_eq!(reach.silent(100), Silence::Began);
        assert_eq!(reach.silent(700), Silence::Borne);
        assert_eq!(reach.answered(900), Some(800));
        assert_eq!(reach.answered(950), None, "told once");
        assert_eq!(reach.silent(1000), Silence::Began);
        let (asked, _) = asked_until_outlasted(&mut reach, 1000, NANOS_PER_SEC_U64);
        assert_eq!(asked, 10);
    }

    /// Regression: a frame refused just before the machine was stopped, or the
    /// screen went dark, and another refused once it came back ended the session, as
    /// if it had been asking for frames all the while.
    #[test]
    fn only_the_time_frames_are_asked_for_counts_as_silence() {
        let mut reach = FrameReach::default();
        let hour = 3600 * NANOS_PER_SEC_U64;
        assert_eq!(reach.silent(100), Silence::Began);
        for back in 1..10 {
            assert_eq!(reach.silent(100 + back * hour), Silence::Borne);
        }
        assert_eq!(reach.silent(100 + 10 * hour), Silence::Outlasted);
        assert_eq!(
            reach.answered(100 + 11 * hour),
            Some(11 * hour),
            "told since it began"
        );
    }

    /// Regression: a device that answered everything, but each frame too late to be
    /// shown, was counted as silent for as long as it was that slow.
    #[test]
    fn a_device_that_is_behind_is_never_found_gone() {
        let mut reach = FrameReach::default();
        reach.heard(50);
        assert_eq!(reach.silent(100), Silence::Began);
        let mut now = 100;
        for _ in 0..20 {
            for _ in 0..9 {
                now += NANOS_PER_SEC_U64;
                assert_eq!(reach.silent(now), Silence::Borne);
            }
            now += NANOS_PER_SEC_U64;
            reach.heard(now);
        }
        let (asked, _) = asked_until_outlasted(&mut reach, now, NANOS_PER_SEC_U64);
        assert_eq!(asked, 10, "silent from there on");
    }

    #[test]
    fn frames_reach_the_display_held_but_while_they_wait_for_its_output() {
        let mut reach = FrameReach::default();
        let display = 7;
        assert_eq!(reach.through(Some(&display)), Some(&display));
        reach.suspend(false);
        assert_eq!(reach.through(Some(&display)), None);
        reach.follow();
        assert_eq!(reach.through(Some(&display)), Some(&display));
        assert_eq!(reach.through(None::<&i32>), None);
    }

    #[test]
    fn frames_wait_for_the_output_until_it_is_followed() {
        let mut reach = FrameReach::default();
        assert!(!reach.is_suspended());
        assert!(!reach.follow());
        for forgotten in [false, true] {
            reach.suspend(forgotten);
            assert!(reach.is_suspended());
            assert_eq!(reach.follow(), forgotten);
            assert!(!reach.is_suspended());
        }
    }
}
