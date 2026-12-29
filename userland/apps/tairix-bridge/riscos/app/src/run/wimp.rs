//! A Wimp window (`plans/RISCOS-EMULATOR.md` §9.3): a TAIRiX window showing
//! its surface's pixels one to one as the worker sends them, titled as its
//! task titles it, the caret drawn over them; the user's resizes and closes
//! asked of its task as RISC OS asks them, the task's answer what the window
//! then shows; and the pointer, the keys typed and the keyboard's coming and
//! going given the desktop.

use alloc::format;
use alloc::string::String;

use tairix_abi::driver::display::MAX_DAMAGE_RECTS;
use tairix_abi::window_ipc::{
    AttachedOn, KeyboardMode, PointerAction, ScrollAxis, ScrollBars, ScrollRequest, WindowEvent,
    WindowFurniture, WindowSizeState, WindowSizing,
};
use tairix_abi::Errno;
use tairix_display::fitted_damage;
use tairix_geometry::{to_i32, Point, Rect, Region, Scale};
use tairix_machines::title::fitted;
use tairix_raster::{Pixel, Surface};
use tairix_riscos_app::asks::{Asks, Change, Opening};
use tairix_riscos_app::caret::Mark;
use tairix_riscos_app::frame::{self, Scroll, Scrolling};
use tairix_riscos_app::input::{wimp_code, ButtonOrder, Held};
use tairix_riscos_app::nested::NestedFrame;
use tairix_riscos_app::panes::Stood;
use tairix_riscos_app::placing;
use tairix_riscos_app::screen::{drawn, opaque};
use tairix_riscos_app::stacking::{Placed, Restacker};
use tairix_riscos_app::tasks::shown;
use tairix_riscos_kernel::desktop::wimp::handle;
use tairix_riscos_kernel::desktop::wimp::window::{is_backdrop, ADJUST};
use tairix_riscos_kernel::desktop::{Asked, Caret, DesktopScreen};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_session::protocol::{Nested, WindowShown};
use tairix_theme::Theme;
use tairix_window::app::{self, Fitted, WindowPane};
use tairix_window::pointer_input_events;

use crate::front::Client;
use tairix_riscos_app::APP_NAME;

/// The least a resizable window shrinks to, in pixels.
const LEAST: u32 = 32;
/// What shows of a window until its task's rows come, as `&RRGGBB`: the grey
/// RISC OS draws windows on as a rule.
const UNDRAWN: u32 = 0x00DD_DDDD;

/// A picture of `width` by `height` pixels whose rows have yet to come, for a
/// window opened as `opened`.
fn undrawn(opened: Opened, width: u32, height: u32) -> Option<Surface> {
    let blank = match opened {
        Opened::OnDesktop { .. } => Pixel::TRANSPARENT,
        Opened::Own | Opened::Pane { .. } => opaque(UNDRAWN),
    };
    Surface::filled(width, height, blank)
}

/// A window as its task last opened it.
struct Told {
    visible: [i32; 4],
    scroll: [i32; 2],
    extent: [i32; 4],
    least: [i32; 2],
    furniture: u32,
    bordered: bool,
    pixels: [u32; 2],
    in_front: u32,
    caret: Option<Caret>,
    title: String,
}

impl Told {
    fn of(shown: &WindowShown<'_>) -> Self {
        Self {
            visible: shown.visible,
            scroll: shown.scroll,
            extent: shown.extent,
            least: shown.least,
            furniture: shown.furniture,
            bordered: shown.bordered,
            pixels: shown.pixels,
            in_front: shown.in_front,
            caret: shown.caret,
            title: shown_title(shown.title),
        }
    }

    /// How its task has it opened.
    const fn stands(&self) -> Opening {
        Opening::of(self.visible, self.scroll, self.in_front)
    }

    /// Where its caret is drawn in the window.
    fn caret_mark(&self) -> Option<Mark> {
        Mark::of(self.caret?, self.visible, self.unit())
    }

    /// The OS units a pixel is across: one of those a desktop's eigen factors
    /// give.
    fn unit(&self) -> i32 {
        let across = self.visible[2].saturating_sub(self.visible[0]);
        (across / to_i32(self.pixels[0]).max(1)).clamp(1, 1 << DesktopScreen::EIG_MOST)
    }

    /// Its scrolling, scrolled to `scroll`.
    fn scrolling(&self, scroll: [i32; 2]) -> Scrolling {
        Scrolling {
            extent: self.extent,
            scroll,
            furniture: self.furniture,
            unit: self.unit(),
        }
    }

