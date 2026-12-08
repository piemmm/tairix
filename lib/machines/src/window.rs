//! The library's windows on the desktop (feature `rt`): the library window of
//! machine cards and the dialogs over it, an emulator's debugger window and
//! the dialog it adds a breakpoint through, each painted into a surface of
//! its own and presented once a turn, and the icon-bar presence that brings
//! the library back.

use alloc::format;
use alloc::string::String;

use tairix_abi::window_ipc::{
    AlertButton, AlertButtonRole, AlertSeverity, AlertSpec, AppMenu, AppMenuItemId, DialogModality,
    MenuOutcome, WindowEvent, WindowRegion, MENU_OPEN_REVISION,
};
use tairix_abi::window_ipc::{MenuAnchor, MenuOwner};
use tairix_abi::Errno;
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_raster::Surface;
use tairix_theme::Theme;
use tairix_window::app::{self, refused_create, Fitted, WindowPane};
use tairix_window::{
    key_input_event, pointer_input_events, pointer_point, scroll_input_events, Desktop, Owed,
    Refused, Repaint, WindowClient, WindowSizing,
};

use crate::assistant::{Answer, Assistant};
use crate::debugger::adding::{Adding, Asked, Kind, TITLE as ADDING};
use crate::debugger::{Ask, Debugger, Machine, Reply, Shape};
use crate::menu::{bar_rows, BAR_CLICK, LIBRARY_ROW};
use crate::shelf::{Entry, LibraryLook, Pictures, Request, Shelf};

/// The window channel the library's windows are served over.
pub type Client = WindowClient<app::RtWindowTransport>;

/// Paint `damage` of a window through `render`, once under each of its
/// rects, and owe it: for a renderer whose parts withhold themselves where
/// they meet no rect, so what was damaged is painted and nothing else.
pub fn repaint(
    pane: &WindowPane,
    surface: &mut Surface,
    owed: &mut Owed,
    damage: &Region,
    mut render: impl FnMut(&mut Surface),
) {
    for rect in damage.rects() {
        if let Some((x, y, width, height)) = clip_of(surface, rect) {
            surface.with_clip(x, y, width, height, &mut render);
        }
    }
    owed.owe(pane.mode(), Repaint::Reported, damage);
}

/// Paint `damage` of a window through `render` once, under its bounds, and
/// owe it: for a renderer that lays its ground and composes all it holds
/// under any clip, which painted under each rect would be laid out once a
/// rect. What it paints beside the damage is what was there.
pub fn repaint_once(
    pane: &WindowPane,
    surface: &mut Surface,
    owed: &mut Owed,
    damage: &Region,
    render: impl FnOnce(&mut Surface),
) {
    if let Some((x, y, width, height)) = clip_of(surface, &damage.bounds()) {
        surface.with_clip(x, y, width, height, render);
    }
    owed.owe(pane.mode(), Repaint::Reported, damage);
}

/// The part of `rect` on `surface`, as the clip it is painted under: none
/// where it has none.
fn clip_of(surface: &Surface, rect: &Rect) -> Option<(u32, u32, u32, u32)> {
    let on = rect.intersection(&Rect::new(0, 0, surface.width(), surface.height()));
    let (x, y) = on.surface_origin()?;
    Some((x, y, on.width, on.height))
}

/// The whole of a window, as damage.
#[must_use]
pub fn whole(pane: &WindowPane) -> Region {
    let mode = pane.mode();
    let mut damage = Region::new();
    damage.add(Rect::new(0, 0, mode.width_px, mode.height_px));
    damage
}

/// Present what a window owes.
///
/// # Errors
///
/// The desktop's refusal of the present.
pub fn present(
    pane: &mut WindowPane,
    surface: &Surface,
    owed: &mut Owed,
    client: &mut Client,
) -> Result<(), Errno> {
    let mode = *pane.mode();
    let Some(parts) = owed.take(&mode) else {
        return Ok(());
    };
    pane.present_list(client, surface, &parts)
}

