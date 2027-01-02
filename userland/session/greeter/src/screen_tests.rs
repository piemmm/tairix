use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::{Deref, DerefMut};

use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, BufferId, DamageList, DamageRect, DisplayFormat, DisplayMode,
    DisplayPower, RefreshRate,
};
use tairix_abi::input::{PointerButtonCode, PointerInput};
use tairix_abi::session_ipc::{SessionRequest, SessionVerdict};
use tairix_abi::time::{Duration64, Time64, NANOS_PER_SEC_U64};
use tairix_abi::{DriverError, Errno, NO_TIMEOUT_NS};
use tairix_cursor::{CursorImage, PlacedCursor};
use tairix_display::{
    fitted_damage, scanout_len, Base, BaseFrame, ChannelOrder, DrawInPlace, LayerPresenter,
    Presenter, SwitchedOff,
};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_greeter::{AccountTile, Verdict};
use tairix_input::{InputEvent, Key, Modifiers, NamedKey};
use tairix_raster::Pixel;
use tairix_theme::motion::SceneClock;
use tairix_theme::{MotionInteraction, Theme};

use super::LoginScreen;
use crate::accounts::SessionTransport;
use crate::cursor::pointer_image;
use crate::frame::Composer;
use crate::test_courier::Inline;
use crate::verify::Answer;
use crate::wait::ENERGY_SAVING_AFTER_NS;
use tairix_abi::time::NANOS_PER_SEC_U64 as SEC;

const SECRET: &str = "open-sesame";

/// What one showing of the screen put on its display.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Present {
    Nothing,
    /// These parts of the frame, drawn again.
    Region(DamageList),
    /// The whole of it.
    Whole,
}

impl Present {
    /// The present of what `damage` names of a `screen`.
    fn of(damage: &Region, screen: Rect) -> Self {
        match fitted_damage(damage) {
            None => Self::Nothing,
            Some(_) if damage.rects() == [screen] => Self::Whole,
            Some(list) => Self::Region(list),
        }
    }
}

/// `damage` as a geometry rectangle.
fn rect_of(damage: DamageRect) -> Rect {
    Rect::new(
        i32::try_from(damage.x).expect("a small screen"),
        i32::try_from(damage.y).expect("a small screen"),
        damage.width_px,
        damage.height_px,
    )
}

/// What a park round holding one input did: the step it took, and the frame
/// the round then drew.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Drawn {
    present: Present,
    verified: bool,
    answer: Option<Answer>,
}

impl Drawn {
    /// A round that did nothing.
    const QUIET: Self = Self {
        present: Present::Nothing,
        verified: false,
        answer: None,
    };
}

/// The screen as these tests run it, its authority carried at once, on a display of
/// its own.
struct Login {
    screen: LoginScreen<Inline<Authority>>,
    panel: Panel,
    /// The latest it was told that it is.
    now_ns: u64,
}

impl Deref for Login {
    type Target = LoginScreen<Inline<Authority>>;

    fn deref(&self) -> &Self::Target {
        &self.screen
    }
}

impl DerefMut for Login {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.screen
    }
}

impl Login {
    /// Show what the screen owes, answering what that put on the display.
    fn draw(&mut self) -> Present {
        self.panel.took = Present::Nothing;
        self.screen.show(&mut self.panel, self.now_ns);
        self.panel.took
    }

    fn draw_at(&mut self, now_ns: u64) -> Present {
        self.now_ns = now_ns;
        self.draw()
    }

    /// The bytes the display scans.
    fn frame(&self) -> &[u8] {
        &self.panel.frame
    }

    /// Put the screen up on `panel`, which records what comes after.
    fn show_on(&mut self, panel: Panel) {
        self.panel = panel;
        self.screen.take_display(&mut self.panel);
        self.draw();
        self.panel.seen.clear();
    }

    /// Show all of the screen again.
    fn repaint(&mut self) -> Present {
        self.screen.owed = tairix_controls::damage::Repaint::Whole;
        self.draw()
    }

    fn open(&mut self, now_ns: u64, wall: Option<Time64>) -> Present {
        self.screen.open(now_ns, wall);
        self.draw_at(now_ns)
    }

    fn begin_session_fade(&mut self, now_ns: u64) -> Present {
        self.screen.begin_session_fade(now_ns);
        self.draw_at(now_ns)
    }

    fn session_fade_step(&mut self, now_ns: u64) -> Present {
        self.screen.session_fade_step(now_ns);
        self.draw_at(now_ns)
    }

    fn sleep_if_idle(&mut self, now_ns: u64) -> Option<SwitchedOff> {
        self.screen.sleep_if_idle(Some(&mut self.panel), now_ns)
    }

    /// Wake the display for input it slept through, then show what the screen owes.
    fn wake(&mut self, now_ns: u64) -> Result<Present, DriverError> {
        let woke = self.screen.wake(Some(&mut self.panel), now_ns, None)?;
        let present = self.draw_at(now_ns);
        assert!(
            woke || present == Present::Nothing,
            "a sleeping screen drew"
        );
        Ok(present)
    }
}

/// The rest of a park round holding one input, which has been applied: every
/// answer the authority has given adopted, then the frame drawn.
fn round(login: &mut Login, now_ns: u64) -> Drawn {
    let mut verified = false;
    let mut answer = None;
    while let Some(step) = login.collect(now_ns) {
        verified |= step.verified;
        answer = Some(step.answer);
    }
    Drawn {
        present: login.draw_at(now_ns),
        verified,
        answer,
    }
}

/// `event` through `login` and the frame drawn, as a round holding just it.
fn input(login: &mut Login, event: &InputEvent, now_ns: u64) -> Drawn {
    login.on_input(event, now_ns);
    round(login, now_ns)
}

/// A pointer report through `login` and the frame drawn.
fn point(login: &mut Login, report: &PointerInput, now_ns: u64) -> Drawn {
    login.on_pointer(report, now_ns);
    round(login, now_ns)
}

/// A touch gesture through `login` and the frame drawn.
fn gesture(login: &mut Login, gesture: tairix_touch::Gesture, now_ns: u64) -> Drawn {
    login.on_gesture(gesture, now_ns);
    round(login, now_ns)
}

/// `login` brought up to date and the frame drawn.
fn refreshed(login: &mut Login, now_ns: u64, wall: Option<Time64>) -> Drawn {
    login.refresh(now_ns, wall);
    Drawn {
        present: login.draw(),
        verified: false,
        answer: None,
    }
}

/// A screen large enough for the panel and a row of tiles.
fn mode() -> DisplayMode {
    DisplayMode {
        width_px: 1000,
        height_px: 600,
        stride_bytes: 1000 * 4,
        format: DisplayFormat::Bgra8888,
    }
}

/// An authority accepting exactly one account's one secret and refusing
/// everything else with a fixed lockout.
struct Authority {
    account: &'static str,
    secret: &'static str,
    lockout: Duration64,
    reachable: bool,
}

impl Authority {
    const fn accepting(account: &'static str, secret: &'static str) -> Self {
        Self {
            account,
            secret,
            lockout: Duration64::from_secs(20),
            reachable: true,
        }
    }

    const fn unreachable() -> Self {
        Self {
            account: "",
            secret: "",
            lockout: Duration64::ZERO,
            reachable: false,
        }
    }
}

impl SessionTransport for Authority {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        if !self.reachable {
            return Err(Errno::TimedOut);
        }
        let Ok(SessionRequest::Authenticate { username, password }) =
            SessionRequest::decode(request)
        else {
            return Err(Errno::OutOfRange);
        };
        if username == self.account && password.expose() == self.secret {
            SessionVerdict::Accepted.encode(reply)
        } else {
            SessionVerdict::Refused {
                retry_after: self.lockout,
            }
            .encode(reply)
        }
    }
}

fn screen(accounts: Vec<AccountTile>, authority: Authority) -> Login {
    screen_in(accounts, authority, Theme::dark())
}

fn screen_in(accounts: Vec<AccountTile>, authority: Authority, theme: Theme) -> Login {
    let screen = LoginScreen::new(
        Composer::new(mode()).expect("a valid mode"),
        theme,
        Scale::ONE,
        (
            "TAIRiX 0.0.0 (tairix)".to_string(),
            tairix_tz::CivilClock::UTC,
        ),
        accounts,
        Inline::new(authority),
        alloc::boxed::Box::new(tairix_parallel::Serial),
    );
    let mut login = Login {
        screen,
        panel: Panel::switchable(),
        now_ns: 0,
    };
    login.screen.take_display(&mut login.panel);
    login
}

/// The shipped theme with reduced motion: every animation lands at once.
fn still() -> Theme {
    let base = Theme::dark();
    Theme::new(
        base.id(),
        base.name(),
        base.appearance(),
        *base.palette(),
        *base.metrics(),
        *base.fonts(),
        base.cursors().clone(),
        base.motion().with_reduced_motion(true),
        base.density(),
        base.contrast(),
    )
}

/// The park timeout of a screen at rest at `now_ns` whose last input came at
/// zero: the wait for its display's sleep, and nothing nearer.
fn resting(now_ns: u64) -> u64 {
    ENERGY_SAVING_AFTER_NS - now_ns
}

/// A moment past every animation a round can have started.
///
/// A deadline assertion about the screen *at rest* is made here, so that
/// picking an account or being refused — both of which animate — is over
/// rather than still asking for frames.
fn settled_ns() -> u64 {
    let motion = Theme::dark().motion();
    let longest = MotionInteraction::ALL
        .iter()
        .map(|interaction| u64::from(motion.duration(*interaction)))
        .max()
        .unwrap_or(0);
    longest * 1_000_000 + 1
}

fn key(named: NamedKey) -> InputEvent {
    InputEvent::KeyPressed {
        key: Key::Named(named),
        modifiers: Modifiers::default(),
    }
}

fn typed(ch: char) -> InputEvent {
    InputEvent::KeyPressed {
        key: Key::Char(ch),
        modifiers: Modifiers::default(),
    }
}

/// The arrow the login screen draws, at the scale every test runs at.
fn arrow() -> CursorImage {
    pointer_image(Scale::ONE).expect("the built-in arrow renders")
}

/// Where the pointer starts: the middle of the screen.
fn centre() -> (i32, i32) {
    (
        i32::try_from(mode().width_px / 2).expect("a small screen"),
        i32::try_from(mode().height_px / 2).expect("a small screen"),
    )
}

/// The screen rectangle `arrow` covers with its hotspot at `(x, y)`.
fn cursor_rect(image: &CursorImage, x: i32, y: i32) -> Rect {
    let hotspot = image.hotspot();
    Rect::new(x - hotspot.x, y - hotspot.y, image.width(), image.height())
}

/// Relative motion carrying the pointer from `(fx, fy)` to `(tx, ty)`.
fn moved_from(from: (i32, i32), to: (i32, i32)) -> PointerInput {
    PointerInput::MovedBy {
        dx: to.0 - from.0,
        dy: to.1 - from.1,
    }
}

/// How bright the frame's pixel at `(x, y)` is, summed over its three
/// colour channels. The fourth byte is alpha, which is not colour.
fn brightness(frame: &[u8], x: u32, y: u32) -> u32 {
    pixel_at(frame, x, y)
        .iter()
        .take(3)
        .map(|channel| u32::from(*channel))
        .sum()
}

