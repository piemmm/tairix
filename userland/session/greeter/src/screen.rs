//! The login screen: the surface, the ribbon of light behind it, the frame
//! they go into, the lockout it presents, the authority behind it, and the
//! sleep its display is put into when nobody is there.
//!
//! Everything about *what the screen does* lives here, so the whole flow —
//! a keystroke reaching a verdict, a refusal becoming a countdown, a screen
//! left alone going dark and waking again — is exercised on the host. What
//! the `Run` binary adds is only where the events and the pixels come from.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::{DisplayMode, RefreshRate};
use tairix_abi::input::{PointerButtonCode, PointerInput};
use tairix_abi::time::Time64;
use tairix_abi::touch::TouchFrame;
use tairix_abi::window_ipc::PointerAction;
use tairix_abi::{DriverError, NO_TIMEOUT_NS};
use tairix_controls::damage;
use tairix_cursor::{CursorImage, PlacedCursor};
use tairix_display::{Base, BaseFrame, DisplaySleep, Presenter, Retry, SwitchedOff};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_greeter::{AccountTile, Asking, AuthSurface, Backdrop, Courier, EventContext, Outcome};
use tairix_input::{InputEvent, PointerButton};
use tairix_parallel::JobRunner;
use tairix_raster::Surface;
use tairix_ribbon::SKY;
use tairix_theme::{MotionInteraction, Theme};
use tairix_touch::{Gesture, Recogniser, SurfacePoint, TouchPress, TouchSettings};
use tairix_tz::CivilClock;
use tairix_window::pointer_input_events;

use crate::chrome::Teller;
use crate::cursor::Cursor;
use crate::frame::{Composer, Layers};
use crate::scene::Scene;
use crate::verify::{Answer, Checked};
use crate::wait::{frame_budget, park_timeout, Idle};
use tairix_greeter::Cooldown;

/// What adopting one of the authority's answers did, beyond what it owes the
/// frame ([`show`](LoginScreen::show)).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Step {
    /// Whether it verified the secret the screen was waiting on. The screen
    /// is finished: the authority has the session, and gives it the screen as
    /// this process exits.
    pub verified: bool,
    /// The answer itself, for the embedder to audit.
    pub answer: Answer,
}

/// The wakes one frame of the session fade can bring: its deadline, its
/// present's latch, and input.
const WAKES_PER_FADE_FRAME: u32 = 3;

/// The graphical login screen.
///
/// It draws and types; it never decides, and it never waits. Every question
/// about a secret goes out over `session-v1` through its [`Courier`] and comes
/// back, on a later round, as one of three answers, and only a verified one
/// finishes the screen. A refusal, an unreachable authority, an empty account
/// list, and a lockout running out are all "still asking" — none of them
/// exits, so a transient fault cannot spend the authority's restart budget.
pub struct LoginScreen<C: Courier<Answer = Checked>> {
    surface: AuthSurface,
    /// The accounts the screen offers, which it comes back to rest on.
    accounts: Vec<AccountTile>,
    composer: Composer,
    cooldown: Cooldown,
    verifier: Asking<C>,
    theme: Theme,
    scale: Scale,
    teller: Teller,
    /// The ribbon of light behind the column, once one has been raised.
    scene: Option<Scene>,
    cursor: Cursor,
    /// The pointer artwork, once one has been installed. A screen whose
    /// cursor would not rasterise keeps hit-testing and typing with nothing
    /// drawn, which is a missing pointer rather than a broken login.
    pointer: Option<PlacedCursor>,
    /// The surface as last rendered, with no cursor drawn into it and nothing
    /// of the ribbon beneath it.
    ///
    /// Everything the render reads — the account tiles, the field, the
    /// chrome, the lockout, the backdrop — changes only through the surface
    /// reporting it or a ribbon being raised, and both have it painted again. A pointer
    /// sliding across an unchanged screen, or the ribbon moving behind it,
    /// therefore re-composes pixels that already exist instead of building a
    /// whole screen for every report the seat delivers or every frame the
    /// ribbon draws.
    ///
    /// The buffer itself is kept across frames and repainted in place: every
    /// pixel is written on each paint, so an animated frame reuses it rather
    /// than mapping, zeroing and unmapping a screenful to draw the picture one
    /// step on.
    painted: Option<Surface>,
    /// Whether [`painted`](Self::painted) must be painted again before it is next
    /// drawn from. Set by everything the paint reads changing, cleared by the
    /// paint.
    paint_owed: bool,
    /// What of the screen changed since it was last [shown](Self::show), so a
    /// burst of events costs one paint and one compose rather than one of each
    /// per event.
    owed: damage::Repaint,
    /// What one frame draws, kept for its buffer.
    area: Region,
    /// When the screen last saw input, which is when its display is put to
    /// sleep from.
    idle: Idle,
    sleep: DisplaySleep,
    /// Whether input reached the screen while its display slept.
    wake_owed: bool,
    /// What the seat's touch frames mean. No user is signed in to have chosen
    /// otherwise, so a touch means what it means by default.
    touch: Recogniser,
    /// The rate the display scans at, which every animation is paced by.
    refresh: RefreshRate,
    /// What the ribbon is painted across.
    runner: Box<dyn JobRunner>,
    display: Display,
    /// The strength the screen was last shown at.
    shown_at: u8,
    /// When the display is asked again for what its device was late with.
    retry: Retry,
}