/// Hand `each` the shared input events a delivered window event means.
pub fn inputs(event: &WindowEvent, mut each: impl FnMut(&InputEvent)) {
    match *event {
        WindowEvent::Pointer { x, y, action, .. } => {
            pointer_input_events(action, pointer_point(x, y)).for_each(|input| each(&input));
        }
        WindowEvent::Scrolled { x, y, dx, dy, .. } => {
            scroll_input_events(pointer_point(x, y), dx, dy).for_each(|input| each(&input));
        }
        WindowEvent::Key { key, .. } => each(&key_input_event(key)),
        _ => {}
    }
}

/// When a delivered event was made: a pointer's own time, else now.
#[must_use]
pub fn event_time(event: &WindowEvent) -> u64 {
    match *event {
        WindowEvent::Pointer { at_ns, .. } => at_ns,
        _ => tairix_rt::clock_get(),
    }
}

/// Show `rows` in the menu `open` up over window `window_id`, a refusal
/// reported under the program's `name`.
pub fn restate(client: &mut Client, (name, window_id): (&str, u64), open: u64, rows: &AppMenu) {
    if let Err(err) =
        client.restate_menu(MenuOwner::Window(window_id), open, MENU_OPEN_REVISION, rows)
    {
        app::report(name, format_args!("the menu could not be updated ({err})"));
    }
}

/// Declare the application's icon-bar presence: a press raises the window it
/// used last or opens the library, and the library's row sits between the
/// convention's ends.
///
/// # Errors
///
/// Why the presence was refused, as the user is told.
pub fn declare_bar(client: &mut Client, endpoint: u64) -> Result<(), String> {
    let declared =
        bar_rows().and_then(|rows| tairix_window::declaration(endpoint, BAR_CLICK, &rows));
    tairix_window::declare_app_bar(client, declared).map_err(|refused| format!("{refused}"))
}

/// What an application-scoped event asks of an application keeping a library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarAsk {
    /// Bring the library back.
    Library,
    /// End the program.
    Quit,
}

/// What `event`, an application-scoped one, asks: nothing for one that is
/// not the icon bar's.
#[must_use]
pub fn bar_ask(event: &WindowEvent) -> Option<BarAsk> {
    match *event {
        WindowEvent::AppBarMenu { item, .. } if tairix_window::is_quit(item) => Some(BarAsk::Quit),
        WindowEvent::AppBarDefault => Some(BarAsk::Library),
        WindowEvent::AppBarMenu { item, .. } if item.get() == LIBRARY_ROW => Some(BarAsk::Library),
        _ => None,
    }
}

/// The question a machine's deletion asks first, saying what `goes` with it.
#[must_use]
pub fn delete_question(name: &str, goes: &str) -> Option<AlertSpec> {
    let buttons = [
        AlertButton::new("Delete", AlertButtonRole::Destructive).ok()?,
        AlertButton::new("Keep", AlertButtonRole::Cancel).ok()?,
    ];
    AlertSpec::fitted(
        AlertSeverity::Question,
        &format!("Delete \u{201c}{name}\u{201d}?"),
        goes,
        &buttons,
    )
    .ok()
}

/// What a delivered event asks of the library window's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryEvent {
    /// Nothing further.
    Nothing,
    /// The window was closed.
    Closed,
    /// Row `item` of the menu `open_id` was chosen, or none, the menu `kept`
    /// up or ending with it.
    Menu {
        /// The menu.
        open_id: u64,
        /// The row, if one was chosen.
        item: Option<AppMenuItemId>,
        /// Whether the menu stays up.
        kept: bool,
    },
    /// What the window asks for.
    Request(Request),
}