/// The four scan-out bytes of the frame at `(x, y)`.
fn pixel_at(frame: &[u8], x: u32, y: u32) -> &[u8] {
    let stride = usize::try_from(mode().stride_bytes).expect("a small stride");
    let at = usize::try_from(y).expect("a small screen") * stride
        + usize::try_from(x).expect("a small screen") * 4;
    &frame[at..at + 4]
}

/// Every screen position where the frame differs from the kept surface's
/// own pixel — everywhere the composer drew something over it.
///
/// The frame is that surface encoded for scan-out with the cursor sampled
/// on top, so this is exactly the arrow's ink, and empty when no pointer is
/// drawn. Only meaningful straight after a whole-screen composition: a
/// frame composed within a damage rectangle is deliberately older than the
/// surface outside it.
fn drawn_over(login: &Login) -> Vec<(i32, i32)> {
    let order = ChannelOrder::for_format(mode().format).expect("a format the frame encodes");
    let surface = login.painted.as_ref().expect("a surface is kept");
    let frame = login.frame();
    let mut found = Vec::new();
    for y in 0..mode().height_px {
        for x in 0..mode().width_px {
            let Some(pixel) = surface.get(x, y) else {
                continue;
            };
            if pixel_at(frame, x, y) != order.encode(pixel).as_slice() {
                found.push((
                    i32::try_from(x).expect("a small screen"),
                    i32::try_from(y).expect("a small screen"),
                ));
            }
        }
    }
    found
}

/// Whether `present` hands the display every pixel of `rect`.
fn covers(present: Present, rect: Rect) -> bool {
    match present {
        Present::Nothing => false,
        Present::Whole => true,
        Present::Region(list) => {
            let area = |rect: Rect| u64::from(rect.width) * u64::from(rect.height);
            let covered: u64 = list
                .rects()
                .iter()
                .map(|part| area(rect_of(*part).intersection(&rect)))
                .sum();
            covered == area(rect)
        }
    }
}

/// Every screen position where `left` and `right` differ.
fn differing(left: &[u8], right: &[u8]) -> Vec<(i32, i32)> {
    let mut found = Vec::new();
    for y in 0..mode().height_px {
        for x in 0..mode().width_px {
            if pixel_at(left, x, y) != pixel_at(right, x, y) {
                found.push((
                    i32::try_from(x).expect("a small screen"),
                    i32::try_from(y).expect("a small screen"),
                ));
            }
        }
    }
    found
}

/// A colour no render of this screen produces.
const MARK: Pixel = Pixel {
    r: 1,
    g: 2,
    b: 3,
    a: 255,
};

/// A screen with its pointer and its first frame already up.
fn ready() -> Login {
    ready_on(Panel::switchable())
}

/// [`ready`], on `panel`.
fn ready_on(panel: Panel) -> Login {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.set_pointer(arrow());
    login.show_on(panel);
    login
}

/// Stamp [`MARK`] into the kept surface at `at`.
///
/// A render cannot produce that colour, so a surface still carrying the
/// stamp is demonstrably the one that was rendered before it — which is how
/// these tests count renders without the screen counting them for them.
fn stamp(login: &mut Login, at: (i32, i32)) {
    let surface = login.painted.as_mut().expect("a surface is kept");
    surface.set(on_screen(at.0), on_screen(at.1), MARK);
}

/// The kept surface's own pixel at `at`, or `None` when no surface is kept.
fn kept(login: &Login, at: (i32, i32)) -> Option<Pixel> {
    let surface = login.painted.as_ref()?;
    Some(
        surface
            .get(on_screen(at.0), on_screen(at.1))
            .expect("a pixel on the screen"),
    )
}

fn on_screen(value: i32) -> u32 {
    u32::try_from(value).expect("a coordinate on the screen")
}

/// Pick the focused tile, then type `secret` and submit it. Returns the step
/// the submitting event produced.
fn offer(screen: &mut Login, secret: &str, now_ns: u64) -> Drawn {
    input(screen, &key(NamedKey::Enter), now_ns);
    for ch in secret.chars() {
        input(screen, &typed(ch), now_ns);
    }
    input(screen, &key(NamedKey::Enter), now_ns)
}

#[test]
fn the_first_frame_covers_the_whole_screen() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    assert_eq!(login.repaint(), Present::Whole);
    assert!(
        login.frame().iter().any(|byte| *byte != 0),
        "the first frame drew something"
    );
}

#[test]
fn a_verified_secret_finishes_the_screen() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let step = offer(&mut login, SECRET, 0);
    assert!(step.verified);
    assert_eq!(
        step.answer.map(|answer| answer.verdict),
        Some(Verdict::Verified)
    );
}

/// The login screen appears out of the black it was handed the display in,
/// so the chooser is never cut onto a cleared screen.
///
/// The park loop runs it: the refresh steps the veil and the timeout is what
/// asks for the next frame, exactly as it does for every other animation.
#[test]
fn the_opening_frame_is_black_and_the_chooser_appears_out_of_it() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );

    let opening = login.open(0, None);
    assert!(covers(opening, login.screen()), "the whole screen is shown");

    let (x, y) = (mode().width_px / 2, mode().height_px / 2);
    assert_eq!(brightness(login.frame(), x, y), 0, "and every pixel of it");
    assert!(!login.session_fade_finished(), "arriving is not leaving");

    let mut now = 0;
    let mut lightest = 0;
    let mut frames = 0u32;
    while login.park_timeout(now, None) < resting(now) {
        frames += 1;
        assert!(frames <= 1_000, "the fade never stopped asking for frames");
        now += login.park_timeout(now, None);
        refreshed(&mut login, now, None);
        let sample = brightness(login.frame(), x, y);
        assert!(sample >= lightest, "the veil darkened at frame {frames}");
        lightest = sample;
    }

    assert!(frames > 1, "it faded rather than cut, in {frames} frames");
    let arrived = login.frame().to_vec();
    login.repaint();
    assert!(
        differing(&arrived, login.frame()).is_empty(),
        "the screen it arrives at is the screen itself"
    );
}

/// A step of the fade draws the surface it already holds again, dimmer, and never
/// paints it: a paint writes every pixel, so a surviving stamp is a surface that was
/// not painted.
#[test]
fn a_fade_step_draws_the_surface_again_and_never_repaints_it() {
    let mut login = ready();
    stamp(&mut login, centre());
    login.repaint();
    let before = login.frame().to_vec();

    assert_eq!(
        login.begin_session_fade(0),
        Present::Nothing,
        "undimmed yet"
    );
    let Some(due) = login.session_fade_due(0) else {
        panic!("the shipped theme animates the session fade");
    };
    assert_eq!(login.session_fade_step(due), Present::Whole);

    assert_eq!(
        kept(&login, centre()),
        Some(MARK),
        "the painted surface was not painted again"
    );
    assert!(
        !differing(&before, login.frame()).is_empty(),
        "yet the frame on screen darkened"
    );
}

/// A paint repaints the buffer it already holds rather than allocating a
/// screen-sized one per frame.
///
/// An animated frame would otherwise map, zero and unmap a screenful of pixels
/// to draw the same picture one step on. Every paint writes every pixel, so
/// reusing the buffer holds exactly what a fresh one would.
#[test]
fn a_repaint_reuses_the_buffer_it_already_holds() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    let held = login
        .painted
        .as_ref()
        .expect("a surface is kept")
        .pixels()
        .as_ptr();

    stamp(&mut login, centre());
    assert_ne!(input(&mut login, &typed('x'), 0).present, Present::Nothing);

    assert_ne!(
        kept(&login, centre()),
        Some(MARK),
        "the keystroke genuinely painted the buffer again"
    );
    assert_eq!(
        login
            .painted
            .as_ref()
            .expect("a surface is kept")
            .pixels()
            .as_ptr(),
        held,
        "and it is the same buffer, not a fresh screenful"
    );
}

/// A burst of keystrokes only owes the frame: the surface is painted and
/// composed once, when the round draws, however many keys the burst held.
#[test]
fn a_burst_of_keystrokes_is_painted_once_when_the_round_draws() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    stamp(&mut login, centre());
    let before = login.frame().to_vec();
    for ch in "burst".chars() {
        login.on_input(&typed(ch), 0);
    }
    assert_eq!(
        kept(&login, centre()),
        Some(MARK),
        "no keystroke painted on its own"
    );
    assert_eq!(login.frame(), before.as_slice(), "nor composed the frame");
    assert_ne!(login.draw(), Present::Nothing);
    assert_ne!(kept(&login, centre()), Some(MARK), "the draw painted it");
    assert_eq!(login.draw(), Present::Nothing, "and nothing is owed twice");
}

/// A theme with no motion has nothing to arrive out of: the screen opens on
/// the chooser, with no veil to present and no frame owed for one.
#[test]
fn a_reduced_motion_screen_opens_on_the_chooser() {
    let mut login = screen_in(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
        still(),
    );

    let opening = login.open(0, None);
    assert!(covers(opening, login.screen()));
    assert_eq!(
        login.park_timeout(0, None),
        resting(0),
        "nothing but the display's sleep is armed"
    );
    assert!(
        brightness(login.frame(), mode().width_px / 2, 0) > 0,
        "the screen it opens on is the chooser, not the black"
    );

    let mut plain = screen_in(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
        still(),
    );
    plain.refresh(0, None);
    plain.repaint();
    assert!(
        differing(login.frame(), plain.frame()).is_empty(),
        "and it is the same screen as one that never faded"
    );
}

/// A verified secret takes the screen to black before the process leaves,
/// so the desktop coming up out of the same black reads as one movement.
#[test]
fn a_verified_secret_fades_the_screen_to_black() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    assert!(offer(&mut login, SECRET, 0).verified);

    // Typing a secret takes longer than picking the account animates, so the
    // screen the fade covers is a settled one.
    let start = settled_ns();
    refreshed(&mut login, start, None);

    login.begin_session_fade(start);
    assert!(!login.session_fade_finished());

    let (x, y) = (mode().width_px / 2, mode().height_px / 2);
    let mut darkest = 3 * 255u32;
    let mut now = start;
    let mut frames = 0u32;
    while let Some(due) = login.session_fade_due(now) {
        frames += 1;
        assert!(
            frames <= login.session_fade_budget(),
            "the fade asked for more frames than it can need"
        );
        now += due;
        login.session_fade_step(now);
        let sample = brightness(login.frame(), x, y);
        assert!(sample <= darkest, "the veil lightened at frame {frames}");
        darkest = sample;
    }

    assert!(login.session_fade_finished(), "the screen is black");
    assert_eq!(darkest, 0, "and every channel of it is");
    assert!(frames > 1, "it faded rather than cut, in {frames} frames");
}

