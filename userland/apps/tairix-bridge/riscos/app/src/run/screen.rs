//! A context's screen window: its picture scaled by the desktop into the
//! largest rectangle of the mode's pixel aspect the window holds, the
//! border's colour round it and the bar above it, and the raw keyboard and
//! the pointer given to the guest.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;

use tairix_abi::driver::display::{DamageList, DamageRect, DisplayMode, MAX_DAMAGE_RECTS};
use tairix_abi::input::PointerButtonCode;
use tairix_abi::window_ipc::MenuAnchor;
use tairix_abi::window_ipc::{
    CursorShape, KeyboardMode, PointerAction, ViewFilter, WindowEvent, WindowRegion,
    WindowSizeState, WindowSizing, WindowView,
};
use tairix_crt::screen::Scaling;
use tairix_display::fitted_damage;
use tairix_geometry::{to_i32, Rect, Region, Scale};
use tairix_machines::menu::Followed;
use tairix_machines::title::{fitted, held_title};
use tairix_machines::view::ViewRefusal;
use tairix_raster::Surface;
use tairix_riscos_app::bar::{self, Bar, Command, Shown};
use tairix_riscos_app::input::{os_units, ButtonOrder, Held, Pointing};
use tairix_riscos_app::screen::{border, colour, unshown, Picture};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::os::CENTISECOND_NS;
use tairix_riscos_session::protocol::{Cursor, Screen, Shape};
use tairix_theme::Theme;
use tairix_window::app::{self, Fitted, WindowPane};
use tairix_window::{pointer_input_events, pointer_point, Desktop};

use crate::front::Client;
use tairix_riscos_app::APP_NAME;

/// The least a screen window shrinks to, in logical pixels.
const LEAST: (u32, u32) = (160, 120);

/// What a screen window's event asks of its session.
pub enum Asked {
    /// A command from its menu.
    Command(Command),
    /// The window is to close.
    Close,
}

/// One context's screen window.
pub struct ScreenWindow {
    pane: WindowPane,
    /// The window's own picture: the bar, and the border round the screen.
    frame: Surface,
    picture: Picture,
    bar: Bar,
    held: Held,
    pointing: Pointing,
    /// Where the pointer last was over the picture, in OS units.
    place: (i32, i32),
    /// How it is shown, as its menu says.
    shown: Shown,
    /// What of the window's own picture, the bar and the border, is owed.
    frame_damage: Region,
    /// The border's colour changed: its bands are owed.
    border_owed: bool,
    /// The desktop's own pointer is hidden over the picture.
    hid_pointer: bool,
    /// What keeps the desktop from showing the picture.
    refusal: ViewRefusal,
    /// When a flashing cursor next turns over.
    flash_due: Option<u64>,
    menu: Option<Followed<()>>,
    title: String,
}

/// The window's size in logical pixels for `screen`: its OS units, the
/// finer axis a pixel to a desktop pixel.
fn logical_size(screen: &Screen) -> (u32, u32) {
    let finest = screen.x_eig.min(screen.y_eig);
    (
        (screen.width << screen.x_eig) >> finest,
        (screen.height << screen.y_eig) >> finest,
    )
}

/// All of a `width` by `height` window.
fn whole(width: u32, height: u32) -> Region {
    let mut region = Region::with_budget(MAX_DAMAGE_RECTS);
    region.add(Rect::new(0, 0, width, height));
    region
}