/// The library window: its pane, the view it shows, what changed since it was
/// last painted, and what it owes. It is painted once a turn as it presents.
pub struct LibraryWindow {
    pane: WindowPane,
    surface: Surface,
    owed: Owed,
    shelf: Shelf,
    damage: Region,
}

impl LibraryWindow {
    /// Open the library window as `look` says, on `desktop`.
    ///
    /// # Errors
    ///
    /// Why it could not be opened, as the user is told.
    pub fn open(
        client: &mut Client,
        endpoint: u64,
        (desktop, theme): (&Desktop, &Theme),
        look: LibraryLook,
    ) -> Result<Self, String> {
        let (width, height) = desktop.window_size(look.size.0, look.size.1);
        let least = desktop.window_size(look.least.0, look.least.1);
        let mode = app::mode_for(width, height);
        let surface = Surface::new(mode.width_px, mode.height_px)
            .ok_or_else(|| String::from("there is not enough memory to draw the library"))?;
        let sizing = WindowSizing::Resizable {
            min_width_px: least.0,
            min_height_px: least.1,
            max_width_px: 0,
            max_height_px: 0,
        };
        let pane = WindowPane::open(client, endpoint, &mode, look.title, sizing)
            .map_err(|err| format!("the desktop would not open the library ({err})"))?;
        let mut shelf = Shelf::new();
        shelf.set_size((mode.width_px, mode.height_px), (desktop.scale(), theme));
        let damage = whole(&pane);
        Ok(Self {
            pane,
            surface,
            owed: Owed::new(),
            shelf,
            damage,
        })
    }

    /// The window's id.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.pane.id()
    }

    /// Show `entries`, owing what that changed.
    pub fn show(&mut self, entries: impl IntoIterator<Item = Entry>, looks: (Scale, &Theme)) {
        self.shelf.show(entries, looks, &mut self.damage);
    }

    /// Machine `id`'s picture was drawn anew: its card owed.
    pub fn picture_drawn(&mut self, id: u32) {
        self.damage.extend(self.shelf.card_bounds(id));
    }

    /// The desktop's look or scale moved: the window laid out again, owed
    /// whole.
    pub fn relook(&mut self, looks: (Scale, &Theme)) {
        let mode = *self.pane.mode();
        self.shelf.set_size((mode.width_px, mode.height_px), looks);
        self.damage = whole(&self.pane);
    }

    /// Take a delivered `event`, the desktop's double-click `interval`
    /// pairing presses: what it asks.
    pub fn event(
        &mut self,
        client: &mut Client,
        event: &WindowEvent,
        (looks, interval): ((Scale, &Theme), tairix_abi::time::Duration64),
    ) -> LibraryEvent {
        match *event {
            WindowEvent::CloseRequested { .. } => return LibraryEvent::Closed,
            WindowEvent::MenuClosed {
                open_id, outcome, ..
            } => {
                let item = match outcome {
                    MenuOutcome::Chosen(item) => Some(item),
                    _ => None,
                };
                return LibraryEvent::Menu {
                    open_id,
                    item,
                    kept: false,
                };
            }
            WindowEvent::MenuChosen { open_id, item, .. } => {
                return LibraryEvent::Menu {
                    open_id,
                    item: Some(item),
                    kept: true,
                };
            }
            WindowEvent::Resized {
                width_px,
                height_px,
                ..
            } => {
                let mode = app::mode_for(width_px, height_px);
                if self.pane.resize_with(client, &mode, &mut self.surface) == Fitted::Adopted {
                    self.relook(looks);
                }
                return LibraryEvent::Nothing;
            }
            WindowEvent::ContentReleased { .. } => {
                self.pane.release_frames();
                return LibraryEvent::Nothing;
            }
            WindowEvent::RedrawRequested { .. } => {
                self.owed.owe_whole();
                return LibraryEvent::Nothing;
            }
            _ => {}
        }
        let at_ns = event_time(event);
        let mut asked = None;
        let (view, damage) = (&mut self.shelf, &mut self.damage);
        inputs(event, |input| {
            asked = asked.or(view.on_input(input, (at_ns, interval), looks, damage));
        });
        asked.map_or(LibraryEvent::Nothing, LibraryEvent::Request)
    }

    /// When the held scrollbar press next steps.
    pub fn deadline(&mut self, now_ns: u64) -> Option<u64> {
        self.shelf.deadline(now_ns)
    }

    /// Step the held scrollbar press, once it is due.
    pub fn step(&mut self, now_ns: u64, looks: (Scale, &Theme)) {
        self.shelf.step(now_ns, looks, &mut self.damage);
    }

    /// Open `rows` as a menu at `at` in the window: the menu's id.
    ///
    /// # Errors
    ///
    /// The desktop's refusal.
    pub fn open_menu(&self, client: &mut Client, at: Point, rows: &AppMenu) -> Result<u64, Errno> {
        let anchor = WindowRegion::new(at.x, at.y, 0, 0)?;
        client.open_menu(
            MenuAnchor::Window {
                window_id: self.pane.id(),
                region: anchor,
            },
            rows,
        )
    }

    /// Paint what changed, once, its cards' pictures from `pictures`, and
    /// present what the window owes.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the present.
    pub fn present(
        &mut self,
        client: &mut Client,
        looks: (Scale, &Theme),
        pictures: &Pictures,
    ) -> Result<(), Errno> {
        if client.is_hidden(self.pane.id()) {
            return Ok(());
        }
        let view = &self.shelf;
        repaint(
            &self.pane,
            &mut self.surface,
            &mut self.owed,
            &self.damage,
            |surface| {
                view.render(surface, looks, |id| pictures.get(id));
            },
        );
        self.damage.clear();
        present(&mut self.pane, &self.surface, &mut self.owed, client)
    }

    /// Present what the window drew while both its frames were the desktop's.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the present.
    pub fn present_deferred(&mut self, client: &mut Client) -> Result<(), Errno> {
        self.pane.present_deferred(client, &self.surface)
    }

    /// Close the window.
    pub fn close(self, client: &mut Client) {
        let _ = self.pane.close(client);
    }
}