/// The fade ends on the clock and its own budget alone.
///
/// Nothing about it reads the display's answer, so a present the display
/// refuses cannot keep a successful login from leaving; and a clock that
/// stopped, or a seat that reads ready forever, runs the budget out instead
/// of spinning.
#[test]
fn the_fade_ends_on_the_clock_and_the_budget_alone() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    assert!(offer(&mut login, SECRET, 0).verified);

    // Every frame's present dropped on the floor, as a refusing display
    // would leave it.
    let _ = login.begin_session_fade(0);
    let span = settled_ns();
    let _ = login.session_fade_step(span);
    assert!(
        login.session_fade_finished(),
        "the clock alone took it to black"
    );
    assert_eq!(
        login.session_fade_due(span),
        None,
        "and it asks for no more"
    );

    let mut stuck = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    stuck.repaint();
    let _ = stuck.begin_session_fade(0);
    for _ in 0..stuck.session_fade_budget() {
        let _ = stuck.session_fade_step(0);
    }
    assert!(
        !stuck.session_fade_finished(),
        "a clock that never advances never finishes the fade — the budget is\n         what lets the login leave anyway"
    );
}

/// A display that queues its presents wakes the fade's loop with each latch
/// beside each frame's deadline; the budget still carries the fade to black.
#[test]
fn the_fade_finishes_within_its_budget_when_every_frame_also_latches() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    assert!(offer(&mut login, SECRET, 0).verified);
    let start = settled_ns();
    refreshed(&mut login, start, None);
    let _ = login.begin_session_fade(start);
    let mut now = start;
    let mut wakes = 0u32;
    while let Some(due) = login.session_fade_due(now) {
        // The last present's latch, then this frame's deadline.
        wakes += 2;
        now += due;
        login.session_fade_step(now);
    }
    assert!(login.session_fade_finished());
    assert!(
        wakes <= login.session_fade_budget(),
        "{wakes} wakes outran the budget"
    );
}

/// Once the screen has begun leaving, the decision is made: input is not
/// answered, and nothing it would have changed is drawn.
#[test]
fn input_during_the_fade_is_ignored() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    assert!(offer(&mut login, SECRET, 0).verified);
    let _ = login.begin_session_fade(0);

    for event in [key(NamedKey::Escape), typed('x'), key(NamedKey::Enter)] {
        let step = input(&mut login, &event, 0);
        assert_eq!(
            step.present,
            Present::Nothing,
            "{event:?} painted something"
        );
        assert!(!step.verified);
        assert!(step.answer.is_none(), "{event:?} reached the authority");
    }
}

/// A reduced-motion theme has nothing to fade: the screen is black in one frame,
/// pointer and all, and leaves on it.
#[test]
fn a_reduced_motion_fade_is_black_at_once() {
    let mut login = screen_in(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
        still(),
    );
    login.set_pointer(arrow());
    login.repaint();
    assert!(offer(&mut login, SECRET, 0).verified);
    assert!(!is_black(login.frame()));

    assert_eq!(login.begin_session_fade(0), Present::Whole);
    assert!(is_black(login.frame()));
    assert!(login.session_fade_finished());
    assert_eq!(login.session_fade_due(0), None);
}

/// A verified screen, its pointer drawn and its whole frame composed, at
/// the moment before it begins leaving.
fn about_to_leave() -> (Login, u64) {
    let mut login = ready();
    assert!(offer(&mut login, SECRET, 0).verified);
    // Typing a secret takes longer than picking the account animates, so
    // what the fade covers is a settled screen.
    let start = settled_ns();
    refreshed(&mut login, start, None);
    login.repaint();
    (login, start)
}

/// The pointer fades with the screen it lies on, so no bright arrow is left over the
/// black, and it is gone when the screen is.
#[test]
fn the_pointer_fades_with_the_screen() {
    let (mut login, start) = about_to_leave();
    let ink = drawn_over(&login);
    let &(x, y) = ink
        .iter()
        .max_by_key(|(x, y)| brightness(login.frame(), on_screen(*x), on_screen(*y)))
        .expect("the arrow is on the frame");
    let (x, y) = (on_screen(x), on_screen(y));
    let mut last = brightness(login.frame(), x, y);
    assert!(last > 0, "a bright pixel of the arrow");

    login.begin_session_fade(start);
    let mut now = start;
    while let Some(due) = login.session_fade_due(now) {
        now += due;
        login.session_fade_step(now);
        let shown = brightness(login.frame(), x, y);
        assert!(shown <= last, "the arrow brightened");
        last = shown;
    }
    assert_eq!(last, 0, "and it is gone with the screen");
}

/// The pointer goes on following the hand while the screen leaves.
#[test]
fn a_move_during_the_fade_carries_the_pointer() {
    let (mut login, start) = about_to_leave();
    login.begin_session_fade(start);

    let corner = (30, 30);
    let step = point(&mut login, &moved_from(centre(), corner), start);

    let landed = cursor_rect(&arrow(), corner.0, corner.1);
    assert!(covers(step.present, landed), "{:?}", step.present);
    assert_eq!(login.cursor.at(), Point::new(corner.0, corner.1));
    assert_eq!(
        login.pointer.as_ref().map(PlacedCursor::bounds),
        Some(landed)
    );
}

#[test]
fn a_refusal_puts_its_lockout_on_the_screen_and_keeps_asking() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let step = offer(&mut login, "wrong", 0);
    assert!(!step.verified);
    assert_eq!(
        step.answer.map(|answer| answer.verdict),
        Some(Verdict::Refused)
    );
    assert_eq!(
        step.answer.map(|answer| answer.retry_after),
        Some(Duration64::from_secs(20))
    );
    assert!(
        login.notice().contains("20"),
        "the notice presents the lockout, got {:?}",
        login.notice()
    );
}

/// The answer to an offer the user stepped back from is not theirs to read any more, but
/// its lockout is: it is on the screen at once where that account was picked again.
#[test]
fn a_late_refusals_lockout_is_shown_to_the_account_picked_again() {
    let mut login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("bo", SECRET),
    );
    login.repaint();
    for event in [
        key(NamedKey::Enter),
        typed('x'),
        key(NamedKey::Enter),
        key(NamedKey::Escape),
        key(NamedKey::Enter),
    ] {
        login.on_input(&event, 0);
    }
    assert_eq!(login.surface.selected_account(), Some("ann"));
    login.draw();
    assert!(!login.notice().contains("20"), "{:?}", login.notice());

    assert_ne!(round(&mut login, 0).present, Present::Nothing);
    assert!(login.notice().contains("20"), "{:?}", login.notice());
    let shown = login.frame().to_vec();
    login.repaint();
    assert!(differing(&shown, login.frame()).is_empty());
}

#[test]
fn a_lockout_counts_down_on_the_screen_and_clears() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    offer(&mut login, "wrong", 0);

    let after_ten = 10 * NANOS_PER_SEC_U64;
    let step = refreshed(&mut login, after_ten, None);
    assert_ne!(step.present, Present::Nothing, "the countdown repainted");
    assert!(login.notice().contains("10"));

    let expired = 21 * NANOS_PER_SEC_U64;
    refreshed(&mut login, expired, None);
    assert!(
        !login.notice().contains("10"),
        "the lockout cleared, got {:?}",
        login.notice()
    );
}

#[test]
fn an_unreachable_authority_keeps_the_surface_alive() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::unreachable(),
    );
    login.repaint();
    let step = offer(&mut login, SECRET, 0);
    assert!(!step.verified, "no answer is never a pass");
    assert_eq!(
        step.answer.map(|answer| answer.verdict),
        Some(Verdict::Unreachable)
    );
    assert_eq!(
        step.answer.map(|answer| answer.retry_after),
        Some(Duration64::ZERO),
        "an unanswerable attempt is not a lockout"
    );
    assert_eq!(
        login.park_timeout(settled_ns(), None),
        0,
        "the refusal's shake still owes the frame that ends it"
    );
    refreshed(&mut login, settled_ns(), None);
    assert_eq!(
        login.park_timeout(settled_ns(), None),
        resting(settled_ns()),
        "nothing is counting down, so only the display's sleep is armed"
    );

    let again = offer(&mut login, SECRET, 0);
    assert!(!again.verified, "the surface is still asking");
}

#[test]
fn no_accounts_still_reaches_the_authority_by_name() {
    let mut login = screen(Vec::new(), Authority::accepting("ann", SECRET));
    login.repaint();

    // The lone tile leads to a typed login name, then to the secret.
    input(&mut login, &key(NamedKey::Enter), 0);
    for ch in "ann".chars() {
        input(&mut login, &typed(ch), 0);
    }
    input(&mut login, &key(NamedKey::Enter), 0);
    for ch in SECRET.chars() {
        input(&mut login, &typed(ch), 0);
    }
    let step = input(&mut login, &key(NamedKey::Enter), 0);
    assert!(step.verified);
}

#[test]
fn an_idle_screen_arms_only_its_sleep_and_a_clocked_one_wakes_at_the_minute() {
    let login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    assert_eq!(login.park_timeout(0, None), ENERGY_SAVING_AFTER_NS);

    // Twenty seconds past a minute boundary, so forty seconds to the next;
    // a reading a quarter of a second further on waits that much less, and
    // one on the boundary a whole minute, never nothing.
    let twenty_past = Time64::from_secs(1_700_000_060);
    assert_eq!(login.park_timeout(0, Some(twenty_past)), 40_000_000_000);
    let later = Time64::new(1_700_000_060, 250_000_000).expect("a canonical instant");
    assert_eq!(login.park_timeout(0, Some(later)), 39_750_000_000);
    let on_the_minute = Time64::from_secs(1_700_000_040);
    assert_eq!(login.park_timeout(0, Some(on_the_minute)), 60_000_000_000);
}

#[test]
fn a_running_lockout_is_the_nearer_deadline() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    offer(&mut login, "wrong", 0);
    let twenty_past = Time64::from_secs(1_700_000_060);
    assert_eq!(
        login.park_timeout(0, Some(twenty_past)),
        RefreshRate::ASSUMED.frame_ns(),
        "the refusal's shake is the nearest thing owing a frame"
    );
    assert_eq!(
        login.park_timeout(settled_ns(), Some(twenty_past)),
        0,
        "a shake whose span ran out still owes the frame that ends it"
    );
    refreshed(&mut login, settled_ns(), Some(twenty_past));
    // The lockout began with the refusal at 0; its shown second next turns
    // over once what is left of it is a whole second count.
    let left = Duration64::from_secs(20).saturating_total_nanos() - settled_ns();
    let turnover = match left % NANOS_PER_SEC_U64 {
        0 => NANOS_PER_SEC_U64,
        part => part,
    };
    assert_eq!(
        login.park_timeout(settled_ns(), Some(twenty_past)),
        turnover,
        "once it has settled, the lockout ticks before the minute turns"
    );
}

#[test]
fn a_keystroke_presents_only_what_it_changed() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    input(&mut login, &key(NamedKey::Enter), 0);

    let step = input(&mut login, &typed('x'), 0);
    let region = presented(step);
    assert!(region.width < mode().width_px);
    assert!(region.height < mode().height_px);
}

#[test]
fn a_wake_with_nothing_to_do_presents_nothing() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let noon = Time64::from_secs(1_700_000_060);
    assert_ne!(
        refreshed(&mut login, 0, Some(noon)).present,
        Present::Nothing
    );
    assert_eq!(
        refreshed(&mut login, 0, Some(noon)).present,
        Present::Nothing,
        "the same minute a second time changes nothing"
    );
}