/// What the screen is shown on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Display {
    /// None: nobody would see what is drawn.
    Absent,
    /// A display drawn each step of a fade.
    Plain,
    /// One that dims a frame itself, so a fade moves no pixel.
    Dimming,
}

/// One pointing action, from a mouse report or a touch gesture.
#[derive(Copy, Clone, Debug)]
enum Pointing {
    By(i32, i32),
    To(SurfacePoint),
    Pressed(PointerButtonCode),
    Released(PointerButtonCode),
    Nothing,
}

impl<C: Courier<Answer = Checked>> LoginScreen<C> {
    /// A screen offering `accounts`, drawn by `composer` with its ribbon and
    /// its frames spread across `runner`, naming the machine by `identity`,
    /// asking its authority through `courier`.
    ///
    /// An empty list is not an error: the chooser always carries its
    /// typed-name tile, so a machine whose account directory could not be
    /// read is still one a user can log into.
    pub fn new(
        mut composer: Composer,
        theme: Theme,
        scale: Scale,
        (identity, civil): (String, CivilClock<'static>),
        accounts: Vec<AccountTile>,
        courier: C,
        runner: Box<dyn JobRunner>,
    ) -> Self {
        composer.spread_over(&*runner);
        let cursor = Cursor::centred(composer.mode());
        let mut touch = Recogniser::new(TouchSettings::DEFAULT);
        let mode = composer.mode();
        touch.set_screen(mode.width_px, mode.height_px, scale.dpi());
        Self {
            surface: AuthSurface::with_accounts(accounts.clone()),
            accounts,
            composer,
            cooldown: Cooldown::default(),
            verifier: Asking::new(courier),
            theme,
            scale,
            teller: Teller::new(identity, civil),
            scene: None,
            cursor,
            pointer: None,
            painted: None,
            paint_owed: true,
            owed: damage::Repaint::Whole,
            area: Region::new(),
            idle: Idle::new(0),
            sleep: DisplaySleep::new(),
            wake_owed: false,
            touch,
            refresh: RefreshRate::ASSUMED,
            runner,
            display: Display::Absent,
            shown_at: u8::MAX,
            retry: Retry::new(),
        }
    }

    /// Take `display` as the one the screen is shown on, owing it all of it.
    ///
    /// A new configuration lights the display, so the screen counts as awake
    /// again and goes back to sleep once the input it has seen is a full wait
    /// old.
    pub fn take_display(&mut self, display: &mut dyn Presenter) {
        let dims = display
            .layers()
            .is_some_and(|engine| engine.caps().per_layer_opacity);
        self.display = if dims {
            Display::Dimming
        } else {
            Display::Plain
        };
        self.sleep = DisplaySleep::new();
        self.wake_owed = false;
        self.owed = damage::Repaint::Whole;
    }

    /// The display the screen was shown on is gone: until it has
    /// [another](Self::take_display) it draws nothing and paces nothing, and keeps
    /// only what it was told.
    pub fn lose_display(&mut self) {
        self.display = Display::Absent;
        self.retry.clear();
    }

    /// How much of the painted screen reaches the display: less than all of it
    /// while it fades, and none of it while it sleeps.
    fn strength(&self) -> u8 {
        if self.sleep.is_awake() {
            self.surface.reveal()
        } else {
            0
        }
    }

    /// Whether the display already shows the screen as it stands, at
    /// `strength`.
    fn is_shown(&self, strength: u8) -> bool {
        let still = |scene: &Scene| scene.damage().is_empty();
        self.owed.is_clean() && self.scene.as_ref().is_none_or(still) && strength == self.shown_at
    }

    /// Show `display` everything that changed since it was last shown, once
    /// however many events, lockout ticks and animation steps changed it,
    /// drawn straight into the frame it scans next.
    ///
    /// What a display still reading its last frame cannot take yet stays owed
    /// until that latches, what its device did not answer in time until it does,
    /// nothing drawn for it before it is next asked, and so does all of a screen
    /// the heap gives no surface to paint: the frame on screen then stays as it
    /// is.
    pub fn show(&mut self, display: &mut dyn Presenter, now_ns: u64) {
        self.show_at(self.strength(), display, now_ns);
    }

    /// [`show`](Self::show) the screen at `strength`.
    fn show_at(&mut self, strength: u8, display: &mut dyn Presenter, now_ns: u64) {
        if self.is_shown(strength) {
            if !self.wake_owed {
                self.retry.clear();
            }
            return;
        }
        if self.retry.waits(now_ns) || !display.ready() {
            return;
        }
        if self.paint_owed {
            self.paint();
        }
        let display_dims = self.display == Display::Dimming;
        let redrawn = strength != self.shown_at && !display_dims;
        let Self {
            composer,
            pointer,
            painted,
            scene,
            owed,
            area,
            runner,
            ..
        } = self;
        let Some(surface) = painted.as_ref() else {
            return;
        };
        area.clear();
        match owed {
            damage::Repaint::Parts(parts) if !redrawn => {
                area.add_region(parts);
                if let Some(scene) = scene {
                    area.add_region(scene.damage());
                }
            }
            _ => area.add(composer.screen()),
        }
        let layers = Layers {
            cursor: pointer.as_ref(),
            surface,
            ground: scene.as_ref().map(Scene::layer),
            reveal: if display_dims { u8::MAX } else { strength },
        };
        let mut draw = |frame: &mut [u8], stride: u32, area: &Region| {
            composer.compose((frame, stride), layers, area, &**runner)
        };
        let shown = match display.layers().filter(|_| display_dims) {
            Some(engine) => {
                let base = Base {
                    frame: BaseFrame::Drawn {
                        damage: area,
                        draw: &mut draw,
                    },
                    opacity: strength,
                };
                engine.present_layers(Some(base), &[])
            }
            None => display.present_drawn(area, &mut draw),
        };
        match shown {
            Err(refusal) if Retry::is_late(refusal) => {
                return self.retry.late(now_ns, self.refresh.frame_ns());
            }
            // It states an opacity it will not lay, so it is drawn the fade.
            Err(
                DriverError::Unsupported | DriverError::OutOfRange | DriverError::LengthOutOfRange,
            ) if display_dims => {
                self.display = Display::Plain;
                self.owed = damage::Repaint::Whole;
                return self.show_at(strength, display, now_ns);
            }
            // Any other refusal is the output's to announce, or a lost seat
            // the next drain observes.
            Ok(()) | Err(_) => {}
        }
        match owed {
            damage::Repaint::Whole => *owed = damage::Repaint::clean(),
            damage::Repaint::Parts(parts) => parts.clear(),
        }
        if let Some(scene) = scene {
            scene.shown();
        }
        self.retry.clear();
        self.shown_at = strength;
    }

    /// Pace every animation by a display scanning at `rate`, or at
    /// [`RefreshRate::ASSUMED`] for one that states none.
    pub fn set_refresh_rate(&mut self, rate: Option<RefreshRate>) {
        self.refresh = RefreshRate::or_assumed(rate);
    }

    /// Draw the ribbon of light behind the column from `now_ns`, kept clear of
    /// the column itself, answering whether the heap would give it.
    ///
    /// A screen with no ribbon keeps the theme's flat desktop colour behind
    /// the column. Under reduced motion the ribbon holds still.
    pub fn raise_ribbon(&mut self, now_ns: u64) -> bool {
        let screen = self.composer.screen();
        let clear = self.surface.column_rect(screen, self.scale);
        let still = self.theme.motion().reduced_motion();
        self.scene = Scene::new(screen, clear, (now_ns, self.refresh), still, &*self.runner);
        self.paint_owed = true;
        self.scene.is_some()
    }

    /// Draw `image` as the pointer, from where the pointer already is.
    ///
    /// Called once at start-up with the arrow rasterised for the active
    /// scale. Until it is, the pointer moves and hit-tests but nothing is
    /// drawn for it.
    pub fn set_pointer(&mut self, image: CursorImage) {
        self.pointer = Some(PlacedCursor::new(image, self.cursor.at()));
    }

    /// The rectangle the screen covers.
    #[must_use]
    pub const fn screen(&self) -> Rect {
        self.composer.screen()
    }

    /// The mode the screen is drawn for.
    #[must_use]
    pub const fn mode(&self) -> &DisplayMode {
        self.composer.mode()
    }

    /// Draw with `composer` from now on, the output having moved to its mode
    /// (`plans/DISPLAY.md` D12), at monotonic `now_ns`.
    ///
    /// Only what is shaped by the screen is rebuilt: the pointer is held on
    /// the new screen, the ribbon raised again over it, and everything
    /// painted afresh. The account chosen, anything typed and a lockout
    /// running all carry over.
    pub fn adopt_mode(&mut self, composer: Composer, now_ns: u64) {
        let mode = *composer.mode();
        self.cursor.rescreen(&mode);
        self.touch
            .set_screen(mode.width_px, mode.height_px, self.scale.dpi());
        if let Some(pointer) = self.pointer.as_mut() {
            pointer.set_pointer(self.cursor.at());
        }
        let ribbon = self.scene.take().is_some();
        self.composer = composer;
        self.composer.spread_over(&*self.runner);
        self.painted = None;
        self.paint_owed = true;
        self.owed = damage::Repaint::Whole;
        if ribbon {
            let _ = self.raise_ribbon(now_ns);
        }
    }

    /// The line currently shown under the field.
    #[must_use]
    pub fn notice(&self) -> &str {
        self.surface.notice()
    }

    /// Put the chrome up for `wall` and begin the fade the screen arrives out
    /// of, so the first frame shown is full black — or, for a theme that fades
    /// instantly, the screen itself.
    ///
    /// The screen has seen no input yet, so its display is put to sleep a
    /// full wait from `now_ns`.
    pub fn open(&mut self, now_ns: u64, wall: Option<Time64>) {
        self.idle = Idle::new(now_ns);
        if let Some(chrome) = self.teller.tell(wall) {
            let told = self.surface.set_chrome(chrome);
            self.owe(told);
        }
        self.owed = damage::Repaint::Whole;
        self.surface.begin_entry_fade(now_ns, &self.theme);
    }

    /// Apply one input event, owing the frame what it changed.
    ///
    /// A submitted secret is asked about and not awaited: its answer is
    /// adopted by [`collect`](Self::collect) once it has landed.
    ///
    /// While the display sleeps the event reaches nothing: it only owes the
    /// display its wake.
    pub fn on_input(&mut self, event: &InputEvent, now_ns: u64) {
        self.idle.input(now_ns);
        if !self.sleep.is_awake() {
            self.wake_owed = true;
            return;
        }
        let outcome = self.apply(event, now_ns);
        self.owe(outcome);
    }

    /// Adopt the oldest answer the authority has given that the screen has
    /// not yet adopted, owing the frame what it changed; `None` when none has
    /// landed.
    ///
    /// A refusal's lockout counts from `now_ns` against the account it was
    /// asked about, whichever account the screen has moved on to since, and is
    /// on screen in the frame this round draws while that is the account it
    /// asks about.
    pub fn collect(&mut self, now_ns: u64) -> Option<Step> {
        let Checked {
            ticket,
            account,
            answer,
        } = self.verifier.landed()?;
        self.cooldown.start(now_ns, answer.retry_after, &account);
        let outcome = self
            .surface
            .answer(ticket, answer.verdict, now_ns, &self.theme);
        let remaining = self
            .cooldown
            .remaining(now_ns, self.surface.selected_account());
        let lockout = self.surface.set_cooldown(remaining);
        self.owe(outcome);
        self.owe(lockout);
        Some(Step {
            verified: outcome.verified(),
            answer,
        })
    }

    /// Apply one pointer report from the seat, owing the frame what it
    /// changed.
    ///
    /// The report is relative motion or a button, so the running position is
    /// kept here and the surface is given the absolute events it hit-tests, as
    /// many as two of them for one report.
    ///
    /// A move also repaints the pointer itself — the union of where it was
    /// and where it now is — so no cursor is left painted behind. Motion
    /// that lands on the same pixel moves nothing and paints nothing.
    ///
    /// While the display sleeps a report reaches nothing and owes the display
    /// its wake, though motion still carries the pointer: it comes back where
    /// the hand put it.
    pub fn on_pointer(&mut self, input: &PointerInput, now_ns: u64) {
        let action = match *input {
            PointerInput::MovedBy { dx, dy } => Pointing::By(dx, dy),
            PointerInput::Pressed(button) => Pointing::Pressed(button),
            PointerInput::Released(button) => Pointing::Released(button),
            // The authentication surface has nothing scrollable.
            PointerInput::Scrolled { .. } => Pointing::Nothing,
        };
        self.point(action, now_ns);
    }

    /// Read one touch frame, adding what it meant to `gestures` for
    /// [`on_gesture`](Self::on_gesture) to answer, each with when the frame
    /// arrived.
    pub fn feed_touch(&mut self, frame: &TouchFrame, gestures: &mut Vec<(Gesture, u64)>) {
        let at_ns = frame.time_ns();
        self.touch
            .feed(frame, &mut |gesture| gestures.push((gesture, at_ns)));
    }

    /// Add what a touch meant by waiting until `now_ns` to `gestures`, each
    /// with when its wait ended; run once every queued frame has been fed.
    pub fn expire_touch(&mut self, now_ns: u64, gestures: &mut Vec<(Gesture, u64)>) {
        self.touch.expire(now_ns, &mut |gesture, at_ns| {
            gestures.push((gesture, at_ns));
        });
    }

    /// Answer one touch gesture, as [`on_pointer`](Self::on_pointer) answers
    /// a pointer report: a click the fingers made is the button it names.
    pub fn on_gesture(&mut self, gesture: Gesture, now_ns: u64) {
        let button = |press: TouchPress| match press {
            TouchPress::Device(code) => code,
            TouchPress::Fingers(PointerButton::Primary) => PointerButtonCode::Primary,
            TouchPress::Fingers(PointerButton::Secondary) => PointerButtonCode::Secondary,
            TouchPress::Fingers(PointerButton::Middle) => PointerButtonCode::Middle,
        };
        let action = match gesture {
            Gesture::MovedBy { dx, dy } => Pointing::By(dx, dy),
            Gesture::MovedTo(place) => Pointing::To(place),
            Gesture::Pressed(press) => Pointing::Pressed(button(press)),
            Gesture::Released(press) => Pointing::Released(button(press)),
            // Nothing on the authentication surface scrolls or zooms.
            Gesture::Scrolled { .. } | Gesture::Pinch(_) => Pointing::Nothing,
        };
        self.point(action, now_ns);
    }

    /// One pointing action through the surface. While the display sleeps it
    /// reaches nothing and owes the display its wake, though motion still
    /// carries the pointer.
    fn point(&mut self, action: Pointing, now_ns: u64) {
        self.idle.input(now_ns);
        let moved = match action {
            Pointing::By(dx, dy) => self.move_pointer(dx, dy),
            Pointing::To(place) => self.place_pointer(place),
            Pointing::Pressed(_) | Pointing::Released(_) | Pointing::Nothing => None,
        };
        if !self.sleep.is_awake() {
            self.wake_owed = true;
            return;
        }
        let action = match action {
            Pointing::By(..) | Pointing::To(_) => PointerAction::Moved,
            Pointing::Pressed(button) => PointerAction::Pressed(button),
            Pointing::Released(button) => PointerAction::Released(button),
            Pointing::Nothing => return,
        };
        if let Some(moved) = moved {
            self.owed.add(moved);
        }
        for event in pointer_input_events(action, self.cursor.at()) {
            let outcome = self.apply(&event, now_ns);
            self.owe(outcome);
        }
    }

    /// Bring the clock, the lockout, the surface's animations and the ribbon
    /// up to date, owing the frame what they changed.
    ///
    /// Called on every round the loop wakes for. Nothing is owed unless one
    /// of them actually changed, so a wake that finds nothing to do shows
    /// nothing — and nothing is brought up to date while the display sleeps, nor,
    /// with none, anything but the lockout, which holds back what is typed unseen
    /// as well.
    pub fn refresh(&mut self, now_ns: u64, wall: Option<Time64>) {
        if !self.sleep.is_awake() {
            return;
        }
        let remaining = self
            .cooldown
            .remaining(now_ns, self.surface.selected_account());
        let lockout = self.surface.set_cooldown(remaining);
        self.owe(lockout);
        if self.display == Display::Absent {
            return;
        }
        if let Some(chrome) = self.teller.tell(wall) {
            let clock = self.surface.set_chrome(chrome);
            self.owe(clock);
        }
        let motion = self.surface.advance(now_ns);
        self.owe(motion);
        if let Some(scene) = self.scene.as_mut() {
            scene.advance(now_ns, self.refresh, &*self.runner);
        }
    }

    /// The relative nanosecond timeout for the next park.
    ///
    /// The nearest of the clock's next minute, a lockout's next tick, the
    /// next frame of whatever the surface or the ribbon is animating, the next
    /// asking of a display whose device did not answer, before which no such
    /// frame is drawn, and the moment the display is owed its sleep. While the
    /// display sleeps only that asking is left: nothing it shows can change, and
    /// only input wakes it. With no display there is nothing to show either, and
    /// only a lockout to run out and what was typed to be let go once the screen
    /// has been left alone.
    #[must_use]
    pub fn park_timeout(&self, now_ns: u64, wall: Option<Time64>) -> u64 {
        let retry = self.retry.due_in(now_ns);
        if !self.sleep.is_awake() {
            return retry.unwrap_or(NO_TIMEOUT_NS);
        }
        let idle = self.idle.timeout(now_ns);
        let remaining = self
            .cooldown
            .remaining(now_ns, self.surface.selected_account());
        if self.display == Display::Absent {
            return park_timeout(None, remaining).min(idle);
        }
        let clock = wall.and_then(|wall| {
            let next = self.teller.next_minute(wall)?;
            Some(
                next.saturating_duration_since(wall)
                    .saturating_total_nanos(),
            )
        });
        let drawn = |due: u64| due.max(retry.unwrap_or(0));
        [
            self.surface.motion_due(now_ns, self.refresh).map(drawn),
            self.scene
                .as_ref()
                .and_then(|scene| scene.due_in(now_ns))
                .map(drawn),
            Some(idle),
            self.touch
                .deadline_ns()
                .map(|due| due.saturating_sub(now_ns)),
            retry,
        ]
        .into_iter()
        .flatten()
        .fold(park_timeout(clock, remaining), u64::min)
    }

    /// Put `display` to sleep once the screen has been left alone for the
    /// energy-saving wait, answering what came of it; `None` while that wait
    /// has not passed, or once the display already sleeps.
    ///
    /// The screen goes back to rest first — the chooser as it first came up,
    /// with whatever was typed erased — and then goes black, and the display
    /// is asked to switch off. One that cannot is left showing that black, as
    /// one that can is left holding it, so it wakes on black rather than on
    /// the screen it went dark over. Either way nothing more is shown, and no
    /// timer is armed, until input wakes it — but the black itself, to a
    /// display that was still latching the last frame or whose device did not
    /// answer. With no display it goes to rest all the same.
    pub fn sleep_if_idle(
        &mut self,
        display: Option<&mut dyn Presenter>,
        now_ns: u64,
    ) -> Option<SwitchedOff> {
        if !self.sleep.is_awake() || !self.idle.is_due(now_ns) {
            return None;
        }
        self.rest();
        let Some(display) = display else {
            return self.sleep.switch_off(None, true);
        };
        self.show_at(0, display, now_ns);
        self.sleep.switch_off(Some(display), true)
    }

    /// Whether the display is asleep.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_asleep(&self) -> bool {
        !self.sleep.is_awake()
    }