/// What a dialog over a window holds: a form that answers once.
pub trait Sheet {
    /// What it answers.
    type Answer;

    /// The size it is drawn at, in physical pixels.
    fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32);

    /// Draw it.
    fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme);

    /// Take `event` at `at_ns`: its answer, once it has one, and what it
    /// redrew in `damage`.
    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Self::Answer>;
}

impl Sheet for Assistant {
    type Answer = Answer;

    fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32) {
        Assistant::extent(self, scale, theme)
    }

    fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme) {
        Assistant::render(self, surface, scale, theme);
    }

    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Answer> {
        Assistant::on_input(self, event, at_ns, looks, damage)
    }
}

impl<K: Kind> Sheet for Adding<K> {
    type Answer = Asked<K>;

    fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32) {
        Self::extent(self, scale, theme)
    }

    fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme) {
        Self::render(self, surface, scale, theme);
    }

    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Self::Answer> {
        Self::on_input(self, event, at_ns, looks, damage)
    }
}

/// What a delivered event did to a dialog.
pub enum SheetEvent<A> {
    /// Nothing further.
    Nothing,
    /// It was dismissed.
    Closed,
    /// It answered.
    Answered(A),
}

/// A dialog window: its pane, the form it shows, what changed since it was
/// last painted, and what it owes. It is painted once a turn as it presents.
pub struct SheetWindow<S> {
    pane: WindowPane,
    surface: Surface,
    owed: Owed,
    sheet: S,
    damage: Region,
}