#[test]
fn the_ribbon_is_drawn_behind_the_column() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let plain = login.frame().to_vec();

    assert!(login.raise_ribbon(0));
    assert_eq!(login.repaint(), Present::Whole);
    assert_ne!(login.frame(), plain.as_slice());
    let lit = (0..mode().height_px)
        .flat_map(|y| (0..mode().width_px).map(move |x| (x, y)))
        .filter(|(x, y)| brightness(login.frame(), *x, *y) > 0)
        .count();
    assert!(lit > 0, "the ribbon's light reaches the frame");
}

#[test]
fn the_pointer_is_drawn_over_the_surface_and_only_where_it_sits() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let bare = login.frame().to_vec();

    let image = arrow();
    let sits = cursor_rect(&image, centre().0, centre().1);
    login.set_pointer(image);
    assert_eq!(login.repaint(), Present::Whole);

    let changed = differing(&bare, login.frame());
    assert!(
        !changed.is_empty(),
        "a whole-screen repaint draws the pointer"
    );
    for (x, y) in changed {
        assert!(
            sits.contains(Point::new(x, y)),
            "({x}, {y}) changed outside the cursor at {sits:?}"
        );
    }
}

/// The rectangle every part `step` presented lies in, or a failure naming
/// what came instead.
fn presented(step: Drawn) -> Rect {
    let Present::Region(list) = step.present else {
        panic!("a sub-screen change is a region present, got {step:?}");
    };
    list.rects()
        .iter()
        .map(|part| rect_of(*part))
        .fold(Rect::EMPTY, |bounds, part| bounds.union(&part))
}

#[test]
fn a_move_presents_the_old_and_new_cursor_rectangles_and_nothing_larger() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    let image = arrow();
    login.set_pointer(image.clone());
    login.repaint();

    // Onto the backdrop first, so the only thing the next move changes is
    // the pointer itself.
    let corner = (30, 30);
    point(&mut login, &moved_from(centre(), corner), 0);

    let along = (70, 30);
    let step = point(&mut login, &moved_from(corner, along), 0);
    let expected = cursor_rect(&image, corner.0, corner.1)
        .union(&cursor_rect(&image, along.0, along.1))
        .intersection(&login.screen());
    assert_eq!(presented(step), expected);

    // And into the corner, where the union runs off the screen: what is
    // presented is the part that is on it.
    let step = point(&mut login, &moved_from(along, (0, 0)), 0);
    let clipped = cursor_rect(&image, along.0, along.1)
        .union(&cursor_rect(&image, 0, 0))
        .intersection(&login.screen());
    assert_eq!(presented(step), clipped);
    assert_eq!(
        login.screen().union(&clipped),
        login.screen(),
        "the clipped union reaches past the screen"
    );
}

#[test]
fn a_move_that_changes_no_control_state_renders_the_surface_once_in_total() {
    let mut login = ready();
    // Away from the centred panel, so nothing the sweep passes over is a
    // tile whose focus would honestly change.
    let start = (30, 30);
    point(&mut login, &moved_from(centre(), start), 0);
    stamp(&mut login, start);

    // The stream a hand resting on the mouse produces.
    let mut from = start;
    for step in 1..=50 {
        let to = (start.0 + step, start.1);
        assert_ne!(
            point(&mut login, &moved_from(from, to), 0).present,
            Present::Nothing
        );
        from = to;
    }

    assert_eq!(
        kept(&login, start),
        Some(MARK),
        "the surface was rendered again for a move that changed nothing"
    );
}

#[test]
fn the_frame_after_a_move_is_what_a_full_repaint_would_have_drawn() {
    let spot = (240, 180);
    let mut moved = ready();
    point(&mut moved, &moved_from(centre(), spot), 0);

    let mut fresh = ready();
    point(&mut fresh, &moved_from(centre(), spot), 0);
    assert_eq!(fresh.repaint(), Present::Whole);

    let differences = differing(moved.frame(), fresh.frame());
    assert!(
        differences.is_empty(),
        "{} pixels differ from a full repaint, first at {:?}",
        differences.len(),
        differences.first()
    );
}

/// What a drain does with a burst: apply every record, and show what they came to
/// once — where the pointer was and where it is, and all it crossed between.
#[test]
fn a_run_of_moves_is_shown_once_and_covers_every_one_of_them() {
    let mut login = ready();
    let image = arrow();
    let start = (100, 100);
    point(&mut login, &moved_from(centre(), start), 0);

    let mut from = start;
    for step in 1..=8 {
        let to = (start.0 + step * 3, start.1);
        login.on_pointer(&moved_from(from, to), 0);
        from = to;
    }

    let expected = cursor_rect(&image, start.0, start.1)
        .union(&cursor_rect(&image, from.0, from.1))
        .intersection(&login.screen());
    let shown = login.draw();
    let Present::Region(list) = shown else {
        panic!("a run across the backdrop is one sub-screen region, got {shown:?}");
    };
    let [region] = list.rects() else {
        panic!("the overlapping steps merge into one rectangle, got {list:?}");
    };
    assert_eq!(rect_of(*region), expected);
    assert_eq!(login.draw(), Present::Nothing, "and nothing is owed twice");
}

#[test]
fn a_move_onto_the_field_presents_the_field_and_the_pointer_together() {
    let mut login = ready();
    let image = arrow();
    input(&mut login, &key(NamedKey::Enter), 0);

    let away = (5, 5);
    point(&mut login, &moved_from(centre(), away), 0);
    let field = login
        .surface
        .field_rect(login.screen(), login.scale, &login.theme);
    let onto = (field.origin.x + 2, field.origin.y + 2);

    let step = point(&mut login, &moved_from(away, onto), 0);
    let expected = cursor_rect(&image, away.0, away.1)
        .union(&cursor_rect(&image, onto.0, onto.1))
        .union(&field)
        .intersection(&login.screen());
    assert_eq!(presented(step), expected);
}

#[test]
fn a_keystroke_and_a_clock_tick_each_rebuild_the_surface() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    stamp(&mut login, centre());
    assert_ne!(input(&mut login, &typed('x'), 0).present, Present::Nothing);
    assert_ne!(kept(&login, centre()), Some(MARK), "a keystroke");

    let mut login = ready();
    stamp(&mut login, centre());
    let noon = Time64::from_secs(1_700_000_060);
    assert_ne!(
        refreshed(&mut login, 0, Some(noon)).present,
        Present::Nothing
    );
    assert_ne!(kept(&login, centre()), Some(MARK), "a clock tick");
}

#[test]
fn a_verdict_and_the_countdown_it_starts_each_rebuild_the_surface() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    for ch in "wrong".chars() {
        input(&mut login, &typed(ch), 0);
    }

    stamp(&mut login, centre());
    let verdict = input(&mut login, &key(NamedKey::Enter), 0);
    assert_eq!(
        verdict.answer.map(|answer| answer.verdict),
        Some(Verdict::Refused)
    );
    assert_ne!(verdict.present, Present::Nothing);
    assert_ne!(kept(&login, centre()), Some(MARK), "a verdict");

    stamp(&mut login, centre());
    let counted = refreshed(&mut login, 10 * NANOS_PER_SEC_U64, None);
    assert_ne!(counted.present, Present::Nothing);
    assert_ne!(
        kept(&login, centre()),
        Some(MARK),
        "a lockout counting down"
    );
}

#[test]
fn a_raised_ribbon_owes_a_fresh_paint() {
    let mut login = ready();
    stamp(&mut login, centre());

    assert!(login.raise_ribbon(0));
    assert!(
        login.paint_owed,
        "the ribbon is behind the surface, so the paint is owed again"
    );
    assert_eq!(login.repaint(), Present::Whole);
    assert_ne!(kept(&login, centre()), Some(MARK));
}

/// Installed pointer artwork is sampled over the kept surface rather than
/// painted into it, so it appears on the next frame without the screen being
/// rendered again — and the pixels behind it are still there to be restored
/// when it moves off them.
#[test]
fn an_installed_pointer_draws_over_the_kept_surface_without_rebuilding_it() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let bare = login.frame().to_vec();
    stamp(&mut login, centre());

    let image = arrow();
    login.set_pointer(image.clone());
    assert_eq!(
        kept(&login, centre()),
        Some(MARK),
        "the pointer is not part of the surface"
    );

    assert_eq!(login.repaint(), Present::Whole);
    let sits = cursor_rect(&image, centre().0, centre().1);
    let changed = differing(&bare, login.frame());
    assert!(!changed.is_empty(), "the new pointer is on the frame");
    for (x, y) in changed {
        assert!(
            sits.contains(Point::new(x, y)) || (x, y) == centre(),
            "({x}, {y}) changed outside the cursor at {sits:?}"
        );
    }
}

#[test]
fn a_moved_pointer_leaves_nothing_painted_behind_it() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let bare = login.frame().to_vec();

    let image = arrow();
    login.set_pointer(image.clone());
    login.repaint();
    let corner = (30, 30);
    point(&mut login, &moved_from(centre(), corner), 0);

    let sits = cursor_rect(&image, corner.0, corner.1);
    let changed = differing(&bare, login.frame());
    assert!(!changed.is_empty(), "the pointer is drawn where it landed");
    for (x, y) in changed {
        assert!(
            sits.contains(Point::new(x, y)),
            "({x}, {y}) still differs after the pointer left it"
        );
    }
}

#[test]
fn motion_that_moves_nothing_presents_nothing() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.set_pointer(arrow());
    login.repaint();
    point(&mut login, &moved_from(centre(), (30, 30)), 0);

    let step = point(&mut login, &PointerInput::MovedBy { dx: 0, dy: 0 }, 0);
    assert_eq!(step.present, Present::Nothing);

    // Nor does motion the screen edge swallows.
    let step = point(&mut login, &PointerInput::MovedBy { dx: -1000, dy: 0 }, 0);
    assert_ne!(
        step.present,
        Present::Nothing,
        "the pointer reached the edge"
    );
    let step = point(&mut login, &PointerInput::MovedBy { dx: -1000, dy: 0 }, 0);
    assert_eq!(step.present, Present::Nothing, "and stayed there");
}

#[test]
fn a_pointer_that_would_not_rasterise_leaves_a_working_screen_with_none_drawn() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    let bare = login.frame().to_vec();

    // No `set_pointer`: the screen still tracks and hit-tests, draws no
    // cursor, and asks for no paint it does not owe.
    let step = point(&mut login, &moved_from(centre(), (30, 30)), 0);
    assert_eq!(step.present, Present::Nothing);
    assert_eq!(login.frame(), bare.as_slice(), "nothing was drawn for it");
    assert_eq!(login.repaint(), Present::Whole);
    assert_eq!(login.frame(), bare.as_slice());

    assert!(
        offer(&mut login, SECRET, 0).verified,
        "and it still logs in"
    );
}