impl ScreenWindow {
    /// The window of a context showing `screen`, titled `title`, its picture
    /// scaled `scaling`.
    ///
    /// # Errors
    ///
    /// Why the window or its picture could not be made.
    pub fn open(
        client: &mut Client,
        (endpoint, desktop, theme): (u64, &Desktop, &Theme),
        screen: Screen,
        title: &str,
        scaling: Scaling,
    ) -> Result<Self, String> {
        let picture = Picture::new(screen).ok_or("no memory for its screen")?;
        let scale = desktop.scale();
        let (width, height) = logical_size(&screen);
        let (width, height) = desktop.window_size(width, height);
        let height = height.saturating_add(Bar::height(scale, theme));
        let (least_width, least_height) = desktop.window_size(LEAST.0, LEAST.1);
        let sizing = WindowSizing::Resizable {
            min_width_px: least_width,
            min_height_px: least_height.saturating_add(Bar::height(scale, theme)),
            max_width_px: 0,
            max_height_px: 0,
        };
        let frame = Surface::new(width, height).ok_or("no memory for its window")?;
        let pane = WindowPane::open(
            client,
            endpoint,
            &app::mode_for(width, height),
            &fitted(title),
            sizing,
        )
        .map_err(|err| format!("its window could not be opened ({err})"))?;
        if let Err(err) = client.set_keyboard_mode(pane.id(), KeyboardMode::Raw) {
            app::report(
                APP_NAME,
                format_args!("the screen takes no raw keys ({err})"),
            );
        }
        Ok(Self {
            pane,
            frame,
            picture,
            bar: Bar::default(),
            held: Held::default(),
            pointing: Pointing::default(),
            place: (0, 0),
            shown: Shown {
                fullscreen: false,
                scaling,
                paused: false,
                debugging: false,
            },
            frame_damage: whole(width, height),
            border_owed: false,
            hid_pointer: false,
            refusal: ViewRefusal::default(),
            flash_due: None,
            menu: None,
            title: String::from(title),
        })
    }

    /// The window's id.
    pub const fn id(&self) -> u64 {
        self.pane.id()
    }

    /// The window titled `title`.
    pub fn retitle(&mut self, client: &mut Client, title: &str) {
        title.clone_into(&mut self.title);
        self.show_title(client);
    }

    /// The title shown: the pointer's lock says how to let it go.
    fn show_title(&self, client: &mut Client) {
        let title = if self.pointing.is_locked() {
            held_title(&self.title)
        } else {
            fitted(&self.title)
        };
        let _ = client.set_title(self.id(), &title);
    }

    /// The window closed.
    pub fn close(self, client: &mut Client) {
        let _ = self.pane.close(client);
    }

    /// The screen's geometry is now `screen`.
    pub fn screen(&mut self, screen: Screen) {
        self.border_owed |= screen.border != self.picture.screen().border;
        self.picture.reshape(screen);
    }

    /// The screen's geometry as last told.
    pub const fn geometry(&self) -> Screen {
        self.picture.screen()
    }

    /// The window taken over by its context's relaunch after a reset: nothing
    /// the ended program held, paused or drew over its screen carried over.
    pub fn relaunched(&mut self, client: &mut Client) {
        self.held = Held::default();
        self.pointing.relaunched();
        self.shown.paused = false;
        self.flash_due = None;
        self.picture.set_cursor(None);
        self.picture.set_pointer(None);
        self.show_desktop_pointer(client, true);
    }

    /// Lines from `first`, as a damage record holds them.
    pub fn damage(&mut self, first: u32, pixels: &[u8]) {
        self.picture.damage(first, pixels);
    }

    /// The text cursor is now `cursor`, lit afresh at `now`.
    pub fn cursor(&mut self, cursor: Option<Cursor>, now: u64) {
        self.picture.set_cursor(cursor);
        self.flash_due = self.flash_period().map(|period| now.saturating_add(period));
    }

    /// The pointer's shape is now `shape`.
    pub fn pointer(&mut self, client: &mut Client, shape: Option<&Shape<'_>>) {
        if !self.picture.set_pointer(shape) {
            app::report(APP_NAME, "no memory for a screen's pointer");
        }
        if !self.picture.shows_pointer() {
            self.show_desktop_pointer(client, true);
        }
    }

    /// The pointer's active point is at screen pixel `(x, y)`.
    pub fn pointer_at(&mut self, x: i32, y: i32) {
        self.picture.set_pointer_at(x, y);
    }

    /// The guest set the pointer or the mouse itself.
    pub fn pointer_set(&mut self) {
        self.pointing.guest_set();
    }

    /// Its context is paused, or let go on.
    pub const fn paused(&mut self, paused: bool) {
        self.shown.paused = paused;
    }

    /// Its session's debugger is open, or not.
    pub const fn debugging(&mut self, open: bool) {
        self.shown.debugging = open;
    }

    /// The picture is scaled `scaling` from now on.
    pub const fn scale(&mut self, scaling: Scaling) {
        self.shown.scaling = scaling;
    }