impl<S: Sheet> SheetWindow<S> {
    /// Open `sheet` titled `title` as an owner-modal dialog over window
    /// `owner`.
    ///
    /// # Errors
    ///
    /// Why it could not be opened, as the user is told.
    pub fn open(
        client: &mut Client,
        (owner, endpoint): (u64, u64),
        looks: (Scale, &Theme),
        sheet: S,
        title: &str,
    ) -> Result<Self, String> {
        let (scale, theme) = looks;
        let (width, height) = sheet.extent(scale, theme);
        let mode = app::mode_for(width, height);
        let surface = Surface::new(mode.width_px, mode.height_px)
            .ok_or_else(|| String::from("there is not enough memory to draw it"))?;
        let pane = WindowPane::open_dialog(
            client,
            owner,
            endpoint,
            &mode,
            DialogModality::OwnerModal,
            title,
        )
        .map_err(|err| format!("{err}"))?;
        let damage = whole(&pane);
        Ok(Self {
            pane,
            surface,
            owed: Owed::new(),
            sheet,
            damage,
        })
    }

    /// The window's id.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.pane.id()
    }

    /// The form shown.
    pub const fn sheet(&self) -> &S {
        &self.sheet
    }

    /// Change the form shown through `change`, what it redrew owed; a form
    /// whose extent the change moved is sized again and owed whole.
    pub fn change(
        &mut self,
        client: &mut Client,
        looks: (Scale, &Theme),
        change: impl FnOnce(&mut S, &mut Region),
    ) {
        let mut damage = Region::new();
        change(&mut self.sheet, &mut damage);
        self.redrew(client, looks, &damage);
    }

    /// Take a delivered `event`: what it did. A form whose extent the event
    /// changed is sized again and owed whole.
    pub fn event(
        &mut self,
        client: &mut Client,
        event: &WindowEvent,
        looks: (Scale, &Theme),
    ) -> SheetEvent<S::Answer> {
        let mut answer = None;
        let mut damage = Region::new();
        match *event {
            WindowEvent::CloseRequested { .. } => return SheetEvent::Closed,
            WindowEvent::ContentReleased { .. } => self.pane.release_frames(),
            WindowEvent::RedrawRequested { .. } => self.owed.owe_whole(),
            // A size deferred behind an earlier resize is asked again.
            WindowEvent::Resized { .. } => {
                if self.refit(client, looks) {
                    self.damage = whole(&self.pane);
                }
            }
            _ => {
                let at_ns = event_time(event);
                let sheet = &mut self.sheet;
                inputs(event, |input| {
                    answer = answer
                        .take()
                        .or(sheet.on_input(input, at_ns, looks, &mut damage));
                });
            }
        }
        self.redrew(client, looks, &damage);
        answer.map_or(SheetEvent::Nothing, SheetEvent::Answered)
    }

    /// `damage` the form redrew, owed; all of it where the form's extent
    /// moved.
    fn redrew(&mut self, client: &mut Client, looks: (Scale, &Theme), damage: &Region) {
        if damage.is_empty() {
            return;
        }
        if self.refit(client, looks) {
            self.damage = whole(&self.pane);
        } else {
            self.damage.add_region(damage);
        }
    }

    /// Paint what changed, and present what the dialog owes.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the present.
    pub fn present(&mut self, client: &mut Client, looks: (Scale, &Theme)) -> Result<(), Errno> {
        if client.is_hidden(self.pane.id()) {
            return Ok(());
        }
        let ((scale, theme), sheet) = (looks, &self.sheet);
        repaint_once(
            &self.pane,
            &mut self.surface,
            &mut self.owed,
            &self.damage,
            |surface| {
                sheet.render(surface, scale, theme);
            },
        );
        self.damage.clear();
        present(&mut self.pane, &self.surface, &mut self.owed, client)
    }

    /// Present what the dialog drew while both its frames were the desktop's.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the present.
    pub fn present_deferred(&mut self, client: &mut Client) -> Result<(), Errno> {
        self.pane.present_deferred(client, &self.surface)
    }

    /// The desktop's look or scale moved: the dialog sized again and owed
    /// whole, its colours being the look's whatever its size.
    pub fn relook(&mut self, client: &mut Client, looks: (Scale, &Theme)) {
        self.refit(client, looks);
        self.damage = whole(&self.pane);
    }

    /// Size the window to the form's extent, answering whether it took a new
    /// size, which is drawn whole.
    fn refit(&mut self, client: &mut Client, (scale, theme): (Scale, &Theme)) -> bool {
        let (width, height) = self.sheet.extent(scale, theme);
        let mode = app::mode_for(width, height);
        self.pane.resize_with(client, &mode, &mut self.surface) == Fitted::Adopted
    }

    /// Close the dialog.
    pub fn close(self, client: &mut Client) {
        let _ = self.pane.close(client);
    }
}