/// A button report expands to a move *and* a transition, and the two are
/// merged into one frame. On the backdrop neither changes a pixel, so the
/// merge must not invent damage of its own.
#[test]
fn a_button_where_nothing_answers_it_presents_nothing() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.set_pointer(arrow());
    login.repaint();
    point(&mut login, &moved_from(centre(), (30, 30)), 0);
    let bare = login.frame().to_vec();

    for report in [
        PointerInput::Pressed(PointerButtonCode::Primary),
        PointerInput::Released(PointerButtonCode::Primary),
        PointerInput::Scrolled { dx: 0, dy: 3 },
    ] {
        let step = point(&mut login, &report, 0);
        assert_eq!(step.present, Present::Nothing, "{report:?} changed nothing");
        assert!(!step.verified);
    }
    assert_eq!(login.frame(), bare.as_slice());
}

/// A touchscreen points and clicks as the mouse does: a finger puts the
/// pointer where it lands, its press waits on a deadline the park honours, and
/// a scroll or a pinch finds nothing on the authentication surface to act on.
#[test]
fn a_touch_points_and_clicks_as_the_mouse_does() {
    use tairix_abi::touch::{Contact, TouchButtons, TouchExtent, TouchFrame, TouchSurface};
    use tairix_input::PointerButton;
    use tairix_touch::{Gesture, SurfacePoint, TouchPress};

    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.set_pointer(arrow());
    login.repaint();
    let mut frame = TouchFrame::new(
        0,
        TouchSurface::Screen,
        TouchButtons::NONE,
        TouchExtent::default(),
    );
    frame
        .push(Contact::finger(1, 0, 0))
        .expect("room for a contact");
    let mut gestures = Vec::new();
    login.feed_touch(&frame.stamped(1, 0), &mut gestures);
    assert_eq!(
        gestures,
        [(Gesture::MovedTo(SurfacePoint { x: 0, y: 0 }), 0)],
        "timed by the frame's arrival"
    );
    let step = gesture(&mut login, gestures[0].0, 0);
    assert_ne!(
        step.present,
        Present::Nothing,
        "the pointer moved to the corner"
    );

    let hold_ns = 100_000_000;
    assert!(
        login.park_timeout(0, None) <= hold_ns,
        "the press's wait is parked on"
    );
    gestures.clear();
    login.expire_touch(hold_ns * 3, &mut gestures);
    let press = Gesture::Pressed(TouchPress::Fingers(PointerButton::Primary));
    assert_eq!(
        gestures,
        [(press, hold_ns)],
        "timed when its wait ended, however late the wake"
    );
    let pressed = gesture(&mut login, press, hold_ns);
    assert_eq!(
        pressed.present,
        Present::Nothing,
        "the backdrop answers no press"
    );
    assert!(!pressed.verified);
    for nothing in [
        Gesture::Scrolled { dx: 0, dy: 120 },
        Gesture::Pinch(tairix_touch::Pinch {
            phase: tairix_abi::touch::PinchPhase::Begin,
            scale: tairix_abi::touch::PINCH_SCALE_ONE,
            at: None,
        }),
    ] {
        assert_eq!(
            gesture(&mut login, nothing, hold_ns).present,
            Present::Nothing
        );
    }
}

#[test]
fn the_account_the_authority_was_asked_about_is_the_one_picked() {
    let mut login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("bo", SECRET),
    );
    login.repaint();
    input(&mut login, &key(NamedKey::Tab), 0);
    input(&mut login, &key(NamedKey::Enter), 0);
    for ch in SECRET.chars() {
        input(&mut login, &typed(ch), 0);
    }
    let step = input(&mut login, &key(NamedKey::Enter), 0);
    assert!(step.verified);
}

/// An idle screen with nothing animating waits for its display's sleep and
/// for nothing else.
#[test]
fn an_idle_screen_waits_only_for_its_sleep() {
    let login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("ann", SECRET),
    );
    assert_eq!(login.park_timeout(0, None), ENERGY_SAVING_AFTER_NS);
    // After a first paint, still idle.
    let mut login = login;
    login.repaint();
    assert_eq!(login.park_timeout(0, None), ENERGY_SAVING_AFTER_NS);
}

/// A focus change arms a short timeout; successive refreshes present
/// shrinking-or-equal damage covering the tiles; once settled the timeout
/// returns to idle.
#[test]
fn a_focus_change_arms_motion_and_settles_cleanly() {
    let mut login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("ann", SECRET),
    );
    login.repaint();
    assert_eq!(login.park_timeout(0, None), resting(0));

    let step = input(&mut login, &key(NamedKey::Tab), 0);
    assert_ne!(step.present, Present::Nothing, "focus move presents");

    let millis = Theme::dark()
        .motion()
        .duration(tairix_theme::MotionInteraction::SelectionChange);
    let span_ns = u64::from(millis) * 1_000_000;
    assert!(millis > 0);

    let timeout = login.park_timeout(0, None);
    assert!(
        timeout <= span_ns,
        "motion arms a short timeout, got {timeout}"
    );

    let mut now = 0u64;
    let step_ns = (span_ns / 8).max(1);
    let mut saw_present = false;
    loop {
        now = now.saturating_add(step_ns);
        let step = refreshed(&mut login, now, None);
        match step.present {
            Present::Nothing => {}
            Present::Region(_) | Present::Whole => saw_present = true,
        }
        if login.park_timeout(now, None) == resting(now) {
            break;
        }
        assert!(now <= span_ns.saturating_mul(2), "fade did not settle");
    }
    assert!(saw_present, "at least one refresh presented fade damage");
    assert_eq!(login.park_timeout(now, None), resting(now));

    // A refresh that finds nothing to do still presents nothing.
    let quiet = refreshed(&mut login, now.saturating_add(1), None);
    assert_eq!(quiet.present, Present::Nothing);
}

/// When a screen whose last input came at zero is owed its sleep.
const SLEPT: u64 = ENERGY_SAVING_AFTER_NS;

/// What a display was shown or asked, in order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Seen {
    /// A frame was shown, and whether every pixel of it was black.
    Shown {
        black: bool,
    },
    Power(DisplayPower),
}

/// Whether a panel is still latching a present, so that it takes no other.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Latching {
    No,
    /// And it says so before it is asked.
    Told,
    /// And it says so only in answer.
    Untold,
    /// Nothing says: its device does not answer, which comes out only once a
    /// frame has been drawn for it.
    Silent,
}

/// A display that shows one frame of its own, records what it was shown and
/// asked, and refuses as told.
struct Panel {
    mode: DisplayMode,
    /// Its frame, drawn into in place.
    frame: Vec<u8>,
    /// The strength it is showing that frame at.
    opacity: u8,
    /// Whether it has shown one yet.
    lit: bool,
    can_switch: bool,
    refuse: Option<DriverError>,
    latching: Latching,
    /// What its layer engine answers a present with, where it has one.
    engine: Option<Result<(), DriverError>>,
    seen: Vec<Seen>,
    /// What was drawn since it was last asked.
    took: Present,
    /// The frames its device was given and did not take.
    asked: u32,
}

impl Panel {
    fn showing(mode: DisplayMode) -> Self {
        Self {
            mode,
            frame: vec![0; scanout_len(&mode).expect("a valid mode")],
            opacity: u8::MAX,
            lit: false,
            can_switch: true,
            refuse: None,
            latching: Latching::No,
            engine: None,
            seen: Vec::new(),
            took: Present::Nothing,
            asked: 0,
        }
    }

    fn switchable() -> Self {
        Self::showing(mode())
    }

    fn fixed() -> Self {
        Self {
            can_switch: false,
            ..Self::switchable()
        }
    }

    /// One that shows a frame at any strength itself.
    fn dimming() -> Self {
        Self {
            engine: Some(Ok(())),
            ..Self::switchable()
        }
    }

    fn switches(&self) -> Vec<DisplayPower> {
        self.seen
            .iter()
            .filter_map(|seen| match seen {
                Seen::Power(power) => Some(*power),
                Seen::Shown { .. } => None,
            })
            .collect()
    }

    /// What its glass shows of `(x, y)`: the frame at the strength it is shown at.
    fn shows(&self, x: u32, y: u32) -> u32 {
        brightness(&self.frame, x, y) * u32::from(self.opacity) / 255
    }

    fn draw(&mut self, damage: &Region, draw: &mut DrawInPlace<'_>) -> Result<(), DriverError> {
        let stride = self.mode.stride_bytes;
        if self.latching == Latching::Silent {
            // In a frame it does not come to show.
            return draw(&mut self.frame.clone(), stride, damage);
        }
        draw(&mut self.frame, stride, damage)?;
        let screen = Rect::new(0, 0, self.mode.width_px, self.mode.height_px);
        self.took = Present::of(damage, screen);
        Ok(())
    }

    /// Whether a frame is drawn for it at all.
    fn takes(&mut self) -> Result<(), DriverError> {
        if matches!(self.latching, Latching::Told | Latching::Untold) {
            self.asked += 1;
            return Err(DriverError::Busy);
        }
        Ok(())
    }

    fn show(&mut self, opacity: u8) -> Result<(), DriverError> {
        if self.latching == Latching::Silent {
            self.asked += 1;
            return Err(DriverError::DeviceOffline);
        }
        self.lit = true;
        self.opacity = opacity;
        let black = opacity == 0 || is_black(&self.frame);
        self.seen.push(Seen::Shown { black });
        Ok(())
    }
}

/// Whether every pixel of `frame` is black.
fn is_black(frame: &[u8]) -> bool {
    frame
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[..3] == [0, 0, 0])
}

impl Presenter for Panel {
    fn mode(&self) -> DisplayMode {
        self.mode
    }

    fn ready(&self) -> bool {
        self.latching != Latching::Told
    }

    fn present(&mut self, _frame: &[u8], _damage: &[DamageRect]) -> Result<(), DriverError> {
        unreachable!("the screen draws into the display's own frame")
    }

    fn present_drawn(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        self.takes()?;
        if damage.is_empty() {
            return Ok(());
        }
        self.draw(damage, draw)?;
        self.show(u8::MAX)
    }

    fn set_power(&mut self, power: DisplayPower) -> Result<(), DriverError> {
        if !self.can_switch {
            return Err(DriverError::Unsupported);
        }
        if let Some(refusal) = self.refuse {
            return Err(refusal);
        }
        self.seen.push(Seen::Power(power));
        Ok(())
    }

    fn layers(&mut self) -> Option<&mut dyn LayerPresenter> {
        if self.engine.is_some() {
            Some(self)
        } else {
            None
        }
    }
}

impl LayerPresenter for Panel {
    fn caps(&self) -> AccelCaps {
        AccelCaps {
            max_layers: 1,
            max_width_px: self.mode.width_px,
            max_height_px: self.mode.height_px,
            per_layer_opacity: true,
            hw_scaling: false,
            band_free_blend: true,
        }
    }

    fn alloc(&mut self, _width_px: u32, _height_px: u32) -> Result<BufferId, DriverError> {
        Err(DriverError::NoSpace)
    }

    fn free(&mut self, _id: BufferId) -> Result<(), DriverError> {
        Err(DriverError::NotFound)
    }

    fn holds(&self, _id: BufferId) -> bool {
        false
    }

    fn reads(&self, _id: BufferId) -> bool {
        false
    }

    fn pixels(&mut self, _id: BufferId) -> Option<(&mut [u8], u32)> {
        None
    }

    fn settle(&mut self, _id: BufferId, _drawn: &[Rect]) -> Result<(), DriverError> {
        Err(DriverError::NotFound)
    }