    /// Full screen, or the window again.
    pub fn toggle_fullscreen(&mut self, client: &mut Client) {
        let state = if self.shown.fullscreen {
            WindowSizeState::Restored
        } else {
            WindowSizeState::Fullscreen
        };
        if let Err(err) = client.set_size_state(self.id(), state) {
            app::report(
                APP_NAME,
                format_args!("the screen could not change size ({err})"),
            );
        }
    }

    /// When the cursor next turns over.
    pub const fn due(&self) -> Option<u64> {
        self.flash_due
    }

    /// The clock is at `now`: a flashing cursor turned over if it is due.
    pub fn tick(&mut self, now: u64) {
        let (Some(due), Some(period)) = (self.flash_due, self.flash_period()) else {
            self.flash_due = None;
            return;
        };
        if now >= due {
            self.picture.flash();
            self.flash_due = Some(now.saturating_add(period));
        }
    }

    fn flash_period(&self) -> Option<u64> {
        let half = self.picture.cursor_flash()?.half_period_cs()?;
        Some(u64::from(half) * CENTISECOND_NS)
    }

    /// The rectangle the picture is shown in, below the bar.
    fn placement(&self, mode: &DisplayMode, bar: u32) -> Option<tairix_raster::resample::Region> {
        let below = mode
            .height_px
            .checked_sub(bar)
            .filter(|&height| height > 0)?;
        let target = self.picture.placement((mode.width_px, below))?;
        Some(tairix_raster::resample::Region {
            y: target.y + bar,
            ..target
        })
    }

    /// The desktop refused the last resize: the picture is not asked for
    /// again at that size. What to tell the user, where they are yet to be
    /// told it is not shown.
    pub fn view_refused(&mut self) -> Option<String> {
        let mode = self.pane.mode();
        self.refusal.refused((mode.width_px, mode.height_px));
        self.refusal
            .untold()
            .then(|| unshown(&self.title, "the desktop would not enlarge it"))
    }

    fn wanted_view(&self, mode: &DisplayMode, bar: u32) -> Option<WindowView> {
        if !self.refusal.allows((mode.width_px, mode.height_px)) {
            return None;
        }
        let screen = self.picture.screen();
        Some(WindowView {
            width_px: screen.width,
            height_px: screen.height,
            placement: self.placement(mode, bar).map(|placed| DamageRect {
                x: placed.x,
                y: placed.y,
                width_px: placed.width,
                height_px: placed.height,
            })?,
            filter: match self.shown.scaling {
                Scaling::Sharp => ViewFilter::Sharp,
                Scaling::Smooth => ViewFilter::Smooth,
            },
        })
    }

    /// The window's frames shaped as `mode` carrying `view`, its frame
    /// fresh where its size changed.
    fn reshape(
        &mut self,
        client: &mut Client,
        mode: &DisplayMode,
        view: Option<WindowView>,
    ) -> Fitted {
        let resized = (mode.width_px, mode.height_px) != (self.frame.width(), self.frame.height());
        let fresh = if resized {
            match Surface::new(mode.width_px, mode.height_px) {
                Some(fresh) => Some(fresh),
                None => return Fitted::Kept,
            }
        } else {
            None
        };
        let fitted = self.pane.reshape(client, mode, view);
        if fitted == Fitted::Adopted {
            if let Some(fresh) = fresh {
                self.frame = fresh;
            }
            self.frame_damage = whole(mode.width_px, mode.height_px);
            self.picture.owe_whole();
        }
        fitted
    }

    /// The window resized to `size`, full screen or not.
    fn resized(
        &mut self,
        client: &mut Client,
        (width, height): (u32, u32),
        state: WindowSizeState,
        looks: (Scale, &Theme),
    ) {
        self.shown.fullscreen = state.is_fullscreen();
        self.refusal.resized((width, height));
        let mode = app::mode_for(width, height);
        let view = self.wanted_view(&mode, Bar::height(looks.0, looks.1));
        if self.reshape(client, &mode, view) == Fitted::Kept {
            app::report(APP_NAME, app::SIZE_KEPT);
        }
    }