    /// Wake `display` for the input that reached the screen while it slept,
    /// answering whether it did: the screen then arrives out of black, as it
    /// first did.
    ///
    /// # Errors
    ///
    /// The display's refusal to switch back on. It stays asleep, and the next
    /// input asks again, or, where its device did not answer, the screen itself
    /// does before long.
    pub fn wake(
        &mut self,
        display: Option<&mut dyn Presenter>,
        now_ns: u64,
        wall: Option<Time64>,
    ) -> Result<bool, DriverError> {
        if !self.wake_owed || self.retry.waits(now_ns) {
            return Ok(false);
        }
        let woken = self.sleep.wake(display);
        if woken.is_err_and(Retry::is_late) {
            self.retry.late(now_ns, self.refresh.frame_ns());
            return woken;
        }
        self.wake_owed = false;
        self.retry.clear();
        if woken == Ok(true) {
            self.open(now_ns, wall);
        }
        woken
    }

    /// Begin the fade to black the screen leaves through.
    ///
    /// Called once a secret has been accepted. The desktop cannot appear
    /// until this process exits, so the screen goes black *before* it does
    /// and the desktop comes up out of the same black — that is what makes
    /// the handover read as one movement rather than two screens swapping.
    /// The surface stops answering input from here on; the pointer goes on
    /// following the hand, and fades with the screen it lies on. A theme that
    /// fades instantly is black at once.
    pub fn begin_session_fade(&mut self, now_ns: u64) {
        self.surface.begin_session_fade(now_ns, &self.theme);
    }