/// What a desktop's refusal was to a debugger window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Its own create's: it never existed, for its owner to let go.
    Window,
    /// Its dialog's create's: the dialog let go, and why said.
    Dialog,
    /// Of neither.
    Other,
}

/// What a delivered event asks of a debugger window's owner.
pub enum DebugEvent<M: Machine> {
    /// Nothing further.
    Nothing,
    /// The window was closed.
    Closed,
    /// What the debugger asks of its machine.
    Ask(Ask<M>),
}

/// An emulator's debugger window: its pane, the debugger it shows, the
/// breakpoint dialog over it while one is open, and what changed since it
/// was last painted, painted once a turn as it presents.
pub struct DebugWindow<M: Machine, const LOWER: usize> {
    pane: WindowPane,
    /// The endpoint the window's events, and its dialog's, are sent to.
    endpoint: u64,
    surface: Surface,
    owed: Owed,
    debugger: Debugger<M, LOWER>,
    adding: Option<SheetWindow<Adding<M::Kind>>>,
    damage: Region,
}

impl<M: Machine, const LOWER: usize> DebugWindow<M, LOWER> {
    /// Open the debugger of `machine`, laid out as `shape`, for the machine
    /// named `name` on `desktop` in `looks`: `size` logical pixels large and
    /// resizable down to `least`.
    ///
    /// # Errors
    ///
    /// Why it could not be opened, as the user is told.
    pub fn open(
        client: &mut Client,
        (endpoint, desktop, looks): (u64, &Desktop, (Scale, &Theme)),
        name: &str,
        (size, least): ((u32, u32), (u32, u32)),
        (machine, shape): (M, Shape<LOWER>),
    ) -> Result<Self, String> {
        let (width, height) = desktop.window_size(size.0, size.1);
        let least = desktop.window_size(least.0, least.1);
        let mode = app::mode_for(width, height);
        let surface = Surface::new(mode.width_px, mode.height_px)
            .ok_or_else(|| String::from("there is not enough memory to draw it"))?;
        let sizing = WindowSizing::Resizable {
            min_width_px: least.0,
            min_height_px: least.1,
            max_width_px: 0,
            max_height_px: 0,
        };
        let title = crate::title::debugger_title(name);
        let pane = WindowPane::open(client, endpoint, &mode, &title, sizing)
            .map_err(|err| format!("{err}"))?;
        let damage = whole(&pane);
        let debugger = Debugger::new(machine, shape, (mode.width_px, mode.height_px), looks);
        Ok(Self {
            pane,
            endpoint,
            surface,
            owed: Owed::new(),
            debugger,
            adding: None,
            damage,
        })
    }