    /// What changed painted and presented. What to tell the user, where they
    /// are yet to be told the screen is not shown.
    pub fn paint(
        &mut self,
        client: &mut Client,
        (scale, theme): (Scale, &Theme),
    ) -> Option<String> {
        let settled = self.picture.settle();
        let mut why = (!settled).then_some("there was no memory for its new mode");
        let bar = Bar::height(scale, theme);
        let mode = *self.pane.mode();
        let wanted = self.wanted_view(&mode, bar);
        if wanted.as_ref() != self.pane.view() {
            match self.reshape(client, &mode, wanted) {
                Fitted::Deferred => return why.map(|why| unshown(&self.title, why)),
                Fitted::Adopted => self.refusal.shown(),
                // Asked for again at the next paint.
                Fitted::Kept => {
                    if self.refusal.untold() {
                        why = Some("there is not enough free memory");
                    }
                }
            }
        }
        if core::mem::take(&mut self.border_owed) {
            let placed = self.placement(&mode, bar);
            for band in border((mode.width_px, mode.height_px), bar, placed) {
                if !band.is_empty() {
                    self.frame_damage.add(band);
                }
            }
        }
        let frame = self.paint_frame(&mode, bar, (scale, theme));
        let view = self
            .pane
            .view_picture_mut()
            .and_then(|picture| self.picture.paint(picture));
        let presented = match (frame, view) {
            (frame, Some(view)) => {
                self.pane
                    .present_view(client, &self.frame, frame.as_ref(), &view)
            }
            (Some(frame), None) => self.pane.present_list(client, &self.frame, &frame),
            (None, None) => Ok(()),
        };
        if let Err(err) = presented {
            app::report(
                APP_NAME,
                format_args!("a screen could not be presented ({err})"),
            );
        }
        why.map(|why| unshown(&self.title, why))
    }

    /// What the window's own picture owes, painted: the bar where any of it
    /// lies, the border's colour below it; the rectangles to present.
    fn paint_frame(
        &mut self,
        mode: &DisplayMode,
        bar: u32,
        (scale, theme): (Scale, &Theme),
    ) -> Option<DamageList> {
        if self.frame_damage.is_empty() {
            return None;
        }
        let fill = colour(self.picture.screen().border);
        let below = Rect::new(
            0,
            to_i32(bar),
            mode.width_px,
            mode.height_px.saturating_sub(bar),
        );
        for rect in self.frame_damage.rects() {
            let band = rect.intersection(&below);
            if !band.is_empty() {
                let x = u32::try_from(band.origin.x).unwrap_or(0);
                let y = u32::try_from(band.origin.y).unwrap_or(0);
                self.frame.fill_rect(x, y, band.width, band.height, fill);
            }
        }
        if self
            .frame_damage
            .intersects(Rect::new(0, 0, mode.width_px, bar))
        {
            self.bar
                .render(&mut self.frame, mode.width_px, scale, theme);
        }
        let damage = fitted_damage(&self.frame_damage);
        self.frame_damage.clear();
        damage
    }

    /// Present what the pane held back for a frame to come back.
    pub fn present_deferred(&mut self, client: &mut Client) {
        if let Err(err) = self.pane.present_deferred(client, &self.frame) {
            app::report(
                APP_NAME,
                format_args!("a screen could not be presented ({err})"),
            );
        }
    }

    fn show_desktop_pointer(&mut self, client: &mut Client, show: bool) {
        if self.hid_pointer == show {
            let shape = if show {
                CursorShape::Arrow
            } else {
                CursorShape::None
            };
            if client.set_cursor(self.id(), shape).is_ok() {
                self.hid_pointer = !show;
            }
        }
    }

    fn open_menu(&mut self, client: &mut Client, anchor: tairix_geometry::Rect) {
        let Ok(rows) = bar::menu(&self.shown) else {
            return;
        };
        let below = anchor.origin.y + i32::try_from(anchor.height).unwrap_or(0);
        let opened = WindowRegion::new(anchor.origin.x, below, 0, 0).and_then(|at| {
            client.open_menu(
                MenuAnchor::Window {
                    window_id: self.id(),
                    region: at,
                },
                &rows,
            )
        });
        match opened {
            Ok(open) => self.menu = Some(Followed::new(open, (), rows)),
            Err(err) => app::report(
                APP_NAME,
                format_args!("the screen's menu could not open ({err})"),
            ),
        }
    }