    /// Whether the screen has finished going black, so its owner may leave.
    #[must_use]
    pub fn session_fade_finished(&self) -> bool {
        self.surface.session_fade_finished()
    }

    /// Nanoseconds until the fade's next frame, or `None` once it is over.
    #[must_use]
    pub fn session_fade_due(&self, now_ns: u64) -> Option<u64> {
        if self.surface.session_fade_finished() {
            return None;
        }
        self.surface.motion_due(now_ns, self.refresh)
    }

    /// Darken the fade to `now_ns`.
    pub fn session_fade_step(&mut self, now_ns: u64) {
        let motion = self.surface.advance(now_ns);
        self.owe(motion);
    }

    /// The most wakes the loop presenting the fade may take: each of its
    /// frames' deadline, the latch of the present that frame made, and as
    /// many again for input.
    ///
    /// What bounds that loop: a stopped clock or a seat that reads ready
    /// forever must not be able to strand a successful login on a screen that
    /// never finishes leaving, and a display that queues its presents must
    /// not cut the fade short.
    #[must_use]
    pub fn session_fade_budget(&self) -> u32 {
        frame_budget(
            self.theme.motion().duration(MotionInteraction::SessionFade),
            self.refresh,
        )
        .saturating_mul(WAKES_PER_FADE_FRAME)
    }