    fn present_layers(
        &mut self,
        base: Option<Base<'_, '_>>,
        layers: &[AccelLayer],
    ) -> Result<(), DriverError> {
        self.takes()?;
        assert!(layers.is_empty(), "the screen is one frame");
        let base = base.expect("the screen's own frame");
        let BaseFrame::Drawn { damage, draw } = base.frame else {
            panic!("the screen draws into the display's own frame");
        };
        // A frame with nothing new is the one on screen, named again.
        if !damage.is_empty() || !self.lit {
            self.draw(damage, draw)?;
        }
        self.engine.unwrap_or(Err(DriverError::Unsupported))?;
        self.show(base.opacity)
    }
}

/// A screen standing over the ribbon with its chrome told and its first frame
/// composed, and no pointer drawn over either.
fn ribboned() -> Login {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    assert!(login.raise_ribbon(0), "the heap gives a ribbon");
    login.refresh(0, None);
    login.show_on(Panel::switchable());
    login
}

/// The output moving rebuilds only what the screen's size shapes: the frame
/// is the new mode's and is painted whole, the ribbon stands over it, and
/// the screen asking for a password is the same one.
#[test]
fn a_screen_moved_onto_another_mode_is_rebuilt_in_place() {
    let mut login = ribboned();
    let notice = login.notice().to_string();
    let larger = DisplayMode {
        width_px: 1600,
        height_px: 900,
        stride_bytes: 1600 * 4,
        format: DisplayFormat::Bgra8888,
    };
    login.adopt_mode(Composer::new(larger).expect("a valid mode"), 0);
    login.panel = Panel::showing(larger);
    login.screen.take_display(&mut login.panel);

    assert_eq!(login.draw(), Present::Whole);
    assert_eq!(login.mode(), &larger);
    assert_eq!(login.screen(), Rect::new(0, 0, 1600, 900));
    assert_eq!(login.frame().len(), 1600 * 900 * 4);
    assert_eq!(login.notice(), notice);
}

/// A new configuration lights the display, whether or not its mode is another, so a
/// screen that had put it to sleep is awake again and sleeps again once idle — rather
/// than leaving the chooser lit and still behind a display it takes to be asleep.
#[test]
fn a_sleeping_screen_given_another_display_goes_back_to_sleep() {
    for moved in [false, true] {
        let mut login = ready();
        assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Off));
        if moved {
            login.adopt_mode(Composer::new(mode()).expect("a valid mode"), SLEPT);
        }
        login.panel = Panel::switchable();
        login.screen.take_display(&mut login.panel);
        assert!(!login.is_asleep(), "the new display is lit");
        assert_eq!(
            login.sleep_if_idle(SLEPT),
            Some(SwitchedOff::Off),
            "and it is switched off again, its input still a full wait old"
        );
        assert_eq!(
            login.panel.seen,
            [Seen::Shown { black: true }, Seen::Power(DisplayPower::Off)]
        );
    }
}

#[test]
fn a_screen_left_alone_puts_its_display_to_sleep_after_thirty_minutes() {
    let mut login = ready();
    assert_eq!(login.sleep_if_idle(SLEPT - 1), None, "not yet");
    assert!(!login.is_asleep());
    assert!(login.panel.seen.is_empty());

    assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Off));
    assert!(login.is_asleep());
    assert_eq!(
        login.panel.seen,
        [Seen::Shown { black: true }, Seen::Power(DisplayPower::Off)],
        "the screen goes black, then the display off, so it wakes on black"
    );
    assert_eq!(
        login.park_timeout(SLEPT, None),
        NO_TIMEOUT_NS,
        "and arms nothing"
    );
    let noon = Time64::from_secs(1_700_000_060);
    assert_eq!(
        refreshed(&mut login, SLEPT + 60 * SEC, Some(noon)).present,
        Present::Nothing,
        "a sleeping screen presents nothing, not even the minute turning"
    );
    assert_eq!(login.sleep_if_idle(u64::MAX), None, "asleep already");
}

/// A display still latching the last frame as the screen goes to sleep is
/// owed the black, which the next present delivers, rather than left
/// showing the chooser.
#[test]
fn a_sleep_a_latching_display_missed_owes_it_the_black() {
    for panel in [
        Panel::fixed(),
        Panel {
            can_switch: false,
            ..Panel::dimming()
        },
    ] {
        let mut login = ready_on(panel);
        login.panel.latching = Latching::Told;
        assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Blanked));
        login.draw();
        assert!(login.panel.seen.is_empty(), "nothing was taken");

        login.panel.latching = Latching::No;
        login.draw();
        assert_eq!(login.panel.seen, [Seen::Shown { black: true }]);
        login.draw();
        assert_eq!(login.panel.seen.len(), 1, "the black is owed once");
    }
}

/// Any input puts the sleep off by the whole wait again.
#[test]
fn input_puts_the_sleep_off_by_the_whole_wait() {
    let mut login = ready();
    point(
        &mut login,
        &PointerInput::Scrolled { dx: 0, dy: 1 },
        10 * SEC,
    );
    assert_eq!(login.sleep_if_idle(SLEPT), None);
    assert_eq!(login.park_timeout(SLEPT, None), 10 * SEC);
    assert_eq!(
        login.sleep_if_idle(SLEPT + 10 * SEC),
        Some(SwitchedOff::Off)
    );
}

/// The wait starts from the moment the screen comes up, not from the clock's
/// zero.
#[test]
fn the_wait_for_sleep_starts_when_the_screen_opens() {
    let mut login = screen_in(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
        still(),
    );
    let opened = 100 * SEC;
    assert!(covers(login.open(opened, None), login.screen()));
    assert_eq!(login.park_timeout(opened, None), ENERGY_SAVING_AFTER_NS);
    assert_eq!(login.sleep_if_idle(SLEPT), None);
}

/// The gesture that wakes the screen reaches nothing behind it: the display is
/// switched back on, and the screen arrives out of black as it first did.
#[test]
fn input_while_asleep_reaches_nothing_and_wakes_the_display() {
    let mut login = ready();
    let _ = login.sleep_if_idle(SLEPT);
    let woke = SLEPT + 10 * SEC;

    assert_eq!(input(&mut login, &key(NamedKey::Enter), woke), Drawn::QUIET);
    let opened = login.wake(woke).expect("the display wakes");
    assert!(covers(opened, login.screen()));
    assert!(!login.is_asleep());
    assert_eq!(
        login.panel.switches(),
        [DisplayPower::Off, DisplayPower::On]
    );
    assert_eq!(
        login.surface.selected_account(),
        None,
        "the waking key picked no account"
    );
    let (x, y) = (mode().width_px / 4, mode().height_px / 4);
    assert_eq!(
        brightness(login.frame(), x, y),
        0,
        "it arrives out of black"
    );
    assert_eq!(
        login.wake(woke),
        Ok(Present::Nothing),
        "a wake with no input owed presents nothing"
    );
    assert!(login.park_timeout(woke, None) < ENERGY_SAVING_AFTER_NS);
}

/// A secret half typed when the screen went to sleep does not outlive it:
/// the screen wakes on the chooser, and what was typed is gone.
#[test]
fn a_secret_half_typed_when_the_screen_sleeps_is_erased() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    for ch in "open-".chars() {
        input(&mut login, &typed(ch), 0);
    }
    let _ = login.sleep_if_idle(SLEPT);
    let woke = SLEPT + SEC;
    input(&mut login, &key(NamedKey::Enter), woke);
    let _ = login.wake(woke);

    assert_eq!(
        login.surface.selected_account(),
        None,
        "back on the chooser"
    );
    for ch in "sesame".chars() {
        input(&mut login, &typed(ch), woke);
    }
    let step = input(&mut login, &key(NamedKey::Enter), woke);
    assert!(
        !step.verified && step.answer.is_none(),
        "the rest of the secret did not complete what was typed before"
    );
    assert_eq!(login.surface.selected_account(), Some("ann"));
}

/// A display with no power control is kept black instead, and wakes without
/// anything to switch back on.
#[test]
fn a_display_that_cannot_switch_off_sleeps_black() {
    let mut login = ribboned();
    login.panel = Panel::fixed();
    assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Blanked));
    assert!(login.is_asleep());
    assert_eq!(login.panel.seen, [Seen::Shown { black: true }]);
    assert!(
        login
            .frame()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[..3] == [0, 0, 0]),
        "the whole frame is black"
    );
    assert_eq!(login.park_timeout(SLEPT, None), NO_TIMEOUT_NS);
    assert_eq!(
        refreshed(
            &mut login,
            SLEPT + SceneClock::frame_on(RefreshRate::ASSUMED),
            None
        )
        .present,
        Present::Nothing,
        "nor does the ribbon move behind the black"
    );

    let woke = SLEPT + SEC;
    point(&mut login, &PointerInput::MovedBy { dx: 3, dy: 0 }, woke);
    let opened = login.wake(woke).expect("a black screen wakes");
    assert!(covers(opened, login.screen()));
    assert!(
        login.panel.switches().is_empty(),
        "nothing to switch back on"
    );
}

/// A refusal to switch off is named, and the screen is kept black in its
/// place.
#[test]
fn a_refused_switch_is_named_and_the_screen_kept_black() {
    let mut login = ready();
    login.panel.refuse = Some(DriverError::DeviceFault);
    assert_eq!(
        login.sleep_if_idle(SLEPT),
        Some(SwitchedOff::Refused(DriverError::DeviceFault))
    );
    assert!(login.is_asleep());
    assert_eq!(login.panel.seen, [Seen::Shown { black: true }]);
}

/// A display that will not light again keeps the screen asleep, and it is the
/// next input — not the next wake of the loop — that asks again.
#[test]
fn a_display_that_will_not_wake_stays_asleep_and_the_next_input_asks_again() {
    let mut login = ready();
    let _ = login.sleep_if_idle(SLEPT);
    login.panel.refuse = Some(DriverError::DeviceFault);
    let woke = SLEPT + SEC;
    input(&mut login, &key(NamedKey::Enter), woke);
    assert_eq!(login.wake(woke), Err(DriverError::DeviceFault));
    assert!(login.is_asleep());
    assert_eq!(login.wake(woke), Ok(Present::Nothing));
    assert_eq!(login.park_timeout(woke, None), NO_TIMEOUT_NS);

    login.panel.refuse = None;
    input(&mut login, &key(NamedKey::Enter), woke + SEC);
    assert!(login
        .wake(woke + SEC)
        .is_ok_and(|opened| opened != Present::Nothing));
    assert!(!login.is_asleep());
}

/// The pointer comes back where the hand put it while the screen slept.
#[test]
fn the_pointer_follows_the_hand_while_the_screen_sleeps() {
    let mut login = ready();
    let _ = login.sleep_if_idle(SLEPT);
    let step = point(&mut login, &moved_from(centre(), (30, 30)), SLEPT + SEC);
    assert_eq!(step.present, Present::Nothing);
    assert_eq!(login.cursor.at(), Point::new(30, 30));
}