    /// The window's id.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.pane.id()
    }

    /// Whether `window` is the window or its dialog.
    #[must_use]
    pub fn owns(&self, window: u64) -> bool {
        window == self.pane.id()
            || self
                .adding
                .as_ref()
                .is_some_and(|adding| adding.id() == window)
    }

    /// The machine stopped, `reason` why: the look it asks.
    pub fn stopped(&mut self, reason: M::Reason, registers: M::Registers) -> Option<Ask<M>> {
        self.debugger.stopped(reason, registers, &mut self.damage)
    }

    /// The machine runs again with no stop to report.
    pub fn runs(&mut self) {
        self.debugger.runs(&mut self.damage);
    }

    /// A look's answer, shown: the look wanted meanwhile.
    pub fn seen(&mut self, answer: &M::Answer<'_>) -> Option<Ask<M>> {
        self.debugger.seen(answer, &mut self.damage)
    }

    /// The machine would not take `ask`: undone in the window, and why said.
    pub fn refused(&mut self, ask: Ask<M>) {
        self.debugger.refused(ask, &mut self.damage);
    }

    /// Take a delivered event of the window or its dialog: what it asks.
    pub fn event(
        &mut self,
        client: &mut Client,
        event: &WindowEvent,
        looks: (Scale, &Theme),
    ) -> DebugEvent<M> {
        let Some(window) = event.window_id() else {
            return DebugEvent::Nothing;
        };
        if window != self.pane.id() {
            return self.adding_event(client, event, looks);
        }
        let asked = match *event {
            WindowEvent::CloseRequested { .. } => return DebugEvent::Closed,
            WindowEvent::Resized {
                width_px,
                height_px,
                ..
            } => {
                let mode = app::mode_for(width_px, height_px);
                let fitted = self.pane.resize_with(client, &mode, &mut self.surface);
                if fitted != Fitted::Adopted {
                    return DebugEvent::Nothing;
                }
                self.damage = whole(&self.pane);
                self.debugger.resize((mode.width_px, mode.height_px), looks)
            }
            WindowEvent::ContentReleased { .. } => {
                self.pane.release_frames();
                None
            }
            WindowEvent::RedrawRequested { .. } => {
                self.owed.owe_whole();
                None
            }
            _ => {
                let at_ns = event_time(event);
                let (debugger, damage) = (&mut self.debugger, &mut self.damage);
                // A delivered event is one press, key or turn at most, beside
                // the pointer's motion, which asks nothing: one reply.
                let mut replied = None;
                inputs(event, |input| {
                    replied = replied
                        .take()
                        .or_else(|| debugger.on_input(input, at_ns, looks, damage));
                });
                match replied {
                    Some(Reply::Ask(ask)) => Some(ask),
                    Some(Reply::AddBreakpoint) => {
                        self.open_adding(client, looks);
                        None
                    }
                    None => None,
                }
            }
        };
        asked.map_or(DebugEvent::Nothing, DebugEvent::Ask)
    }

    fn adding_event(
        &mut self,
        client: &mut Client,
        event: &WindowEvent,
        looks: (Scale, &Theme),
    ) -> DebugEvent<M> {
        let Some(adding) = self.adding.as_mut() else {
            return DebugEvent::Nothing;
        };
        let (kind, at, detail) = match adding.event(client, event, looks) {
            SheetEvent::Nothing => return DebugEvent::Nothing,
            SheetEvent::Closed | SheetEvent::Answered(Asked::Cancel) => {
                self.close_adding(client);
                return DebugEvent::Nothing;
            }
            SheetEvent::Answered(Asked::Add(kind, at, detail)) => (kind, at, detail),
        };
        match M::entry(kind, &at, &detail, self.debugger.registers()) {
            Ok(entry) => {
                self.close_adding(client);
                self.debugger
                    .add(entry, &mut self.damage)
                    .map_or(DebugEvent::Nothing, DebugEvent::Ask)
            }
            Err(why) => {
                adding.change(client, looks, |form, damage| {
                    form.refuse(why, looks, damage);
                });
                DebugEvent::Nothing
            }
        }
    }

    /// The breakpoint dialog opened over the window, unless it is open; why
    /// not said in the status line.
    fn open_adding(&mut self, client: &mut Client, looks: (Scale, &Theme)) {
        if self.adding.is_some() {
            return;
        }
        let owner = (self.pane.id(), self.endpoint);
        let opened = Adding::new(M::MOST_TYPED)
            .ok_or_else(|| String::from("there are no breakpoint kinds to offer"))
            .and_then(|form| SheetWindow::open(client, owner, looks, form, ADDING));
        match opened {
            Ok(adding) => self.adding = Some(adding),
            Err(why) => self.debugger.notify(
                format!("The breakpoint dialog could not open: {why}"),
                &mut self.damage,
            ),
        }
    }

    fn close_adding(&mut self, client: &mut Client) {
        if let Some(adding) = self.adding.take() {
            adding.close(client);
        }
    }

    /// The breakpoint dialog lost, `why` said in the status line: the
    /// debugger stays.
    fn lose_adding(&mut self, client: &mut Client, why: &dyn core::fmt::Display) {
        self.close_adding(client);
        let said = format!("The breakpoint dialog was lost: {why}");
        self.debugger.notify(said, &mut self.damage);
    }

    /// What the desktop's refusal `refused` was to the window. A dialog
    /// that never existed is let go here, and why said.
    pub fn desktop_refused(&mut self, refused: &Refused) -> Refusal {
        if refused_create(refused, self.pane.id()) {
            return Refusal::Window;
        }
        if !self
            .adding
            .as_ref()
            .is_some_and(|adding| refused_create(refused, adding.id()))
        {
            return Refusal::Other;
        }
        self.adding = None;
        let said = format!(
            "The breakpoint dialog could not open: the desktop refused it ({})",
            refused.errno
        );
        self.debugger.notify(said, &mut self.damage);
        Refusal::Dialog
    }

    /// Present what the dialog owes, then paint what changed, each part of
    /// the window once, and present what the window owes. A dialog whose
    /// present fails is lost, and why said; the debugger's own failure is
    /// its owner's to answer.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the window's present.
    pub fn present(&mut self, client: &mut Client, looks: (Scale, &Theme)) -> Result<(), Errno> {
        let dialog = self
            .adding
            .as_mut()
            .map_or(Ok(()), |adding| adding.present(client, looks));
        if let Err(err) = dialog {
            self.lose_adding(client, &err);
        }
        if client.is_hidden(self.pane.id()) {
            return Ok(());
        }
        if !self.damage.is_empty() {
            self.debugger
                .paint(&mut self.surface, &mut self.damage, looks);
            self.owed
                .owe(self.pane.mode(), Repaint::Reported, &self.damage);
            self.damage.clear();
        }
        present(&mut self.pane, &self.surface, &mut self.owed, client)
    }

    /// Present what window `window`, the debugger's or its dialog's, drew
    /// while both its frames were the desktop's; a dialog whose present fails
    /// is lost, and why said, to be painted at the next present.
    ///
    /// # Errors
    ///
    /// The desktop's refusal of the window's present.
    pub fn frame_returned(&mut self, client: &mut Client, window: u64) -> Result<(), Errno> {
        if window == self.pane.id() {
            return self.pane.present_deferred(client, &self.surface);
        }
        let failed = match self.adding.as_mut() {
            Some(adding) if adding.id() == window => adding.present_deferred(client).err(),
            _ => None,
        };
        if let Some(err) = failed {
            self.lose_adding(client, &err);
        }
        Ok(())
    }

    /// The desktop's look or scale moved: the window and its dialog owed
    /// whole, and a look where the window reads more or less than it did.
    pub fn relook(&mut self, client: &mut Client, looks: (Scale, &Theme)) -> Option<Ask<M>> {
        self.damage = whole(&self.pane);
        if let Some(adding) = self.adding.as_mut() {
            adding.relook(client, looks);
        }
        self.debugger.relook(looks)
    }

    /// Close the window and its dialog.
    pub fn close(self, client: &mut Client) {
        if let Some(adding) = self.adding {
            adding.close(client);
        }
        let _ = self.pane.close(client);
    }
}