    /// How the desktop may size it: from its least to its extent, or to what
    /// it shows beyond that, where it has a resize icon; else as it is.
    fn sizing(&self) -> WindowSizing {
        if self.furniture & ADJUST == 0 {
            return WindowSizing::Fixed;
        }
        let unit = self.unit();
        let pixels = |units: i32| {
            let whole = units.saturating_add(unit - 1) / unit;
            u32::try_from(whole).unwrap_or(0).max(LEAST)
        };
        let [least_width, least_height] = self.least.map(pixels);
        let [width, height] = [(0, 2), (1, 3)].map(|(low, high)| {
            let span = |edges: [i32; 4]| edges[high].saturating_sub(edges[low]);
            pixels(span(self.extent).max(span(self.visible)))
        });
        WindowSizing::Resizable {
            min_width_px: least_width,
            min_height_px: least_height,
            max_width_px: width.max(least_width),
            max_height_px: height.max(least_height),
        }
    }
}

/// A window as the worker told it, held until it is shown.
pub struct Shown {
    visible: [i32; 4],
    scroll: [i32; 2],
    extent: [i32; 4],
    least: [i32; 2],
    furniture: u32,
    bordered: bool,
    title: alloc::vec::Vec<u8>,
    pixels: [u32; 2],
    in_front: u32,
    caret: Option<Caret>,
    answered: u32,
    nested: alloc::vec::Vec<u8>,
}

impl Shown {
    /// A copy of `shown`: none where there is no room for its title.
    pub fn of(shown: &WindowShown<'_>) -> Option<Self> {
        Some(Self {
            visible: shown.visible,
            scroll: shown.scroll,
            extent: shown.extent,
            least: shown.least,
            furniture: shown.furniture,
            bordered: shown.bordered,
            title: tairix_util::fallible::copied(shown.title)?,
            pixels: shown.pixels,
            in_front: shown.in_front,
            caret: shown.caret,
            answered: shown.answered,
            nested: tairix_util::fallible::copied(shown.nested.bytes())?,
        })
    }

    /// Where its task opened it, in OS units.
    pub const fn visible(&self) -> [i32; 4] {
        self.visible
    }

    /// Whether it is a backdrop, shown as what is drawn on it.
    pub const fn is_backdrop(&self) -> bool {
        is_backdrop(self.furniture)
    }

    /// It as the panes are worked out from, window `handle`.
    pub const fn stood(&self, handle: u32) -> Stood {
        Stood {
            handle,
            in_front: self.in_front,
            furniture: self.furniture,
            bordered: self.bordered,
        }
    }

    /// It as the protocol tells it.
    pub fn as_shown(&self) -> WindowShown<'_> {
        WindowShown {
            visible: self.visible,
            scroll: self.scroll,
            extent: self.extent,
            least: self.least,
            furniture: self.furniture,
            bordered: self.bordered,
            title: &self.title,
            pixels: self.pixels,
            in_front: self.in_front,
            caret: self.caret,
            answered: self.answered,
            nested: Nested::of(&self.nested).unwrap_or_default(),
        }
    }
}

/// A title as the desktop shows it, a window with none named for its kind.
fn shown_title(title: &[u8]) -> String {
    if title.is_empty() {
        String::from("RISC OS window")
    } else {
        shown(title)
    }
}

/// What a pointer event over a window's picture is to the windows nested in
/// it.
enum Furnished {
    /// Not their furniture's: it reaches the Wimp.
    Passed,
    /// Their furniture's, asking this of a task, if anything.
    Taken(Option<Asked>),
}

/// How a Wimp window is opened on the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// A window of its own.
    Own,
    /// A pane of Wimp window `parent`, attached to the desktop's window
    /// `attached`, its client `offset` pixels from the parent's, framed with
    /// the rim where `framed`.
    Pane {
        /// The Wimp window it is a pane of.
        parent: u32,
        /// The desktop's id of the window it is attached to.
        attached: u64,
        /// Where its client stands from its parent's.
        offset: (i32, i32),
        /// Whether it is framed.
        framed: bool,
    },
    /// What is drawn on a backdrop, on the desktop itself behind every
    /// window, `offset` pixels across and down the work area.
    OnDesktop {
        /// Where it stands.
        offset: (i32, i32),
    },
}

impl Opened {
    /// What is drawn on the backdrop at `visible` of `screen`.
    pub fn on_desktop(visible: [i32; 4], screen: DesktopScreen) -> Self {
        Self::OnDesktop {
            offset: placing::place(placing::corner(visible), screen),
        }
    }

    /// What it is attached to and where from there, for one that is.
    const fn attached(self) -> Option<(AttachedOn, (i32, i32))> {
        match self {
            Self::Own => None,
            Self::Pane {
                attached, offset, ..
            } => Some((AttachedOn::Window(attached), offset)),
            Self::OnDesktop { offset } => Some((AttachedOn::Desktop, offset)),
        }
    }