/// A frame of the ribbon re-composes what the ribbon moved and paints nothing
/// of the column: the stamp in the kept surface survives it.
#[test]
fn a_ribbon_frame_recomposes_what_it_moved_and_paints_nothing() {
    let mut login = ribboned();
    let before = login.frame().to_vec();
    stamp(&mut login, (0, 0));
    let step = refreshed(&mut login, SceneClock::frame_on(RefreshRate::ASSUMED), None);
    assert_ne!(step.present, Present::Nothing, "the ribbon moved");
    assert_ne!(step.present, Present::Whole, "and only where it moved");
    assert_eq!(login.draw(), Present::Nothing, "and it is shown once");
    assert_eq!(
        kept(&login, (0, 0)),
        Some(MARK),
        "the column was not painted"
    );
    for (x, y) in differing(&before, login.frame()) {
        assert!(
            covers(step.present, Rect::new(x, y, 1, 1)),
            "({x}, {y}) changed outside the present"
        );
    }
}

/// However many frames of the ribbon have gone out, the frame on screen is the
/// one a whole composition of the screen as it stands would draw.
#[test]
fn a_ribbon_frame_leaves_no_stale_pixel() {
    let mut login = ribboned();
    for frame in 1..=6 {
        refreshed(
            &mut login,
            frame * SceneClock::frame_on(RefreshRate::ASSUMED),
            None,
        );
    }
    let composed = login.frame().to_vec();
    login.repaint();
    assert!(differing(&composed, login.frame()).is_empty());
}

/// Nothing of the ribbon's light reaches the column: wherever the surface
/// leaves the column bare, the frame shows the ribbon's dark sky.
#[test]
fn the_ribbon_keeps_the_column_dark() {
    let mut login = ribboned();
    for frame in 1..=6 {
        refreshed(
            &mut login,
            frame * 30 * SceneClock::frame_on(RefreshRate::ASSUMED),
            None,
        );
    }
    let column = login.surface.column_rect(login.screen(), Scale::ONE);
    let painted = login.painted.as_ref().expect("a surface is kept");
    let bare = (0..mode().height_px)
        .flat_map(|y| (0..mode().width_px).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let at = Point::new(
                i32::try_from(*x).expect("a small screen"),
                i32::try_from(*y).expect("a small screen"),
            );
            column.contains(at) && painted.get(*x, *y).is_some_and(|pixel| pixel.a == 0)
        });
    let mut checked = 0;
    for (x, y) in bare {
        checked += 1;
        assert_eq!(brightness(login.frame(), x, y), 0, "light at ({x}, {y})");
    }
    assert!(checked > 0, "the column has bare ground to check");
}

#[test]
fn the_ribbon_asks_for_its_frames_and_holds_still_under_reduced_motion() {
    let login = ribboned();
    assert_eq!(
        login.park_timeout(0, None),
        SceneClock::frame_on(RefreshRate::ASSUMED)
    );

    let mut calm = screen_in(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
        still(),
    );
    assert!(calm.raise_ribbon(0));
    refreshed(&mut calm, 0, None);
    calm.repaint();
    assert_eq!(
        calm.park_timeout(0, None),
        resting(0),
        "a still ribbon arms no frame"
    );
    assert_eq!(
        refreshed(
            &mut calm,
            10 * SceneClock::frame_on(RefreshRate::ASSUMED),
            None
        )
        .present,
        Present::Nothing
    );
}

/// The authority meters each login name on its own, so a lockout one account
/// earned neither shows on another's prompt nor stops that one's secret from
/// reaching the authority.
#[test]
fn a_lockout_on_one_account_does_not_hold_back_another() {
    let mut login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("bo", SECRET),
    );
    login.repaint();
    let refused = offer(&mut login, "wrong", 0);
    assert_eq!(
        refused.answer.map(|answer| answer.retry_after),
        Some(Duration64::from_secs(20))
    );

    input(&mut login, &key(NamedKey::Escape), SEC);
    input(&mut login, &key(NamedKey::Tab), SEC);
    input(&mut login, &key(NamedKey::Enter), SEC);
    assert_eq!(login.surface.selected_account(), Some("bo"));
    refreshed(&mut login, 2 * SEC, None);
    assert!(
        !login.notice().contains("try again"),
        "ann's lockout is on bo's prompt: {:?}",
        login.notice()
    );
    for ch in SECRET.chars() {
        input(&mut login, &typed(ch), 2 * SEC);
    }
    assert!(input(&mut login, &key(NamedKey::Enter), 2 * SEC).verified);
}

/// Going back to the account that was locked out finds its lockout still
/// counting.
#[test]
fn a_lockout_is_still_counting_when_its_account_is_picked_again() {
    let mut login = screen(
        vec![
            AccountTile::new("Ann Example", "ann"),
            AccountTile::new("Bo Example", "bo"),
        ],
        Authority::accepting("bo", SECRET),
    );
    login.repaint();
    offer(&mut login, "wrong", 0);
    input(&mut login, &key(NamedKey::Escape), SEC);
    refreshed(&mut login, 2 * SEC, None);
    assert!(!login.notice().contains("try again"), "not on the chooser");
    input(&mut login, &key(NamedKey::Enter), 3 * SEC);
    assert_eq!(login.surface.selected_account(), Some("ann"));
    refreshed(&mut login, 4 * SEC, None);
    assert!(
        login.notice().contains("16"),
        "ann's lockout counts on: {:?}",
        login.notice()
    );
}

/// Every step of a fade on `login` from `start`, handed what each put on the display.
fn fade_through(login: &mut Login, start: u64, mut step: impl FnMut(&Login, Present)) {
    let mut now = start;
    while let Some(due) = login.session_fade_due(now) {
        now += due;
        let present = login.session_fade_step(now);
        step(login, present);
    }
}

/// A display that dims a frame itself is shown the whole fade out without a pixel being
/// drawn: only the strength it shows the frame at moves.
#[test]
fn a_display_that_dims_fades_out_without_a_pixel_drawn() {
    let mut login = ready_on(Panel::dimming());
    assert!(offer(&mut login, SECRET, 0).verified);
    let start = settled_ns();
    refreshed(&mut login, start, None);
    let standing = login.frame().to_vec();
    login.panel.seen.clear();

    login.begin_session_fade(start);
    let mut last = u8::MAX;
    let mut steps = 0;
    fade_through(&mut login, start, |login, present| {
        assert_eq!(present, Present::Nothing, "a step drew something");
        assert!(login.panel.opacity <= last, "it brightened");
        last = login.panel.opacity;
        steps += 1;
    });

    assert!(steps > 1, "it faded rather than cut, in {steps} steps");
    assert_eq!(login.panel.opacity, 0, "and it ends black");
    assert_eq!(login.frame(), standing, "over the same picture throughout");
}

/// It arrives the same way: drawn whole once, at no strength at all, and then only
/// brightened.
#[test]
fn a_display_that_dims_is_drawn_the_screen_once_as_it_arrives() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    login.panel = Panel::dimming();
    login.screen.take_display(&mut login.panel);
    assert_eq!(login.open(0, None), Present::Whole);
    assert_eq!(login.panel.opacity, 0, "out of black");
    assert!(!is_black(login.frame()), "with the screen already drawn");

    let mut now = 0;
    let mut last = 0;
    while login.park_timeout(now, None) < resting(now) {
        now += login.park_timeout(now, None);
        let step = refreshed(&mut login, now, None);
        assert_eq!(step.present, Present::Nothing, "a step drew something");
        assert!(login.panel.opacity >= last, "it darkened");
        last = login.panel.opacity;
    }
    assert_eq!(login.panel.opacity, u8::MAX);
}

/// What does change during a fade is drawn, and nothing beside it: the ribbon behind a
/// screen that is still arriving.
#[test]
fn a_ribbon_frame_during_a_fade_draws_only_what_the_ribbon_moved() {
    let mut login = ribboned();
    login.panel = Panel::dimming();
    login.screen.take_display(&mut login.panel);
    login.open(0, None);
    let mut frames = 0;
    for frame in 1..=10 {
        let now = frame * SceneClock::frame_on(RefreshRate::ASSUMED);
        let before = login.frame().to_vec();
        let shown = login.panel.opacity;
        let step = refreshed(&mut login, now, None);
        assert_ne!(step.present, Present::Whole, "frame {frame}");
        assert!(login.panel.opacity > shown, "the fade went on");
        for (x, y) in differing(&before, login.frame()) {
            assert!(
                covers(step.present, Rect::new(x, y, 1, 1)),
                "({x}, {y}) changed outside the present"
            );
        }
        frames += u32::from(step.present != Present::Nothing);
    }
    assert!(frames > 1, "the ribbon moved through the fade");
}

/// Whether the display dims or the frame is drawn dimmed, the glass shows the same
/// screen at every step.
#[test]
fn a_fade_looks_the_same_on_a_display_that_dims_and_one_that_does_not() {
    let mut dimming = ready_on(Panel::dimming());
    let mut drawn = ready();
    for login in [&mut dimming, &mut drawn] {
        assert!(offer(login, SECRET, 0).verified);
        refreshed(login, settled_ns(), None);
        login.begin_session_fade(settled_ns());
    }
    let (frame_ns, mut compared) = (RefreshRate::ASSUMED.frame_ns() * 7, 0);
    for step in 1..=9 {
        let now = settled_ns() + step * frame_ns;
        dimming.session_fade_step(now);
        drawn.session_fade_step(now);
        assert!(dimming.panel.opacity < u8::MAX);
        assert_eq!(drawn.panel.opacity, u8::MAX, "dimmed as it was drawn");
        for y in (0..mode().height_px).step_by(3) {
            for x in (0..mode().width_px).step_by(3) {
                let (ours, theirs) = (dimming.panel.shows(x, y), drawn.panel.shows(x, y));
                assert!(
                    ours.abs_diff(theirs) <= 3,
                    "({x}, {y}) at step {step}: {ours} and {theirs}"
                );
                compared += u32::from(ours > 0);
            }
        }
    }
    assert!(compared > 1000, "there was something to compare");
}

/// A display that says it dims and then refuses to is drawn the fade instead, at once
/// and for good, rather than left as it was.
#[test]
fn a_display_that_refuses_to_dim_is_drawn_the_fade() {
    for refusal in [
        DriverError::Unsupported,
        DriverError::OutOfRange,
        DriverError::LengthOutOfRange,
    ] {
        let mut login = ready_on(Panel::dimming());
        assert!(offer(&mut login, SECRET, 0).verified);
        let start = settled_ns();
        refreshed(&mut login, start, None);
        login.panel.engine = Some(Err(refusal));
        login.panel.seen.clear();

        login.begin_session_fade(start);
        let mut steps = 0;
        fade_through(&mut login, start, |login, present| {
            assert_eq!(present, Present::Whole, "{refusal:?}");
            assert_eq!(login.panel.opacity, u8::MAX, "{refusal:?}");
            steps += 1;
        });
        assert!(steps > 1);
        assert!(is_black(login.frame()), "{refusal:?}: it ends black");
        assert_eq!(login.panel.seen.len(), steps, "{refusal:?}: a frame a step");
    }
}