    /// One event for the window: what it gives the guest through `send`,
    /// what it asks of its session.
    pub fn event(
        &mut self,
        client: &mut Client,
        event: &WindowEvent,
        (looks, order): ((Scale, &Theme), ButtonOrder),
        send: &mut impl FnMut(InputEvent),
    ) -> Option<Asked> {
        match *event {
            WindowEvent::CloseRequested { .. } => return Some(Asked::Close),
            WindowEvent::Resized {
                width_px,
                height_px,
                state,
                ..
            } => self.resized(client, (width_px, height_px), state, looks),
            WindowEvent::ContentReleased { .. } => self.pane.release_frames(),
            WindowEvent::Key { key, .. } => {
                if let Some(event) = self.held.key(key.physical(), key.is_press()) {
                    send(event);
                }
            }
            WindowEvent::Focus { focused: false, .. } => {
                let (keys, buttons) = self.held.release();
                keys.for_each(&mut *send);
                if buttons {
                    send(self.pointing.buttons(self.place, 0, false).0);
                }
            }
            WindowEvent::PointerLock { locked, .. } => {
                if let Some(release) = self.pointing.locked(locked, &mut self.held) {
                    send(release);
                }
                self.show_title(client);
            }
            WindowEvent::PointerMotion { dx, dy, .. } => {
                if let Some(event) = self.pointing.moved((dx, dy), self.held.buttons()) {
                    send(event);
                }
            }
            WindowEvent::Pointer { x, y, action, .. } => {
                return self.pointer_event(client, (x, y), action, (looks, order), send);
            }
            WindowEvent::MenuChosen { open_id, item, .. } => {
                if self
                    .menu
                    .as_ref()
                    .is_some_and(|menu| menu.open() == open_id)
                {
                    return bar::command(item).map(Asked::Command);
                }
            }
            WindowEvent::MenuClosed { open_id, .. }
                if self
                    .menu
                    .as_ref()
                    .is_some_and(|menu| menu.open() == open_id) =>
            {
                self.menu = None;
            }
            _ => {}
        }
        None
    }

    fn pointer_event(
        &mut self,
        client: &mut Client,
        at: (u32, u32),
        action: PointerAction,
        (looks, order): ((Scale, &Theme), ButtonOrder),
        send: &mut impl FnMut(InputEvent),
    ) -> Option<Asked> {
        let (scale, theme) = looks;
        let mode = *self.pane.mode();
        let held = self.held.buttons() != 0;
        if Bar::covers(at, scale, theme) && !self.pointing.is_locked() && !held {
            self.show_desktop_pointer(client, true);
            let mut damage = Region::new();
            let mut anchor = None;
            for event in pointer_input_events(action, pointer_point(at.0, at.1)) {
                anchor = anchor.or(self.bar.on_input(&event, mode.width_px, looks, &mut damage));
            }
            for rect in damage.rects() {
                self.frame_damage.add(*rect);
            }
            if let Some(anchor) = anchor {
                self.open_menu(client, anchor);
            }
            return None;
        }
        if let Some(placed) = self.placement(&mode, Bar::height(scale, theme)) {
            self.place = os_units(&self.picture.screen(), placed, at);
        }
        self.show_desktop_pointer(client, !self.picture.shows_pointer());
        let edge = match action {
            PointerAction::Pressed(code) => Some((code, true)),
            PointerAction::Released(code) => Some((code, false)),
            PointerAction::Moved | PointerAction::Cancelled => None,
        };
        match edge {
            Some((code, down)) => {
                let buttons = self.held.button(order, code, down);
                let primary_up = code == PointerButtonCode::Primary && !down;
                let (event, ask) = self.pointing.buttons(self.place, buttons, primary_up);
                send(event);
                if ask {
                    if let Err(err) = client.lock_pointer(self.id(), true) {
                        app::report(
                            APP_NAME,
                            format_args!("the mouse could not be held ({err})"),
                        );
                    }
                }
            }
            None => {
                if let Some(event) = self.pointing.at(self.place, self.held.buttons()) {
                    send(event);
                }
            }
        }
        None
    }
}