    /// Whether the window manager draws its scroll bars: a window of its own
    /// or a framed pane.
    const fn scrolls(self) -> bool {
        matches!(self, Self::Own | Self::Pane { framed: true, .. })
    }
}

/// Why the desktop's window is not brought to where its task has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kept {
    /// The user has hold of it.
    grabbed: bool,
    /// It fills the screen.
    fills: bool,
    /// How the desktop last answered a move.
    refusal: Refusal,
}

/// How the desktop refuses to move a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Refusal {
    /// It has not.
    #[default]
    None,
    /// Until it is next heard from about the window.
    UntilHeard,
    /// For good: it never placed the window for its task.
    ForGood,
}

/// One Wimp window.
pub struct WimpWindow {
    pane: WindowPane,
    /// How it is opened on the desktop.
    opened: Opened,
    /// What the window shows: the surface's pixels as sent, at the window's
    /// size.
    picture: Surface,
    damage: Region,
    told: Told,
    /// Its handle in the Wimp.
    handle: u32,
    held: Held,
    /// Where the caret is drawn, and the picture's pixels under it.
    caret: Option<Mark>,
    under: alloc::vec::Vec<Pixel>,
    /// Where on the virtual screen the desktop has its visible area's top
    /// left corner.
    placed: [i32; 2],
    /// The OS units a pixel of the desktop's is across.
    unit: i32,
    /// The size the desktop has its client at, in pixels.
    client: (u32, u32),
    /// What keeps it where the desktop has it.
    kept: Kept,
    /// Where its task had it when the desktop's window was last to be brought
    /// there, which is as near as the desktop will have it.
    followed: Option<[i32; 2]>,
    /// What its task is asked, one opening at a time.
    asks: Asks,
    /// How many of the front end's windows the desktop last said stand in
    /// front of it.
    depth: Option<u32>,
    /// Who last put it somewhere in the stack the other is yet to follow.
    restacked: Option<Restacker>,
    /// Its task put it somewhere in the stack since that was last looked at.
    reordered: bool,
    /// The scroll bars last declared for it.
    bars: ScrollBars,
    /// What of its frame it was last declared to have.
    furniture: WindowFurniture,
    /// The furniture of the windows nested in it, drawn over its picture.
    nested: alloc::vec::Vec<NestedFrame>,
    /// Where that furniture is owed drawn again at the next paint.
    nested_owed: Region,
    /// Lent to the desktop's menu chain as a dialogue box, which places it:
    /// where its task opens it is not followed.
    lent: bool,
}