/// A display that stops dimming part-way through a fade holds the screen undimmed, so
/// all of it is drawn again at the strength it is shown at, and not only what changed.
#[test]
fn a_refusal_to_dim_part_way_through_a_fade_redraws_all_of_it() {
    let mut login = ready_on(Panel::dimming());
    login.set_pointer(arrow());
    login.repaint();
    let start = settled_ns();
    login.begin_session_fade(start);
    let part_way = start + 10 * RefreshRate::ASSUMED.frame_ns();
    login.session_fade_step(part_way);
    let strength = login.panel.opacity;
    assert!((1..u8::MAX).contains(&strength), "{strength}");

    login.panel.engine = Some(Err(DriverError::Unsupported));
    let moved = PointerInput::MovedBy { dx: 30, dy: 0 };
    assert_eq!(point(&mut login, &moved, part_way).present, Present::Whole);
    assert_eq!(login.panel.opacity, u8::MAX, "dimmed as it was drawn");
    let drawn = login.frame().to_vec();
    login.repaint();
    assert!(differing(&drawn, login.frame()).is_empty());
}

/// A refusal that says nothing about dimming leaves the way the fade is shown alone: a
/// lost seat is the next drain's to notice.
#[test]
fn a_lost_seat_does_not_change_how_the_fade_is_shown() {
    let mut login = ready_on(Panel::dimming());
    login.panel.engine = Some(Err(DriverError::SeatRevoked));
    let start = settled_ns();
    login.begin_session_fade(start);
    login.session_fade_step(start + settled_ns());
    assert_eq!(login.display, super::Display::Dimming);
    assert!(login.panel.seen.is_empty());
}

/// Going to sleep on a display that dims draws nothing at all: the same picture is
/// shown at no strength, and the screen arrives out of that black when it wakes.
#[test]
fn a_display_that_dims_sleeps_and_wakes_through_black() {
    let mut login = ready_on(Panel::dimming());
    let standing = login.frame().to_vec();
    assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Off));
    assert_eq!(login.panel.opacity, 0);
    assert_eq!(login.frame(), standing, "nothing was drawn");
    assert_eq!(
        login.panel.seen,
        [Seen::Shown { black: true }, Seen::Power(DisplayPower::Off)]
    );

    let woke = SLEPT + SEC;
    input(&mut login, &key(NamedKey::Enter), woke);
    assert_eq!(login.wake(woke), Ok(Present::Whole));
    assert_eq!(login.panel.opacity, 0, "it arrives out of black");
    refreshed(&mut login, woke + settled_ns(), None);
    assert_eq!(login.panel.opacity, u8::MAX);
}

/// A display still reading the last frame takes nothing, whether it says so before it is
/// asked or in answer, nor does one whose device is silent, and everything that changed
/// meanwhile is on the next frame it takes: pointer, ribbon and what was typed.
#[test]
fn what_changed_while_the_display_was_busy_is_shown_when_it_is_ready() {
    for latching in [Latching::Told, Latching::Untold, Latching::Silent] {
        let mut login = ribboned();
        login.set_pointer(arrow());
        login.repaint();
        input(&mut login, &key(NamedKey::Enter), 0);
        let before = login.frame().to_vec();

        login.panel.latching = latching;
        for step in 1..=5 {
            let now = step * SceneClock::frame_on(RefreshRate::ASSUMED);
            login.on_pointer(&PointerInput::MovedBy { dx: -40, dy: -20 }, now);
            login.on_input(&typed('x'), now);
            assert_eq!(refreshed(&mut login, now, None).present, Present::Nothing);
        }
        assert_eq!(login.frame(), before, "nothing was drawn under the display");

        login.panel.latching = Latching::No;
        assert_ne!(login.draw_at(2 * SEC), Present::Nothing);
        let shown = login.frame().to_vec();
        login.repaint();
        assert!(
            differing(&shown, login.frame()).is_empty(),
            "something that changed was left out"
        );
    }
}

/// A frame the display's device did not answer, or that it was too far behind to take, is
/// asked for again, awake or asleep, though nothing else would wake the screen: a frame
/// later at first, and less and less often while nothing comes, whatever moves or is typed
/// meanwhile. Regression: it was forgotten, and what it alone had to show never came up;
/// then a ribbon had one drawn and asked for at its own pace.
#[test]
fn a_frame_the_display_did_not_answer_is_asked_for_again() {
    let frame = RefreshRate::ASSUMED.frame_ns();
    for (panel, moves) in [(Panel::fixed(), false), (Panel::dimming(), true)] {
        let mut login = ready_on(Panel {
            can_switch: false,
            ..panel
        });
        assert!(!moves || login.raise_ribbon(0));
        for latching in [Latching::Silent, Latching::Untold] {
            login.panel.latching = latching;
            login.panel.asked = 0;
            let (mut now, mut wait) = (login.now_ns, frame);
            assert_eq!(login.repaint(), Present::Nothing);
            for asked in 1..=8 {
                assert_eq!(login.panel.asked, asked);
                assert_eq!(login.park_timeout(now, None), wait);
                input(&mut login, &typed('x'), now + wait / 2);
                login.refresh(now + wait - 1, None);
                login.draw_at(now + wait - 1);
                assert_eq!(login.panel.asked, asked, "not before its time");
                now += wait;
                assert_eq!(login.draw_at(now), Present::Nothing);
                wait = (2 * wait).min(SEC);
            }
            assert_eq!(wait, SEC, "once a second at the least");
            login.panel.latching = Latching::No;
            assert_eq!(login.draw_at(now + wait), Present::Whole, "it is owed yet");
            assert!(moves || login.park_timeout(now + wait, None) > SEC);
        }

        let slept = login.now_ns + SLEPT;
        login.panel.latching = Latching::Silent;
        assert_eq!(login.sleep_if_idle(slept), Some(SwitchedOff::Blanked));
        assert_eq!(
            login.park_timeout(slept, None),
            frame,
            "as soon as the first time"
        );
        login.panel.latching = Latching::No;
        login.panel.seen.clear();
        login.draw_at(slept + frame);
        assert_eq!(login.panel.seen, [Seen::Shown { black: true }]);
        assert_eq!(login.park_timeout(slept + frame, None), NO_TIMEOUT_NS);
    }
}

/// A strength the display would not show, the screen back at the one it shows, is asked
/// for no longer, so nothing due is left to wake for at once and for ever.
#[test]
fn nothing_is_asked_for_again_once_the_display_shows_the_screen() {
    let mut login = ready();
    login.panel.latching = Latching::Silent;
    let Login { screen, panel, .. } = &mut login;
    screen.show_at(200, panel, 0);
    assert!(login.park_timeout(0, None) < SEC);
    assert_eq!(login.draw_at(SEC), Present::Nothing);
    assert_eq!(login.park_timeout(SEC, None), resting(SEC));
}

/// Regression: the input that owed a dark screen its wake was spent on asking a display
/// whose device did not answer, and nothing asked it again until more came.
#[test]
fn a_display_that_does_not_answer_its_wake_is_asked_for_it_again() {
    for late in [DriverError::DeviceOffline, DriverError::Busy] {
        let mut login = ready();
        assert_eq!(login.sleep_if_idle(SLEPT), Some(SwitchedOff::Off));
        login.panel.refuse = Some(late);
        let mut now = SLEPT + SEC;
        input(&mut login, &key(NamedKey::Enter), now);
        for _ in 0..3 {
            assert_eq!(login.wake(now), Err(late));
            assert_eq!(login.draw_at(now), Present::Nothing, "it shows the black");
            let wait = login.park_timeout(now, None);
            assert!(wait <= SEC);
            assert_eq!(login.wake(now + wait - 1), Ok(Present::Nothing));
            assert!(login.is_asleep());
            now += wait;
        }
        login.panel.refuse = None;
        assert!(login
            .wake(now)
            .is_ok_and(|opened| opened != Present::Nothing));
        assert!(!login.is_asleep());
    }
}

/// Regression: with no monitor a lockout never ran out, and every password typed after one
/// refusal was refused unasked.
#[test]
fn a_lockout_runs_out_with_no_display_to_show_it() {
    let mut login = screen(
        vec![AccountTile::new("Ann Example", "ann")],
        Authority::accepting("ann", SECRET),
    );
    let refused = offer(&mut login, "wrong", 0);
    assert!(refused.answer.is_some(), "asked about");
    login.lose_display();
    let mut now = 0;
    while login.park_timeout(now, None) <= SEC {
        assert_eq!(offer(&mut login, "typed while it stands", now).answer, None);
        now += login.park_timeout(now, None);
        login.refresh(now, None);
    }
    assert_eq!(now, 20 * SEC, "as long as it was given");
    let heard = offer(&mut login, SECRET, now);
    assert!(heard.verified, "the next is asked about");
}

/// With no display nobody would see what the screen draws, so it draws nothing and wakes for
/// nothing but to let go what was typed, and then not even for that. Regression: it painted
/// its ribbon on, and half an hour after the last input, its sleep being a display's to take,
/// spun a core for ever.
#[test]
fn a_screen_whose_display_is_gone_paces_nothing_and_goes_to_rest() {
    let mut login = ribboned();
    let noon = Time64::from_secs(1_700_000_060);
    input(&mut login, &key(NamedKey::Enter), 0);
    input(&mut login, &typed('x'), 0);
    login.panel.latching = Latching::Silent;
    login.repaint();
    login.lose_display();

    assert_eq!(login.park_timeout(0, Some(noon)), SLEPT);
    let owed = |login: &Login| login.owed.is_clean();
    login.owed = tairix_controls::damage::Repaint::clean();
    login.refresh(5 * SEC, Some(noon));
    assert!(owed(&login), "nothing moves for nobody");

    assert!(login.surface.selected_account().is_some());
    assert_eq!(
        login.screen.sleep_if_idle(None, SLEPT),
        Some(SwitchedOff::Blanked)
    );
    assert!(login.is_asleep());
    assert!(
        login.surface.selected_account().is_none(),
        "what was typed went with the prompt it was typed at"
    );
    assert_eq!(login.park_timeout(SLEPT, Some(noon)), NO_TIMEOUT_NS);

    let woke = SLEPT + SEC;
    login.on_input(&key(NamedKey::Enter), woke);
    assert_eq!(login.screen.wake(None, woke, None), Ok(true));
    assert!(!login.is_asleep(), "what is typed next is heard");

    login.panel.latching = Latching::No;
    login.screen.take_display(&mut login.panel);
    login.refresh(woke, None);
    assert_eq!(login.draw(), Present::Whole);
    assert!(login.park_timeout(woke, None) < SLEPT, "and it moves again");
}

/// Nothing is painted for a display that says it would not take it: the round it is
/// ready paints everything that changed since, once.
#[test]
fn nothing_is_painted_for_a_display_that_says_it_is_busy() {
    let mut login = ready();
    input(&mut login, &key(NamedKey::Enter), 0);
    login.panel.latching = Latching::Told;
    stamp(&mut login, centre());
    for ch in "burst".chars() {
        assert_eq!(input(&mut login, &typed(ch), 0).present, Present::Nothing);
    }
    assert_eq!(kept(&login, centre()), Some(MARK), "it was painted in vain");
    login.panel.latching = Latching::No;
    assert_ne!(login.draw(), Present::Nothing);
    assert_ne!(kept(&login, centre()), Some(MARK));
}