    /// Return the screen to rest as it first came up: the chooser with nothing
    /// typed into it and no lockout shown. The surface it replaces erases its
    /// secret as it goes.
    fn rest(&mut self) {
        self.surface = AuthSurface::with_accounts(self.accounts.clone());
        self.cooldown = Cooldown::default();
        self.teller.forget();
        self.paint_owed = true;
    }

    /// Move the pointer by `(dx, dy)` and report the pixels that owe a
    /// repaint: where the cursor was, unioned with where it now is, clipped
    /// to the screen. `None` when the pointer did not move, or when there is
    /// no cursor drawn to move — the position is still tracked either way.
    fn move_pointer(&mut self, dx: i32, dy: i32) -> Option<Rect> {
        let was = self.cursor.at();
        let at = self.cursor.moved_by(dx, dy);
        self.repoint(was, at)
    }

    fn place_pointer(&mut self, place: SurfacePoint) -> Option<Rect> {
        let was = self.cursor.at();
        let at = self.cursor.placed(place);
        self.repoint(was, at)
    }

    /// Draw the pointer at `at`, moved from `was`, answering the pixels that
    /// changed.
    fn repoint(&mut self, was: Point, at: Point) -> Option<Rect> {
        let screen = self.composer.screen();
        if at == was {
            return None;
        }
        let pointer = self.pointer.as_mut()?;
        let vacated = pointer.bounds();
        pointer.set_pointer(at);
        let damage = vacated.union(&pointer.bounds()).intersection(&screen);
        (!damage.is_empty()).then_some(damage)
    }