impl WimpWindow {
    /// The window `shown` of `context`'s task opened on the desktop as
    /// `opened` says.
    ///
    /// # Errors
    ///
    /// Why the window or its picture could not be made.
    pub fn open(
        client: &mut Client,
        endpoint: u64,
        (handle, shown): (u32, &WindowShown<'_>),
        (opened, screen): (Opened, DesktopScreen),
        looks: (Scale, &Theme),
    ) -> Result<Self, String> {
        let told = Told::of(shown);
        let [width, height] = told.pixels;
        let picture = undrawn(opened, width, height).ok_or("no memory for its window")?;
        let (pane, bars, furniture) =
            Self::desktop_window(client, endpoint, &told, (opened, screen))?;
        let mut window = Self {
            pane,
            opened,
            picture,
            damage: Region::with_budget(MAX_DAMAGE_RECTS),
            asks: Asks::new(shown.answered, told.stands()),
            told,
            bars,
            furniture,
            handle,
            held: Held::default(),
            caret: None,
            under: alloc::vec::Vec::new(),
            placed: placing::corner(shown.visible),
            unit: placing::unit(screen),
            client: (width, height),
            kept: Kept::default(),
            followed: None,
            depth: None,
            restacked: Some(Restacker::Task),
            reordered: false,
            nested: alloc::vec::Vec::new(),
            nested_owed: Region::with_budget(MAX_DAMAGE_RECTS),
            lent: false,
        };
        window.restate_nested(shown.nested, looks);
        Ok(window)
    }

    /// The furniture of the windows nested in it as `nested` tells it, a
    /// press one holds kept, drawn again over its picture.
    fn restate_nested(&mut self, nested: Nested<'_>, looks: (Scale, &Theme)) {
        let (top, unit) = (self.told.visible, self.told.unit());
        let mut frames = alloc::vec::Vec::new();
        if frames.try_reserve_exact(nested.iter().count()).is_err() {
            return;
        }
        for child in nested.iter() {
            let kept = self
                .nested
                .iter()
                .position(|frame| frame.handle() == child.handle)
                .map(|at| self.nested.swap_remove(at));
            let frame = match kept {
                Some(mut frame) => frame
                    .restate(&child, top, unit, looks)
                    .map(|changed| (frame, changed)),
                None => NestedFrame::new(&child, top, unit, looks).map(|frame| (frame, true)),
            };
            if let Some((frame, changed)) = frame {
                if changed {
                    self.nested_owed.add(frame.outer());
                }
                frames.push(frame);
            }
        }
        // The ground of a window no longer nested is the worker's to repaint.
        self.nested = frames;
    }

    /// The furniture of the windows nested in it drawn within `rows` of its
    /// picture.
    fn draw_nested(&mut self, rows: core::ops::Range<i32>, looks: (Scale, &Theme)) {
        for frame in &mut self.nested {
            if let Some(reach) = frame.draw(&mut self.picture, rows.clone(), looks) {
                self.damage.add(reach);
            }
        }
    }

    /// What `action` at `at` in its picture is to the windows nested in it.
    fn nested_pointer(
        &mut self,
        at: Point,
        action: PointerAction,
        looks: (Scale, &Theme),
    ) -> Furnished {
        if self.nested.is_empty() {
            return Furnished::Passed;
        }
        let pressed = matches!(action, PointerAction::Pressed(_));
        let target = self.nested.iter().position(NestedFrame::holds).or_else(|| {
            pressed
                .then(|| self.nested.iter().position(|frame| frame.shows(at)))
                .flatten()
        });
        let mut damage = Region::new();
        let mut asked = None;
        for event in pointer_input_events(action, at) {
            if let Some(frame) = target.and_then(|index| self.nested.get_mut(index)) {
                asked = asked.or(frame.pointer(&event, looks, &mut damage));
            } else if matches!(event, tairix_input::InputEvent::PointerMoved { .. }) {
                for frame in &mut self.nested {
                    let _ = frame.pointer(&event, looks, &mut damage);
                }
            }
        }
        self.owe_nested(&damage);
        match target {
            Some(_) => Furnished::Taken(asked),
            None => Furnished::Passed,
        }
    }

    /// The furniture of its nested windows owed drawn again where `damage`
    /// says it looks different.
    fn owe_nested(&mut self, damage: &Region) {
        for &rect in damage.rects() {
            self.nested_owed.add(rect);
        }
    }

    /// A held step of a nested window's bars repeated where one is due at
    /// `now`: what it asks of its task.
    pub fn repeat(&mut self, now: u64, looks: (Scale, &Theme)) -> Option<Asked> {
        let mut damage = Region::new();
        let mut asked = None;
        for frame in &mut self.nested {
            asked = asked.or(frame.repeat(now, looks, &mut damage));
        }
        self.owe_nested(&damage);
        asked
    }

    /// When a held step of a nested window's bars repeats next, if one
    /// would.
    pub fn repeat_due(&mut self, now: u64) -> Option<u64> {
        self.nested
            .iter_mut()
            .filter_map(|frame| frame.repeat_deadline(now))
            .min()
    }

    /// The desktop's window for `told` opened as `opened`, with the scroll
    /// bars and furniture declared for it: one of its own where its task put
    /// it on `screen`.
    fn desktop_window(
        client: &mut Client,
        endpoint: u64,
        told: &Told,
        (opened, screen): (Opened, DesktopScreen),
    ) -> Result<(WindowPane, ScrollBars, WindowFurniture), String> {
        let [width, height] = told.pixels;
        let mode = app::mode_for(width, height);
        let pane = match opened.attached() {
            None => WindowPane::open(client, endpoint, &mode, &fitted(&told.title), told.sizing()),
            Some((on, offset)) => {
                let framed = matches!(opened, Opened::Pane { framed: true, .. });
                WindowPane::open_attached(client, on, endpoint, &mode, (offset, framed))
            }
        }
        .map_err(|err| format!("its window could not be opened ({err})"))?;
        // One on the desktop never has the keyboard.
        if !matches!(opened, Opened::OnDesktop { .. }) {
            if let Err(err) = client.set_keyboard_mode(pane.id(), KeyboardMode::TextAndHeld) {
                app::report(
                    APP_NAME,
                    format_args!("a window is told no keys held ({err})"),
                );
            }
        }
        let bars = told.scrolling(told.scroll).bars();
        if opened.scrolls() && bars.vertical.or(bars.horizontal).is_some() {
            let _ = client.set_scroll_bars(pane.id(), bars);
        }
        let furniture = frame::furniture(told.furniture);
        if opened == Opened::Own && furniture != WindowFurniture::ALL {
            let _ = client.set_furniture(pane.id(), furniture);
        }
        // Once its frame is what it is to have, since that decides where in
        // it the client lies.
        if opened == Opened::Own {
            let (x, y) = placing::place(placing::corner(told.visible), screen);
            let _ = client.place_window(pane.id(), x, y);
        }
        Ok((pane, bars, furniture))
    }

    /// The window opened on the desktop again as `opened`, its picture shown
    /// whole; the window it had closed first where `closing`, as it is unless
    /// its parent's closing took it.
    ///
    /// # Errors
    ///
    /// Why the desktop's window could not be made; the window is then shown
    /// nowhere until it is opened again.
    pub fn reopen(
        &mut self,
        client: &mut Client,
        endpoint: u64,
        (opened, screen): (Opened, DesktopScreen),
        closing: bool,
    ) -> Result<(), String> {
        if closing {
            let _ = client.close(self.pane.id());
        }
        let (pane, bars, furniture) =
            Self::desktop_window(client, endpoint, &self.told, (opened, screen))?;
        let [width, height] = self.told.pixels;
        self.pane = pane;
        self.placed = placing::corner(self.told.visible);
        self.unit = placing::unit(screen);
        self.client = (width, height);
        self.kept = Kept::default();
        self.followed = None;
        self.opened = opened;
        self.bars = bars;
        self.furniture = furniture;
        self.depth = None;
        self.restacked = Some(Restacker::Task);
        self.damage_all();
        Ok(())
    }

    /// How it is opened on the desktop.
    pub const fn opened(&self) -> Opened {
        self.opened
    }

    /// It as the panes are worked out from.
    pub const fn stood(&self) -> Stood {
        Stood {
            handle: self.handle,
            in_front: self.told.in_front,
            furniture: self.told.furniture,
            bordered: self.told.bordered,
        }
    }

    /// Where it stands on the virtual screen as its task last opened it, and
    /// the OS units a pixel is across.
    pub fn visible(&self) -> ([i32; 4], i32) {
        (self.told.visible, self.told.unit())
    }

    /// Its client put `offset` pixels from what it is attached to, where it
    /// is attached and stands anywhere else.
    pub fn place(&mut self, client: &mut Client, offset: (i32, i32)) {
        let (Opened::Pane { offset: at, .. } | Opened::OnDesktop { offset: at }) = &mut self.opened
        else {
            return;
        };
        if *at != offset {
            *at = offset;
            let _ = client.place_attached(self.pane.id(), offset.0, offset.1);
        }
    }

    /// Its parent moved `dx` across and `dy` down in pixels, taking it along.
    pub fn carried(&mut self, by: (i32, i32)) {
        let corner = placing::shifted(self.asks.aim().corner, by, self.unit);
        self.asks.carried(corner);
    }

    /// The desktop's id of the window.
    pub const fn id(&self) -> u64 {
        self.pane.id()
    }

    /// The bytes of the front end its picture holds.
    pub fn footprint(&self) -> u64 {
        u64::from(self.picture.width()) * u64::from(self.picture.height()) * 4
    }

    /// The window closed.
    pub fn close(self, client: &mut Client) {
        let _ = client.close(self.pane.id());
    }

    /// The window as its task now opens it: its title and sizing told the
    /// desktop where they changed. What its task is to be asked next, where
    /// the user moved on before it answered.
    pub fn told(
        &mut self,
        client: &mut Client,
        shown: &WindowShown<'_>,
        looks: (Scale, &Theme),
    ) -> Option<Asked> {
        let told = Told::of(shown);
        let own = self.opened == Opened::Own;
        if own && told.title != self.told.title {
            if let Err(err) = client.set_title(self.id(), &fitted(&told.title)) {
                app::report(
                    APP_NAME,
                    format_args!("a window could not be retitled ({err})"),
                );
            }
        }
        let sizing = told.sizing();
        if own && sizing != self.told.sizing() {
            let _ = client.set_sizing(self.id(), sizing);
        }
        self.reordered |= own && told.in_front != self.told.in_front;
        let bars = told.scrolling(told.scroll).bars();
        if self.opened.scrolls() && bars != self.bars {
            let _ = client.set_scroll_bars(self.id(), bars);
            self.bars = bars;
        }
        let furniture = frame::furniture(told.furniture);
        if own && furniture != self.furniture {
            let _ = client.set_furniture(self.id(), furniture);
            self.furniture = furniture;
        }
        self.told = told;
        self.fit(looks);
        let next = self.asks.answered(shown.answered, self.told.stands());
        // The desktop's own restack is followed first: it is what shows.
        if self.reordered && !self.asks.restacks() {
            self.reordered = false;
            self.restacked = self.restacked.or(Some(Restacker::Task));
        }
        let caret = self.told.caret_mark();
        if caret != self.caret {
            self.uncover();
            self.caret = caret;
            self.cover();
        }
        self.restate_nested(shown.nested, looks);
        next.map(|ask| self.opening(ask))
    }

    /// It lent to the desktop's menu chain, or no longer.
    pub const fn lend(&mut self, lent: bool) {
        self.lent = lent;
    }

    /// The desktop's window brought to where its task has it, once a place:
    /// the desktop puts it as near as it will have it, and what is drawn on a
    /// backdrop exactly there. A pane is placed from its parent instead, and
    /// one lent to a menu chain where the chain puts it.
    fn follow(&mut self, client: &mut Client) {
        let wanted = placing::corner(self.told.visible);
        if let Opened::OnDesktop { offset: (x, y) } = self.opened {
            let (dx, dy) = placing::distance(self.placed, wanted, self.unit);
            self.placed = wanted;
            self.place(client, (x.saturating_add(dx), y.saturating_add(dy)));
            return;
        }
        if self.opened != Opened::Own
            || self.lent
            || self.kept != Kept::default()
            || self.asks.moves()
            || self.followed == Some(wanted)
        {
            return;
        }
        let (dx, dy) = placing::distance(self.placed, wanted, self.unit);
        // One there is no room to post is made at a later paint.
        if (dx, dy) == (0, 0) || client.move_window(self.id(), dx, dy).is_ok() {
            self.placed = wanted;
            self.followed = Some(wanted);
        }
    }

    /// Its task to be asked to open it behind window `behind` or, for -1,
    /// frontmost: what to ask now, none while it has yet to answer the last.
    pub fn ask_open(&mut self, behind: u32) -> Option<Asked> {
        self.want(Change {
            behind: Some(behind),
            ..Change::default()
        })
    }

    /// `change` to be asked of its task, as [`Self::ask_open`] asks it.
    fn want(&mut self, change: Change) -> Option<Asked> {
        let ask = self.asks.want(change)?;
        Some(self.opening(ask))
    }

    /// Opening `opening`, numbered `serial`, asked of its task.
    const fn opening(&self, (serial, opening): (u32, Opening)) -> Asked {
        Asked::Open {
            window: self.handle,
            visible: opening.visible(),
            scroll: opening.scroll,
            behind: opening.behind,
            serial,
        }
    }

    /// What its scroll bar along `axis` asked of its task, as RISC OS asks
    /// it, from where it is to be scrolled to.
    fn scroll_asked(&mut self, axis: ScrollAxis, request: ScrollRequest) -> Option<Asked> {
        let aim = self.asks.aim();
        let scrolling = self.told.scrolling(aim.scroll);
        match scrolling.asked(aim.visible(), axis, request) {
            Scroll::Request { x, y } => Some(Asked::Scroll {
                window: self.handle,
                x,
                y,
            }),
            Scroll::Open(scroll) => self.want(Change {
                scroll: Some(scroll),
                ..Change::default()
            }),
        }
    }

    /// The desktop has it at `placed`, which its task is to be asked to open
    /// it at.
    fn stands_at(&mut self, placed: [i32; 2]) -> Option<Asked> {
        self.placed = placed;
        self.want(Change {
            corner: Some(placed),
            ..Change::default()
        })
    }

    /// The work area changed from `before` to `after` under it: its task to
    /// be asked to have it where it stands there. A pane follows its parent,
    /// and what is drawn on a backdrop stays from the foot of the screen,
    /// where its task has it.
    pub fn rescreened(
        &mut self,
        client: &mut Client,
        before: DesktopScreen,
        after: DesktopScreen,
    ) -> Option<Asked> {
        self.unit = placing::unit(after);
        match self.opened {
            Opened::Own => self.stands_at(placing::rescreened(self.placed, before, after)),
            Opened::Pane { .. } => None,
            Opened::OnDesktop { .. } => {
                self.place(client, placing::place(self.placed, after));
                self.damage_all();
                None
            }
        }
    }

    /// All of its picture to be presented again.
    fn damage_all(&mut self) {
        let (width, height) = (self.picture.width(), self.picture.height());
        self.damage.add(Rect::new(0, 0, width, height));
    }

    /// Its place in the stack as the front end follows it.
    pub const fn placed(&self) -> Placed {
        Placed {
            handle: self.handle,
            in_front: self.told.in_front,
            depth: self.depth,
            restacked: self.restacked,
        }
    }

    /// Its place in the stack followed.
    pub const fn followed(&mut self) {
        self.restacked = None;
    }

    /// The desktop refused, as `errno`, to move it `dx` across and `dy` down
    /// in pixels: the move taken back, to be made once it may be.
    pub fn move_refused(&mut self, errno: Errno, (dx, dy): (i32, i32)) {
        let back = (dx.saturating_neg(), dy.saturating_neg());
        self.placed = placing::shifted(self.placed, back, self.unit);
        self.followed = None;
        self.kept.refusal = if errno == Errno::PermissionDenied {
            Refusal::ForGood
        } else {
            Refusal::UntilHeard
        };
    }

    /// The desktop refused to restack it, so its task is to be asked to open
    /// it where it still stands.
    pub const fn restack_refused(&mut self) {
        self.restacked = Some(Restacker::Desktop);
    }

    /// The pixels under the caret put back.
    fn uncover(&mut self) {
        let Some(Mark { at, .. }) = self.caret else {
            return;
        };
        for ((index, ..), &pixel) in self.spots(at).zip(&self.under) {
            if let Some(target) = self.picture.pixels_mut().get_mut(index) {
                *target = pixel;
            }
        }
        self.damage.add(self.within(at));
    }

    /// The caret drawn, the pixels under it kept.
    fn cover(&mut self) {
        let Some(mark) = self.caret else {
            return;
        };
        let at = mark.at;
        let shown = self.within(at);
        self.under.clear();
        let Some(count) = (shown.width as usize).checked_mul(shown.height as usize) else {
            return;
        };
        if self.under.try_reserve_exact(count).is_err() {
            return;
        }
        for (index, column, row) in self.spots(at) {
            let Some(target) = self.picture.pixels_mut().get_mut(index) else {
                continue;
            };
            self.under.push(*target);
            *target = mark.over(*target, column, row);
        }
        self.damage.add(shown);
    }

    /// What of box `at` lies within the picture.
    fn within(&self, at: Rect) -> Rect {
        at.intersection(&Rect::new(
            0,
            0,
            self.picture.width(),
            self.picture.height(),
        ))
    }

    /// The picture's pixels the box `at` covers within it, row by row: each
    /// one's index, and its column and row in the box.
    fn spots(&self, at: Rect) -> impl Iterator<Item = (usize, i32, i32)> + use<> {
        let width = self.picture.width();
        let clipped = self.within(at);
        let (x0, y0) = (clipped.origin.x, clipped.origin.y);
        let (across, down) = (to_i32(clipped.width), to_i32(clipped.height));
        let (row, origin) = (to_i32(width), at.origin);
        (y0..y0 + down).flat_map(move |y| {
            (x0..x0 + across).map(move |x| {
                let index = usize::try_from(y * row + x).unwrap_or(usize::MAX);
                (index, x - origin.x, y - origin.y)
            })
        })
    }

    /// `pixels`, lines of `&RRGGBB` from line `first` of it, or `&AARRGGBB` of
    /// a backdrop, drawn where they fall in the window.
    pub fn damage(&mut self, first: u32, pixels: &[u8]) {
        // The caret is drawn over what arrives, never into what was sent.
        self.uncover();
        let caret = self.caret.take();
        let [across, _] = self.told.pixels;
        let row_bytes = across as usize * 4;
        let (width, height) = (self.picture.width(), self.picture.height());
        let shown = across.min(width) as usize;
        let pixel_of = match self.opened {
            Opened::OnDesktop { .. } => drawn,
            Opened::Own | Opened::Pane { .. } => opaque,
        };
        let mut lines = 0;
        for (row, line) in (first..).zip(pixels.chunks_exact(row_bytes.max(1))) {
            if row >= height {
                break;
            }
            let at = row as usize * width as usize;
            let Some(target) = self.picture.pixels_mut().get_mut(at..at + shown) else {
                break;
            };
            for (pixel, word) in target.iter_mut().zip(line.as_chunks::<4>().0) {
                *pixel = pixel_of(u32::from_le_bytes(*word));
            }
            lines += 1;
        }
        if lines > 0 {
            let rows = Rect::new(0, to_i32(first), width, lines);
            self.damage.add(rows);
            if !self.nested.is_empty() {
                self.nested_owed.add(rows);
            }
        }
        self.caret = caret;
        self.cover();
    }

    /// It and the furniture of its nested windows drawn again in the look
    /// `looks` gives.
    pub fn relook(&mut self, looks: (Scale, &Theme)) {
        for frame in &mut self.nested {
            frame.relook(looks);
            self.nested_owed.add(frame.outer());
        }
    }

    /// Its picture made the size its task now shows it at, what it showed
    /// kept until its task's rows come: every one does once its size changes,
    /// the caret and the nested furniture drawn over them as they do.
    fn fit(&mut self, looks: (Scale, &Theme)) {
        let [width, height] = self.told.pixels;
        let was = (self.picture.width(), self.picture.height());
        if was == (width, height) {
            return;
        }
        let Some(mut fitted) = undrawn(self.opened, width, height) else {
            return;
        };
        self.uncover();
        let shared = was.0.min(width) as usize;
        let rows = self.picture.pixels().chunks_exact(was.0.max(1) as usize);
        let fresh = fitted.pixels_mut().chunks_exact_mut(width.max(1) as usize);
        for (to, from) in fresh.zip(rows) {
            to[..shared].copy_from_slice(&from[..shared]);
        }
        self.picture = fitted;
        self.damage.clear();
        self.damage.add(Rect::new(0, 0, width, height));
        self.under.clear();
        self.caret = None;
        self.relook(looks);
    }

    /// Its frames made its picture's size, and the desktop's window with them
    /// unless its task has yet to answer the size the user gave it: false
    /// where they are not that size yet, to be presented by a later paint.
    fn framed(&mut self, client: &mut Client) -> bool {
        let size = (self.picture.width(), self.picture.height());
        let mode = app::mode_for(size.0, size.1);
        let interim = self.asks.sizes() && size != self.client;
        if *self.pane.mode() == mode && (interim || size == self.client) {
            return true;
        }
        let framed = self.pane.reframe(client, &mode, interim) == Fitted::Adopted;
        if framed {
            if !interim {
                self.client = size;
            }
            self.damage.add(Rect::new(0, 0, size.0, size.1));
        }
        framed
    }

    /// The desktop's window brought to where its task has it and what changed
    /// presented, the furniture of its nested windows drawn where it is owed
    /// first.
    pub fn paint(&mut self, client: &mut Client, looks: (Scale, &Theme)) {
        self.follow(client);
        if !self.framed(client) {
            return;
        }
        if !self.nested_owed.is_empty() {
            let owed = self.nested_owed.bounds();
            self.nested_owed.clear();
            self.draw_nested(owed.top()..owed.bottom(), looks);
        }
        let Some(list) = fitted_damage(&self.damage) else {
            return;
        };
        self.damage.clear();
        if let Err(err) = self.pane.present_list(client, &self.picture, &list) {
            app::report(
                APP_NAME,
                format_args!("a window could not be presented ({err})"),
            );
        }
    }

    /// The present held back for a frame in flight made, its frame back.
    pub fn frame_returned(&mut self, client: &mut Client) {
        if let Err(err) = self.pane.present_deferred(client, &self.picture) {
            app::report(
                APP_NAME,
                format_args!("a window could not be presented ({err})"),
            );
        }
    }

    /// The buttons held over it after the desktop's pointer `action`, in
    /// `order`.
    pub fn acted(&mut self, order: ButtonOrder, action: PointerAction) -> u32 {
        self.held.acted(order, action)
    }

    /// What the desktop's `event` for the window asks of its task, the input
    /// it gives the desktop sent through `send`, its buttons in `order`.
    pub fn event(
        &mut self,
        event: &WindowEvent,
        (order, looks): (ButtonOrder, (Scale, &Theme)),
        send: &mut impl FnMut(InputEvent),
    ) -> Option<Asked> {
        let window = self.handle;
        if self.kept.refusal == Refusal::UntilHeard {
            self.kept.refusal = Refusal::None;
        }
        match *event {
            WindowEvent::Pointer { x, y, action, .. } => {
                let at = (to_i32(x), to_i32(y));
                if let Furnished::Taken(asked) =
                    self.nested_pointer(Point::new(at.0, at.1), action, looks)
                {
                    return asked;
                }
                send(self.held.over_window(order, window, at, action));
                None
            }
            WindowEvent::Key { key, .. } => {
                if let Some(code) = wimp_code(&key) {
                    send(InputEvent::Typed { code });
                }
                None
            }
            WindowEvent::Focus { focused, .. } => {
                send(InputEvent::Focus {
                    window: if focused { window } else { handle::NONE },
                });
                None
            }
            WindowEvent::CloseRequested { .. } => Some(Asked::Close { window }),
            WindowEvent::Moved { dx, dy, held, .. } => {
                // Let go, it goes where its task had it meanwhile.
                if core::mem::replace(&mut self.kept.grabbed, held) || held {
                    self.followed = None;
                }
                if (dx, dy) == (0, 0) {
                    return None;
                }
                self.stands_at(placing::shifted(self.placed, (dx, dy), self.unit))
            }
            WindowEvent::ScrollRequested { axis, request, .. } => self.scroll_asked(axis, request),
            WindowEvent::Restacked { depth, moved, .. } => {
                // Where it opened is nobody's putting it there.
                let opened = self.depth.replace(depth).is_none();
                if moved && !opened {
                    self.restacked = Some(Restacker::Desktop);
                }
                None
            }
            WindowEvent::Resized {
                width_px,
                height_px,
                state,
                ..
            } => {
                self.client = (width_px, height_px);
                let fills = state != WindowSizeState::Restored;
                if core::mem::replace(&mut self.kept.fills, fills) != fills {
                    self.followed = None;
                }
                self.want(Change {
                    size: Some(
                        [width_px, height_px].map(|px| to_i32(px).saturating_mul(self.unit)),
                    ),
                    ..Change::default()
                })
            }
            WindowEvent::ContentReleased { .. } => {
                self.pane.release_frames();
                None
            }
            _ => None,
        }
    }
}