    /// One event through the surface, answering what it changed.
    fn apply(&mut self, event: &InputEvent, now_ns: u64) -> Outcome {
        let mut ctx = EventContext {
            screen: self.composer.screen(),
            scale: self.scale,
            theme: &self.theme,
            verifier: &mut self.verifier,
            now_ns,
        };
        self.surface.on_event(event, &mut ctx)
    }

    /// Owe the frame what `outcome` changed: the surface's paint, and the
    /// pixels to compose from it.
    fn owe(&mut self, outcome: Outcome) {
        if !outcome.redraw() {
            return;
        }
        self.paint_owed = true;
        match outcome.damage() {
            Some(rect) => self.owed.add(rect),
            None => self.owed = damage::Repaint::Whole,
        }
    }

    /// Paint the surface, with no cursor drawn into it, into the retained
    /// buffer — allocating that buffer on the first frame, and again whenever
    /// the screen's extent has changed under it.
    ///
    /// Over the ribbon the surface is left transparent behind the column and
    /// every line carries a shadow in the ribbon's sky; with none the theme's
    /// flat desktop colour stands behind it.
    ///
    /// A refused allocation or a refused paint leaves the frame already on
    /// screen rather than blanking it, and leaves the paint owed so the next
    /// round tries again.
    fn paint(&mut self) {
        let screen = self.composer.screen();
        let fits = self
            .painted
            .as_ref()
            .is_some_and(|held| held.width() == screen.width && held.height() == screen.height);
        if !fits {
            self.painted = Surface::new(screen.width, screen.height);
        }
        let Self {
            surface,
            painted: Some(into),
            scene,
            scale,
            theme,
            ..
        } = self
        else {
            return;
        };
        let backdrop = match scene {
            Some(_) => Backdrop::Scene { ground: SKY },
            None => Backdrop::Desktop,
        };
        let painted = surface.paint_into(into, screen, *scale, theme, backdrop);
        self.paint_owed = !painted;
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
