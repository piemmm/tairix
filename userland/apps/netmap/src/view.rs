//! The interactive map: the page [`layout`](mod@crate::layout) lays out, shown
//! through a window, and what the pointer, the wheel, a trackpad's two-finger
//! scroll, a pinch and the keyboard do to it.
//!
//! The view opens on the page at its own size, as many columns wide as the
//! window holds, and scrolls to the rest: a busy network is a longer page, not
//! a smaller one. It is fitted whole to the window only when asked.
//!
//! A service is folded into its host until the user opens that host: the host
//! wears a count of what it offers and names it in its tooltip, and a click
//! lists the services beside its card. One placement says where every card
//! and every listed service is, and drawing, clicking and the tooltip all read
//! it, so a node is hit where it is drawn.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::touch::PINCH_SCALE_ONE;
use tairix_abi::window_ipc::TOOLTIP_TEXT_MAX;
use tairix_abi::Errno;
use tairix_controls::{
    fill_area, paint_surface_plate, plate_border, wheel_steps, withheld, ChromeLayer, FactList,
    ScrollAction, ScrollBar, ScrollModel, ScrollOrientation, ScrollRange, ScrollView,
};
use tairix_font::BitmapFont;
use tairix_geometry::{to_i32, Point, Rect, Region, Scale};
use tairix_icon::BadgeHue;
use tairix_input::{past_drag_slop, InputEvent, Key, NamedKey, PinchPhase, PointerButton};
use tairix_raster::{Color, Surface};
use tairix_theme::motion::smoothstep;
use tairix_theme::{Fade, MotionInteraction, TextRole, Theme};
use tairix_util::join::join_within;

use crate::facts::{card_lines, node_facts, service_line};
use crate::layout::{Arrangement, Form, Layout, Title, CARD_HEIGHT};
use crate::look::{node_look, Look};
use crate::menu::{elide, menu, NodeMenu, Steer, Subject};
use crate::model::{slot, EdgeKind, Map, Node, NodeId, NodeKey};
use crate::paint::{write, Card, Painter, Rasters};
use crate::tray::Tray;
use crate::viewport::{Viewport, DEFAULT_ZOOM_PER_MILLE, ZOOM_STEP};

/// The details panel's width, in logical pixels.
const PANEL_WIDTH: u32 = 320;
/// Between the details panel, the notices, and what is around them, in logical
/// pixels.
const PANEL_MARGIN: u32 = 12;
/// The details panel's corner radius, in logical pixels.
const PANEL_RADIUS: u32 = 10;
/// The most zoom steps one wheel event applies, so a hostile or wild delta
/// costs a bounded loop.
const MAX_ZOOM_STEPS: i64 = 16;
/// Hosts whose services are listed at once: the one opening, and the one
/// still folding.
const MAX_SPREADS: usize = 2;

/// How the page is sized to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    /// At its own size, as many columns wide as the window holds.
    Natural,
    /// Whole, at the width that shows it largest.
    Whole,
    /// As the user zoomed it.
    Free,
}

/// A primary press in progress on the page.
#[derive(Clone, Copy, Debug)]
struct Press {
    origin: Point,
    last: Point,
    dragged: bool,
}

/// A host whose services are listed, or on their way out or in.
#[derive(Clone, Debug)]
struct Spread {
    host: NodeKey,
    /// How far out its list is: not at all at `0`, all the way at `u8::MAX`.
    fade: Fade,
}

/// A scroll bar, and where it stands while there is anything to scroll.
#[derive(Clone, Copy, Debug)]
struct Bar {
    control: ScrollBar,
    bounds: Option<Rect>,
}

impl Bar {
    fn new(axis: Axis) -> Self {
        let orientation = match axis {
            Axis::Down | Axis::Facts => ScrollOrientation::Vertical,
            Axis::Across => ScrollOrientation::Horizontal,
        };
        Self {
            control: ScrollBar::new(orientation, ScrollModel::in_pixels(ScrollRange::EMPTY, 1)),
            bounds: None,
        }
    }

    /// Stand at `bounds`, or nowhere, over `content` pixels of which `shown`
    /// show from `offset`, stepping `line` at a time.
    fn show(&mut self, bounds: Option<Rect>, (content, shown, offset): (u64, u64, u64), line: u32) {
        if bounds.is_none() && self.bounds.is_some() {
            self.control.let_go();
        }
        self.bounds = bounds;
        self.control.set_model(ScrollModel::in_pixels(
            ScrollRange::new(content, shown, offset),
            u64::from(line),
        ));
    }

    fn offset(&self) -> u64 {
        self.control.model().offset()
    }
}

/// Which way a scroll bar moves, and what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    /// The page, up and down.
    Down,
    /// The page, across.
    Across,
    /// The details panel, up and down.
    Facts,
}

impl Axis {
    const ALL: [Self; 3] = [Self::Down, Self::Across, Self::Facts];
}

/// The selected node's details, on a panel over the page.
struct Details {
    title: String,
    facts: FactList,
    /// Whether the panel stands at the leading edge, clear of a node selected
    /// near the other.
    leading: bool,
    /// Where the panel stands, once there is room for it.
    bounds: Option<Rect>,
}

/// What an input event asks of the shell the view runs in.
#[derive(Debug)]
pub enum Reaction {
    /// Nothing visible changed.
    Idle,
    /// The picture changed and wants painting.
    Repaint,
    /// Open this context menu, or the reason it could not be built.
    Menu(Result<Box<NodeMenu>, Errno>),
}

/// What the pointer is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Under {
    /// A node, and where in the view it is drawn.
    Node(NodeId, Rect),
    /// The details panel, a scroll bar or a list's own ground: something over
    /// the page that is no node.
    Cover,
    /// Bare page.
    Nothing,
}

/// The map as the user sees and steers it.
pub struct MapView {
    map: Map,
    arrangement: Arrangement,
    layout: Layout,
    /// The width the page is laid out at.
    columns: usize,
    /// Whether the map has changed since the page was laid out.
    stale: bool,
    /// What each node's card or list row says under its name, at the slot its
    /// id names.
    lines: Vec<Vec<String>>,
    framing: Framing,
    viewport: Viewport,
    /// The window's client area.
    canvas: Rect,
    /// The part of it the page shows through.
    area: Rect,
    /// The scroll bars, each at its [`Axis`].
    bars: [Bar; Axis::ALL.len()],
    selected: Option<NodeKey>,
    details: Option<Details>,
    pointer: Point,
    press: Option<Press>,
    pinch_from: Option<u32>,
    ctrl: bool,
    zoom_carry: i64,
    density: Scale,
    theme: Theme,
    notices: Vec<String>,
    /// The host each service is offered by.
    owners: BTreeMap<NodeId, NodeId>,
    /// Each host's services, ordered by identity.
    offered: BTreeMap<NodeId, Vec<NodeId>>,
    /// The hosts whose services are listed, oldest first.
    spreads: Vec<Spread>,
    /// Whether a list that folded away left the page to be framed again.
    unframed: bool,
    rasters: Rasters,
}

impl MapView {
    /// An empty map in a window of `size`, on a desktop drawn at `density` in
    /// `theme`.
    #[must_use]
    pub fn new(size: (u32, u32), density: Scale, theme: &Theme) -> Self {
        let canvas = Rect::new(0, 0, size.0, size.1);
        let mut view = Self {
            map: Map::new(),
            arrangement: Arrangement::default(),
            layout: Layout::default(),
            columns: 0,
            stale: true,
            lines: Vec::new(),
            framing: Framing::Natural,
            viewport: Viewport::new(size.0, size.1),
            canvas,
            area: canvas,
            bars: Axis::ALL.map(Bar::new),
            selected: None,
            details: None,
            pointer: Point::ORIGIN,
            press: None,
            pinch_from: None,
            ctrl: false,
            zoom_carry: 0,
            density,
            theme: theme.clone(),
            notices: Vec::new(),
            owners: BTreeMap::new(),
            offered: BTreeMap::new(),
            spreads: Vec::new(),
            unframed: false,
            rasters: Rasters::default(),
        };
        view.frame();
        view
    }

    /// The map being shown.
    #[must_use]
    pub fn map(&self) -> &Map {
        &self.map
    }

    /// The current zoom and scroll.
    #[must_use]
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    /// The selected node, if it is still on the map.
    #[must_use]
    pub fn selected(&self) -> Option<&Node> {
        let key = self.selected.as_ref()?;
        self.map.node(self.map.id_for(key)?)
    }

    /// Whether `host`'s services are listed, or on their way out.
    #[must_use]
    pub fn is_spread(&self, host: &NodeKey) -> bool {
        self.spreads
            .iter()
            .any(|spread| spread.host == *host && spread.fade.target() == u8::MAX)
    }

    /// Where in the window node `key` is drawn, for one that has a place on
    /// the page.
    #[must_use]
    pub fn position(&self, key: &NodeKey) -> Option<Rect> {
        let place = self.layout.place(self.map.id_for(key)?)?;
        Some(self.viewport.to_view(place.rect))
    }

    /// Show `map`. The selection and the listed services follow their nodes
    /// across the rebuild, and are dropped only if the nodes are gone; what is
    /// being read stays where it is on screen as cards come and go above it.
    pub fn set_map(&mut self, map: Map) {
        let reading = self.reading();
        self.owners.clear();
        self.offered.clear();
        for edge in map
            .edges()
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Serves)
        {
            self.owners.insert(edge.to, edge.from);
            self.offered.entry(edge.from).or_default().push(edge.to);
        }
        let key = |id: &NodeId| map.node(*id).map(|node| &node.key);
        for services in self.offered.values_mut() {
            services.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
        }
        self.lines = map
            .nodes()
            .iter()
            .map(|node| match &node.endpoint {
                Some(endpoint) => Vec::from([service_line(endpoint)]),
                None => card_lines(node),
            })
            .collect();
        self.arrangement = Arrangement::of(&map);
        self.map = map;

        let (map, offered) = (&self.map, &self.offered);
        self.spreads.retain_mut(|spread| {
            let host = map
                .id_for(&spread.host)
                .filter(|id| offered.contains_key(id))
                .and_then(|id| map.node(id));
            // A device can come to be known by another of its addresses.
            host.is_some_and(|host| {
                spread.host.clone_from(&host.key);
                true
            })
        });
        let selected = self.selected().map(|node| node.key.clone());
        self.selected = selected;
        self.stale = true;
        self.frame();
        let leading = self.details.as_ref().is_some_and(|details| details.leading);
        self.detail(leading);
        if let Some((node, at)) = reading {
            if let Some(now) = self.position(&node) {
                self.viewport
                    .scroll_by(0, i64::from(now.top()) - i64::from(at));
                self.show_bars();
            }
        }
    }

    /// The node being read and how far down the view it is, once the page is
    /// scrolled from its head: the selection while it shows, else the first
    /// card that does.
    fn reading(&self) -> Option<(NodeKey, i32)> {
        if self.viewport.scroll().1 == 0 {
            return None;
        }
        let shown = |id: NodeId, rect: Rect| {
            let at = self.viewport.to_view(rect);
            (!at.intersection(&self.area).is_empty()).then_some((id, at))
        };
        let selected = self.selected().and_then(|node| {
            let place = self.layout.place(node.id)?;
            shown(node.id, place.rect)
        });
        let (id, at) = selected.or_else(|| {
            self.layout
                .places()
                .filter_map(|(id, place)| shown(id, place.rect))
                .filter(|(_, at)| at.top() >= self.area.top())
                .min_by_key(|(_, at)| (at.top(), at.left()))
        })?;
        Some((self.map.node(id)?.key.clone(), at.top()))
    }

    /// The lines stated under the map: what a source could not tell, and why.
    pub fn set_notices(&mut self, notices: Vec<String>) {
        if self.notices != notices {
            self.notices = notices;
            self.frame();
        }
    }

    /// Draw at `density` in `theme` from now on.
    pub fn set_desktop(&mut self, density: Scale, theme: &Theme) {
        self.density = density;
        self.theme = theme.clone();
        self.frame();
    }

    /// Move the view onto a window of `size`.
    pub fn resize(&mut self, size: (u32, u32)) {
        self.canvas = Rect::new(0, 0, size.0, size.1);
        self.frame();
    }

    fn px(&self, logical: u32) -> u32 {
        self.density.scale_length(logical)
    }

    /// The whole logical pixels `physical` ones hold: rounded down, so what is
    /// laid out in them never outgrows the room it was given.
    fn logical(&self, physical: u32) -> u32 {
        let logical = u64::from(physical) * 100 / u64::from(self.density.percent());
        u32::try_from(logical).unwrap_or(u32::MAX)
    }

    fn face(&self, role: TextRole) -> BitmapFont {
        BitmapFont::for_role(self.theme.fonts(), role, self.density)
    }

    /// Every line stated under the map, the map's own bound first.
    fn stated(&self) -> impl Iterator<Item = &str> {
        self.map
            .truncated()
            .then_some("Some of the network is not shown: the map is full.")
            .into_iter()
            .chain(self.notices.iter().map(String::as_str))
    }

    /// How tall the notices stand under the page: at most a third of the
    /// window, whatever there is to say.
    fn footer(&self) -> u32 {
        let lines = u32::try_from(self.stated().count()).unwrap_or(u32::MAX);
        if lines == 0 {
            return 0;
        }
        let line = self.face(TextRole::Caption).line_height();
        line.saturating_mul(lines)
            .saturating_add(self.px(PANEL_MARGIN))
            .min(self.canvas.height / 3)
    }

    /// Lay the page out for the window as it is framed, and show it.
    fn frame(&mut self) {
        let scroll = self.viewport.scroll();
        // A bar takes room, which can only call for the other one too.
        let mut bars = (false, false);
        loop {
            let view = self.view_with(bars);
            let logical = (self.logical(view.0), self.logical(view.1));
            let columns = match self.framing {
                Framing::Free => self.columns,
                Framing::Natural => self.arrangement.columns_across(logical.0),
                Framing::Whole => {
                    let across = self.arrangement.columns_across(logical.0);
                    let (wide, tall) = self.arrangement.size(across);
                    if wide <= logical.0 && tall <= logical.1 {
                        across
                    } else {
                        self.arrangement.columns_within(logical.0, logical.1)
                    }
                }
            };
            if core::mem::take(&mut self.stale) || columns != self.columns {
                self.columns = columns;
                self.layout = self.arrangement.lay(columns);
            }
            self.viewport.show(self.layout.size, view, self.density);
            if self.framing == Framing::Whole {
                self.viewport.set_zoom(self.viewport.zoom_to_fit());
            }
            let needed = self.bars_needed(view);
            let next = (bars.0 | needed.0, bars.1 | needed.1);
            if next == bars {
                break;
            }
            bars = next;
        }
        self.show_page(scroll);
    }

    /// Show the page and whatever lists stand over it from `scroll`, or as
    /// near it as they reach, with the bars that takes. The page keeps its
    /// width.
    fn show_page(&mut self, scroll: (i64, i64)) {
        self.unframed = false;
        let page = self
            .trays()
            .fold(self.layout.size, |page, (_, tray)| tray.on_page(page));
        let mut bars = (false, false);
        loop {
            let view = self.view_with(bars);
            self.viewport.show(page, view, self.density);
            let needed = self.bars_needed(view);
            let next = (bars.0 | needed.0, bars.1 | needed.1);
            if next == bars {
                self.area = Rect::new(0, 0, view.0, view.1);
                break;
            }
            bars = next;
        }
        self.viewport.scroll_to(scroll);
        self.show_bars();
        self.place_details();
    }

    /// The room the page has beside its bars: one down the side, one across
    /// the foot.
    fn view_with(&self, (down, across): (bool, bool)) -> (u32, u32) {
        let breadth = ScrollBar::breadth(self.density, &self.theme);
        let less = |room: u32, bar: bool| room.saturating_sub(if bar { breadth } else { 0 });
        (
            less(self.canvas.width, down),
            less(self.canvas.height.saturating_sub(self.footer()), across),
        )
    }

    fn bars_needed(&self, view: (u32, u32)) -> (bool, bool) {
        let extent = self.viewport.extent();
        (extent.1 > i64::from(view.1), extent.0 > i64::from(view.0))
    }

    /// Bring the page's bars in line with where it is scrolled.
    fn show_bars(&mut self) {
        let breadth = ScrollBar::breadth(self.density, &self.theme);
        let (needs_down, needs_across) = self.bars_needed((self.area.width, self.area.height));
        let length = |pixels: i64| u64::try_from(pixels).unwrap_or(0);
        let (extent, scroll) = (self.viewport.extent(), self.viewport.scroll());
        let line = u32::try_from(self.viewport.pixels(to_i32(CARD_HEIGHT))).unwrap_or(1);
        let area = self.area;
        self.bar_mut(Axis::Down).show(
            needs_down.then(|| Rect::new(area.right(), area.top(), breadth, area.height)),
            (length(extent.1), u64::from(area.height), length(scroll.1)),
            line,
        );
        self.bar_mut(Axis::Across).show(
            needs_across.then(|| Rect::new(area.left(), area.bottom(), area.width, breadth)),
            (length(extent.0), u64::from(area.width), length(scroll.0)),
            line,
        );
    }

    /// Frame the page as `framing` from its head, answering whether the view
    /// moved.
    fn frame_as(&mut self, framing: Framing) -> bool {
        let before = (
            self.viewport.magnification(),
            self.viewport.scroll(),
            self.columns,
        );
        self.framing = framing;
        if framing == Framing::Natural {
            self.viewport.set_zoom(DEFAULT_ZOOM_PER_MILLE);
        }
        self.viewport.scroll_to((0, 0));
        self.frame();
        before
            != (
                self.viewport.magnification(),
                self.viewport.scroll(),
                self.columns,
            )
    }

    /// Scroll the page by `dx` and `dy` pixels, answering whether it moved.
    fn scroll_by(&mut self, dx: i64, dy: i64) -> bool {
        let moved = self.viewport.scroll_by(dx, dy);
        if moved {
            self.show_bars();
        }
        moved
    }

    /// Zoom the page to `zoom` about `at`, answering whether it changed.
    fn zoom_about(&mut self, at: Point, zoom: u32) -> bool {
        let changed = self.viewport.set_zoom_about(at, zoom);
        if changed {
            self.framing = Framing::Free;
            self.show_page(self.viewport.scroll());
        }
        changed
    }

    /// The hue `node` is drawn in: what it is, or for a service, the hue of
    /// the host offering it.
    fn hue(&self, node: &Node) -> BadgeHue {
        let host = self
            .owners
            .get(&node.id)
            .and_then(|host| self.map.node(*host));
        node_look(host.unwrap_or(node)).hue
    }

    /// Route one input event arriving at `now_ns`, answering what it asks of
    /// the shell.
    pub fn on_input(&mut self, event: &InputEvent, now_ns: u64) -> Reaction {
        if let InputEvent::ModifiersChanged { modifiers }
        | InputEvent::KeyPressed { modifiers, .. }
        | InputEvent::KeyReleased { modifiers, .. } = event
        {
            self.ctrl = modifiers.ctrl;
        }
        if let InputEvent::PointerMoved { to } = event {
            self.pointer = *to;
        }
        let (taken, mut changed) = self.work_bars(event);
        if !taken {
            changed |= match *event {
                InputEvent::KeyPressed { key, .. } => self.key(key, now_ns),
                InputEvent::PointerMoved { to } => self.pointer_moved(to),
                InputEvent::PointerPressed {
                    button: PointerButton::Primary,
                } => {
                    self.press = (!self.on_cover()).then_some(Press {
                        origin: self.pointer,
                        last: self.pointer,
                        dragged: false,
                    });
                    false
                }
                InputEvent::PointerReleased {
                    button: PointerButton::Primary,
                } => match self.press.take() {
                    Some(press) if !press.dragged => self.clicked(now_ns),
                    _ => false,
                },
                InputEvent::PointerPressed {
                    button: PointerButton::Secondary,
                } => return Reaction::Menu(self.context_menu(now_ns)),
                InputEvent::PointerCancelled => self.press.take().is_some(),
                InputEvent::PointerScrolled { dx, dy } => self.wheel(dx, dy),
                InputEvent::Pinch { phase, scale, at } => self.pinch(phase, scale, at),
                InputEvent::ModifiersChanged { .. }
                | InputEvent::KeyReleased { .. }
                | InputEvent::PointerPressed { .. }
                | InputEvent::PointerReleased { .. }
                | InputEvent::PointerMotion { .. } => false,
            };
        }
        if changed {
            Reaction::Repaint
        } else {
            Reaction::Idle
        }
    }

    /// Carry out what a menu row asked of the view, answering whether the
    /// picture changed.
    pub fn steer(&mut self, steer: &Steer, now_ns: u64) -> bool {
        match steer {
            Steer::ShowServices(host) => self.spread(host, now_ns),
            Steer::HideServices(host) => self.fold(host, now_ns),
            Steer::Fit => self.frame_as(Framing::Whole),
            Steer::ActualSize => self.frame_as(Framing::Natural),
        }
    }

    fn key(&mut self, key: Key, now_ns: u64) -> bool {
        let line = i64::from(self.viewport.pixels(to_i32(CARD_HEIGHT))).max(1);
        let page = (i64::from(self.area.height) - line).max(line);
        let Key::Named(key) = key else {
            return false;
        };
        match key {
            NamedKey::Home => self.frame_as(Framing::Natural),
            NamedKey::End => self.scroll_by(0, i64::from(i32::MAX)),
            NamedKey::PageUp => self.scroll_by(0, -page),
            NamedKey::PageDown => self.scroll_by(0, page),
            NamedKey::Up => self.scroll_by(0, -line),
            NamedKey::Down => self.scroll_by(0, line),
            NamedKey::Left => self.scroll_by(-line, 0),
            NamedKey::Right => self.scroll_by(line, 0),
            NamedKey::Escape => {
                let deselected = self.select(None);
                self.fold_all(now_ns) | deselected
            }
            _ => false,
        }
    }

    fn bar(&self, axis: Axis) -> &Bar {
        &self.bars[axis as usize]
    }

    fn bar_mut(&mut self, axis: Axis) -> &mut Bar {
        &mut self.bars[axis as usize]
    }

    /// Run `act` on the bar `axis` where it stands, and scroll what it moves
    /// as it asks, answering whether anything is now drawn differently.
    fn with_bar(
        &mut self,
        axis: Axis,
        act: impl FnOnce(&mut ScrollBar, Rect, (Scale, &Theme), &mut Region) -> Option<ScrollAction>,
    ) -> bool {
        let mut damage = Region::new();
        let bar = &mut self.bars[axis as usize];
        let drawing = (self.density, &self.theme);
        let asked = bar
            .bounds
            .and_then(|bounds| act(&mut bar.control, bounds, drawing, &mut damage));
        if let Some(ScrollAction::ScrollTo { offset }) = asked {
            let offset = i64::try_from(offset).unwrap_or(i64::MAX);
            let (x, y) = self.viewport.scroll();
            match axis {
                Axis::Down => self.viewport.scroll_to((x, offset)),
                Axis::Across => self.viewport.scroll_to((offset, y)),
                // The panel is drawn from its bar's own offset.
                Axis::Facts => false,
            };
        }
        asked.is_some() || !damage.is_empty()
    }

    /// Give a pointer `event` to the scroll bars, answering whether one took
    /// it, and whether any is now drawn differently. A bar being pressed has
    /// every event until the press ends.
    fn work_bars(&mut self, event: &InputEvent) -> (bool, bool) {
        let pressing = Axis::ALL
            .into_iter()
            .find(|axis| self.bar(*axis).control.is_pressing());
        let starts = matches!(event, InputEvent::PointerPressed { .. });
        let ends = matches!(
            event,
            InputEvent::PointerReleased { .. } | InputEvent::PointerCancelled
        );
        let moves = matches!(event, InputEvent::PointerMoved { .. });
        if !(starts || ends || moves) {
            return (false, false);
        }
        let mut changed = false;
        let mut taken = pressing.is_some();
        for axis in Axis::ALL {
            let on_it = self
                .bar(axis)
                .bounds
                .is_some_and(|bounds| bounds.contains(self.pointer));
            let reaches = match pressing {
                Some(held) => held == axis,
                None => moves && self.press.is_none() || starts && on_it,
            };
            if reaches {
                taken |= starts;
                changed |= self.with_bar(axis, |bar, bounds, (density, theme), damage| {
                    bar.on_pointer(event, bounds, density, theme, damage)
                });
            }
        }
        (taken, changed)
    }

    fn pointer_moved(&mut self, to: Point) -> bool {
        let density = self.density;
        let Some(press) = self.press.as_mut() else {
            return false;
        };
        if !press.dragged && !past_drag_slop(press.origin, to, density) {
            return false;
        }
        press.dragged = true;
        let (dx, dy) = (press.last.x - to.x, press.last.y - to.y);
        press.last = to;
        self.scroll_by(i64::from(dx), i64::from(dy))
    }

    /// Whether the pointer is on something over the page that a press never
    /// reaches the page through.
    fn on_cover(&self) -> bool {
        let details = self.details.as_ref().and_then(|details| details.bounds);
        !self.area.contains(self.pointer)
            || details.is_some_and(|panel| panel.contains(self.pointer))
    }

    /// What the pointer is on at `now_ns`: the topmost thing there, a listed
    /// service before the card beneath it.
    fn under(&self, now_ns: u64) -> Under {
        if self.on_cover() {
            return Under::Cover;
        }
        for spread in self.spreads.iter().rev() {
            let Some((host, tray)) = self.tray(spread) else {
                continue;
            };
            let shown = self.unrolled(spread, &tray, now_ns);
            if !shown.contains(self.pointer) {
                continue;
            }
            let row = self
                .offered
                .get(&host)
                .into_iter()
                .flatten()
                .zip(0..)
                .map(|(id, index)| (*id, self.viewport.to_view(tray.row(index))))
                .find(|(_, row)| row.contains(self.pointer));
            return row.map_or(Under::Cover, |(id, row)| {
                Under::Node(id, row.intersection(&shown))
            });
        }
        let at = self.viewport.to_page(self.pointer);
        self.layout
            .places()
            .find(|(_, place)| place.rect.contains(at))
            .map_or(Under::Nothing, |(id, place)| {
                Under::Node(id, self.viewport.to_view(place.rect))
            })
    }

    /// The host `spread` lists the services of, and where the list stands:
    /// within the page, or the window where a short page leaves it bare. The
    /// window counts at the page's own size, so a zoom never moves the list.
    fn tray(&self, spread: &Spread) -> Option<(NodeId, Tray)> {
        let host = self.map.id_for(&spread.host)?;
        let services = self.offered.get(&host)?.len();
        let card = self.layout.place(host)?.rect;
        let window = self.canvas.height.saturating_sub(self.footer());
        let (across, down) = self.layout.size;
        let room = (across, down.max(self.logical(window)));
        Some((host, Tray::beside(card, services, room)))
    }

    fn trays(&self) -> impl Iterator<Item = (NodeId, Tray)> + '_ {
        self.spreads.iter().filter_map(|spread| self.tray(spread))
    }

    /// What of `spread`'s list shows in the view at `now_ns`.
    fn unrolled(&self, spread: &Spread, tray: &Tray, now_ns: u64) -> Rect {
        let out = smoothstep(spread.fade.strength(now_ns));
        self.viewport.to_view(tray.unrolled(out))
    }

    /// A click selects what it lands on. On a host with services it lists
    /// them, or folds them when that host was already selected and listed; on
    /// a listed service it keeps its host open; anywhere else it folds every
    /// list, and on bare page it clears the selection too.
    fn clicked(&mut self, now_ns: u64) -> bool {
        let (id, _) = match self.under(now_ns) {
            Under::Node(id, at) => (id, at),
            Under::Cover => return false,
            Under::Nothing => {
                let deselected = self.select(None);
                return self.fold_all(now_ns) | deselected;
            }
        };
        let Some(key) = self.map.node(id).map(|node| node.key.clone()) else {
            return false;
        };
        let again = self.selected.as_ref() == Some(&key);
        let host = self
            .owners
            .get(&id)
            .and_then(|host| self.map.node(*host))
            .map(|host| host.key.clone());
        let moved = if self.offered.contains_key(&id) {
            if again && self.is_spread(&key) {
                self.fold(&key, now_ns)
            } else {
                self.spread(&key, now_ns)
            }
        } else if let Some(host) = host {
            self.spread(&host, now_ns)
        } else {
            self.fold_all(now_ns)
        };
        let selected = self.select(Some(key));
        moved | selected
    }

    /// Select `key`, or nothing, answering whether that is news. Its card is
    /// brought into sight, and its details stand clear of it.
    fn select(&mut self, key: Option<NodeKey>) -> bool {
        if self.selected == key {
            return false;
        }
        self.selected = key;
        let place = self
            .selected()
            .and_then(|node| self.layout.place(node.id))
            .map(|place| place.rect);
        let mut leading = false;
        if let Some(place) = place {
            if self.viewport.reveal(place) {
                self.show_bars();
            }
            let at = self.viewport.to_view(place);
            leading = at.center().x > self.area.center().x;
        }
        *self.bar_mut(Axis::Facts) = Bar::new(Axis::Facts);
        self.detail(leading);
        true
    }

    /// State the selected node's details as the map now has them, on a panel
    /// at the page's leading edge or its trailing one.
    fn detail(&mut self, leading: bool) {
        self.details = self.selected().map(|node| Details {
            title: node.label.clone(),
            facts: FactList::new(node_facts(node)),
            leading,
            bounds: None,
        });
        self.place_details();
    }

    /// Put the details panel in the page's upper corner away from the
    /// selected card, as tall as its facts or as there is room for.
    fn place_details(&mut self) {
        let margin = self.px(PANEL_MARGIN);
        let head = self.face(TextRole::SectionHeader).line_height() + 2 * margin;
        let room = self.area.inset(margin);
        let width = self.px(PANEL_WIDTH).min(room.width);
        let line = FactList::row_height(self.density, &self.theme);
        let breadth = ScrollBar::breadth(self.density, &self.theme);
        let offset = self.bar(Axis::Facts).offset();
        let mut bar = (None, (0, 0, 0));
        if let Some(details) = self.details.as_mut() {
            let list = details.facts.measured_height(self.density, &self.theme);
            let height = (head + list + margin).min(room.height);
            let fits = height > head + line && width > 2 * margin + breadth;
            let left = if details.leading {
                room.left()
            } else {
                room.right() - to_i32(width)
            };
            details.bounds = fits.then(|| Rect::new(left, room.top(), width, height));
            let shown = height.saturating_sub(head + margin);
            if let Some(panel) = details.bounds.filter(|_| shown < list) {
                bar = (
                    Some(Rect::new(
                        panel.right() - to_i32(breadth + margin / 3),
                        panel.top() + to_i32(head),
                        breadth,
                        shown,
                    )),
                    (u64::from(list), u64::from(shown), offset),
                );
            }
        }
        self.bar_mut(Axis::Facts).show(bar.0, bar.1, line);
    }

    /// The menu for whatever the secondary press landed on, anchored at it:
    /// the node under it, the selected node when it is the panel describing
    /// that node, else the map's own.
    fn context_menu(&mut self, now_ns: u64) -> Result<Box<NodeMenu>, Errno> {
        let on_details = self
            .details
            .as_ref()
            .and_then(|details| details.bounds)
            .is_some_and(|panel| panel.contains(self.pointer));
        let pressed = match self.under(now_ns) {
            Under::Node(id, _) => Some(id),
            Under::Cover if on_details => self.selected().map(|node| node.id),
            Under::Cover | Under::Nothing => None,
        };
        menu(pressed.and_then(|id| self.subject(id)), self.pointer).map(Box::new)
    }

    /// The menu `shown` as it would be opened now, on the same node and at
    /// the same point; `None` once that node has gone.
    pub fn reopened(&self, shown: &NodeMenu) -> Option<Result<Box<NodeMenu>, Errno>> {
        let subject = match shown.subject() {
            Some(key) => Some(self.subject(self.map.id_for(key)?)?),
            None => None,
        };
        Some(menu(subject, shown.anchor()).map(Box::new))
    }

    fn subject(&self, id: NodeId) -> Option<Subject<'_>> {
        self.map.node(id).map(|node| Subject {
            node,
            services: self.offered.get(&node.id).map_or(0, Vec::len),
            spread: self.is_spread(&node.key),
        })
    }

    fn unroll_ms(&self) -> u16 {
        self.theme.motion().duration(MotionInteraction::PanelOpen)
    }

    /// List `host`'s services and fold every other host's, answering whether
    /// anything is now on its way somewhere new. A host with no services has
    /// nothing to list.
    fn spread(&mut self, host: &NodeKey, now_ns: u64) -> bool {
        if !self
            .map
            .id_for(host)
            .is_some_and(|id| self.offered.contains_key(&id))
        {
            return false;
        }
        let duration = self.unroll_ms();
        let mut changed = false;
        for other in self.spreads.iter_mut().filter(|other| other.host != *host) {
            changed |= retarget(&mut other.fade, now_ns, duration, 0);
        }
        if let Some(open) = self.spreads.iter_mut().find(|open| open.host == *host) {
            changed |= retarget(&mut open.fade, now_ns, duration, u8::MAX);
        } else {
            if self.spreads.len() >= MAX_SPREADS {
                // Every list left is folding by now; the oldest snaps shut.
                self.spreads.remove(0);
            }
            self.spreads.push(Spread {
                host: host.clone(),
                fade: Fade::start(now_ns, duration, 0, u8::MAX),
            });
            changed = true;
        }
        if changed {
            self.show_page(self.viewport.scroll());
            let tray = self
                .spreads
                .iter()
                .find(|open| open.host == *host)
                .and_then(|open| self.tray(open));
            if let Some((_, tray)) = tray {
                self.viewport.reveal(tray.rect);
                self.show_bars();
            }
        }
        changed
    }

    /// Fold `host`'s services back in.
    fn fold(&mut self, host: &NodeKey, now_ns: u64) -> bool {
        let duration = self.unroll_ms();
        self.spreads
            .iter_mut()
            .find(|spread| spread.host == *host)
            .is_some_and(|spread| retarget(&mut spread.fade, now_ns, duration, 0))
    }

    /// Fold every listed host's services back in.
    fn fold_all(&mut self, now_ns: u64) -> bool {
        let duration = self.unroll_ms();
        self.spreads.iter_mut().fold(false, |changed, spread| {
            retarget(&mut spread.fade, now_ns, duration, 0) | changed
        })
    }

    /// Nanoseconds until something is next due on a display refreshing at
    /// `refresh`, or `None` when nothing is: the next frame of a moving list,
    /// a held scroll bar's next step, or the page to be framed once more.
    pub fn next_due_in(&mut self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        let frame = self
            .spreads
            .iter()
            .filter_map(|spread| spread.fade.next_frame_in(now_ns, refresh))
            .min();
        let step = Axis::ALL
            .into_iter()
            .filter_map(|axis| self.bar_mut(axis).control.repeat_deadline(now_ns))
            .min()
            .map(|due| due.saturating_sub(now_ns));
        let framing = self.unframed.then_some(0);
        [frame, step, framing].into_iter().flatten().min()
    }

    /// Take the steps due at `now_ns` that move more than a list: a held
    /// scroll bar's, and the page's framing once a list has folded away.
    /// Answers whether the whole picture may have changed.
    pub fn step(&mut self, now_ns: u64) -> bool {
        let mut changed = core::mem::take(&mut self.unframed);
        if changed {
            self.show_page(self.viewport.scroll());
        }
        for axis in Axis::ALL {
            if self.bar_mut(axis).control.repeat_due(now_ns) {
                changed |= self.with_bar(axis, |bar, bounds, (density, theme), damage| {
                    bar.repeat(now_ns, bounds, density, theme, damage)
                });
            }
        }
        changed
    }

    /// The tooltip for what is under the pointer: the region it covers and
    /// its one line. None while a gesture or an animation is under way, since
    /// a tip would chase a moving node.
    #[must_use]
    pub fn tip(&self, now_ns: u64) -> Option<(Rect, String)> {
        let moving = self.spreads.iter().any(|spread| spread.fade.running());
        if self.press.is_some() || self.pinch_from.is_some() || moving {
            return None;
        }
        let Under::Node(id, at) = self.under(now_ns) else {
            return None;
        };
        let node = self.map.node(id)?;
        Some((at.intersection(&self.area), self.tip_line(node)))
    }

    /// What a node's tooltip says: a service's name, type and port; a host's
    /// name and the services it offers; anything else's full name.
    fn tip_line(&self, node: &Node) -> String {
        let line = match (&node.endpoint, self.offered.get(&node.id)) {
            (Some(endpoint), _) => format!("{} — {}", node.label, service_line(endpoint)),
            (None, Some(services)) => self.offering(&node.label, services),
            (None, None) => node.label.clone(),
        };
        elide(&line, TOOLTIP_TEXT_MAX)
    }

    /// `label`, how many services it offers, and their types, each once with
    /// how many instances of it there are when more than one.
    fn offering(&self, label: &str, services: &[NodeId]) -> String {
        let mut types: BTreeMap<&str, usize> = BTreeMap::new();
        for endpoint in services
            .iter()
            .filter_map(|id| self.map.node(*id)?.endpoint.as_ref())
        {
            *types.entry(endpoint.short_type()).or_default() += 1;
        }
        let noun = if services.len() == 1 {
            "service"
        } else {
            "services"
        };
        let head = format!(
            "{} — {} {noun}: ",
            elide(label, TOOLTIP_TEXT_MAX / 2),
            services.len()
        );
        let entries = types.iter().map(|(name, &count)| {
            if count > 1 {
                format!("{name} ({count})")
            } else {
                String::from(*name)
            }
        });
        let list = join_within(entries, TOOLTIP_TEXT_MAX.saturating_sub(head.len()));
        format!("{head}{list}")
    }

    /// Turn the wheel: with `Ctrl` it zooms the page about the pointer, and
    /// without it scrolls the details panel under the pointer, else the page.
    fn wheel(&mut self, dx: i32, dy: i32) -> bool {
        if self.ctrl {
            return self.wheel_zoom(dy);
        }
        let on_details = self
            .details
            .as_ref()
            .and_then(|details| details.bounds)
            .is_some_and(|panel| panel.contains(self.pointer));
        let axes: &[Axis] = if on_details {
            &[Axis::Facts]
        } else {
            &[Axis::Down, Axis::Across]
        };
        axes.iter().fold(false, |changed, axis| {
            self.with_bar(*axis, |bar, bounds, (density, _), damage| {
                bar.wheel(dx, dy, density, bounds, damage)
            }) | changed
        })
    }

    fn wheel_zoom(&mut self, dy: i32) -> bool {
        let steps = wheel_steps(dy.saturating_neg(), 1, &mut self.zoom_carry)
            .clamp(-MAX_ZOOM_STEPS, MAX_ZOOM_STEPS);
        if steps == 0 {
            return false;
        }
        let (num, den) = if steps > 0 {
            ZOOM_STEP
        } else {
            (ZOOM_STEP.1, ZOOM_STEP.0)
        };
        let mut zoom = u64::from(self.viewport.zoom());
        for _ in 0..steps.unsigned_abs() {
            zoom = zoom * u64::from(num) / u64::from(den);
        }
        self.zoom_about(self.pointer, u32::try_from(zoom).unwrap_or(u32::MAX))
    }

    fn pinch(&mut self, phase: PinchPhase, ratio: u32, at: Point) -> bool {
        if phase == PinchPhase::Begin {
            self.pinch_from = Some(self.viewport.zoom());
        }
        let Some(from) = self.pinch_from else {
            return false;
        };
        if phase.ends() {
            self.pinch_from = None;
        }
        let target = if phase == PinchPhase::Cancel {
            from
        } else {
            let scaled = u64::from(from) * u64::from(ratio) / u64::from(PINCH_SCALE_ONE);
            u32::try_from(scaled).unwrap_or(u32::MAX)
        };
        self.zoom_about(at, target)
    }

    /// Draw the whole window into `surface` as it stands at `now_ns`, then let
    /// go of every animation that frame finished.
    pub fn render(&mut self, surface: &mut Surface, now_ns: u64) {
        let ground = Color::from(self.theme.palette().surface);
        fill_area(surface, self.canvas, ground);
        let mut rasters = core::mem::take(&mut self.rasters);
        let mut painter = Painter::new(&self.viewport, self.density, &self.theme, &mut rasters);
        let (x, y) = self.viewport.scroll();
        surface.with_clip(0, 0, self.area.width, self.area.height, |surface| {
            surface.with_origin(
                u32::try_from(x).unwrap_or(0),
                u32::try_from(y).unwrap_or(0),
                |surface| {
                    self.draw_page(surface, &mut painter);
                    for spread in &self.spreads {
                        self.draw_list(surface, &mut painter, spread, now_ns);
                    }
                },
            );
        });
        self.rasters = rasters;
        for axis in [Axis::Down, Axis::Across] {
            self.draw_bar(surface, axis);
        }
        self.draw_details(surface);
        self.draw_notices(surface);
        self.settle(now_ns);
    }

    fn draw_page(&self, surface: &mut Surface, painter: &mut Painter<'_>) {
        let drawn = |rect: Rect| self.viewport.drawn(rect);
        for panel in &self.layout.panels {
            let rule = panel
                .rule
                .map(|rule| self.viewport.drawn_point(Point::new(0, rule)).y);
            painter.panel(surface, drawn(panel.rect), rule);
        }
        for line in &self.layout.lines {
            if let Some(to) = self.map.node(line.to) {
                let points = line.points.iter().map(|at| self.viewport.drawn_point(*at));
                painter.line(surface, points, self.hue(to), line.heavy);
            }
        }
        for heading in &self.layout.headings {
            let area = drawn(heading.rect);
            if !withheld(surface, area) {
                painter.heading(surface, area, &self.title(heading.title));
            }
        }
        let selected = self.selected().map(|node| node.id);
        for (id, place) in self.layout.places() {
            let area = drawn(place.rect);
            let Some(node) = self.map.node(id).filter(|_| !withheld(surface, area)) else {
                continue;
            };
            let look = node_look(node);
            let selected = selected == Some(id);
            match place.form {
                Form::Card => painter.card(
                    surface,
                    area,
                    &Card {
                        node,
                        look,
                        lines: self.lines.get(slot(id)).map_or(&[], Vec::as_slice),
                        selected,
                        services: self.offered.get(&id).map_or(0, Vec::len),
                    },
                ),
                Form::Chip => painter.chip(surface, area, look, &node.label, selected),
            }
        }
    }

    /// `spread`'s list of services as far out as it has come.
    fn draw_list(
        &self,
        surface: &mut Surface,
        painter: &mut Painter<'_>,
        spread: &Spread,
        now_ns: u64,
    ) {
        let Some((host, tray)) = self.tray(spread) else {
            return;
        };
        let (Some(node), Some(card)) = (self.map.node(host), self.layout.place(host)) else {
            return;
        };
        let shown = self
            .viewport
            .drawn(tray.unrolled(smoothstep(spread.fade.strength(now_ns))));
        let Some((x, y)) = shown.surface_origin() else {
            return;
        };
        let hue = node_look(node).hue;
        let (from, to) = tray.stem(card.rect);
        let stem = (
            self.viewport.drawn_point(from),
            self.viewport.drawn_point(to),
        );
        painter.tray(surface, shown, stem, hue);
        surface.with_clip(x, y, shown.width, shown.height, |surface| {
            let services = self.offered.get(&host).into_iter().flatten();
            for (service, index) in services.filter_map(|id| self.map.node(*id)).zip(0..) {
                painter.service(
                    surface,
                    self.viewport.drawn(tray.row(index)),
                    Look {
                        hue,
                        ..node_look(service)
                    },
                    (
                        &service.label,
                        self.lines
                            .get(slot(service.id))
                            .and_then(|lines| lines.first())
                            .map_or("", String::as_str),
                    ),
                    self.selected.as_ref() == Some(&service.key),
                );
            }
        });
    }

    fn title(&self, title: Title) -> String {
        match title {
            Title::Group(group, hosts) => format!("{} · {hosts}", group.title()),
            Title::Through(router) => {
                let router = self.map.node(router).map_or("", |node| node.label.as_str());
                format!("Through {router}")
            }
            Title::Elsewhere => String::from("On none of this machine's links"),
        }
    }

    fn draw_bar(&self, surface: &mut Surface, axis: Axis) {
        let bar = self.bar(axis);
        if let Some(bounds) = bar.bounds {
            bar.control
                .render(surface, bounds, self.density, &self.theme);
        }
    }

    /// The selected node's details, its facts scrolled as far as their bar
    /// says.
    fn draw_details(&self, surface: &mut Surface) {
        let Some((details, panel)) = self
            .details
            .as_ref()
            .and_then(|details| Some((details, details.bounds?)))
        else {
            return;
        };
        let palette = self.theme.palette();
        if let Some((x, y)) = panel.surface_origin() {
            let _ = paint_surface_plate(
                surface,
                (x, y, panel.width, panel.height),
                (
                    self.px(PANEL_RADIUS),
                    plate_border(&self.theme, self.density),
                ),
                &self.theme,
                (palette.surface_raised, ChromeLayer::Plate),
            );
        }
        let margin = self.px(PANEL_MARGIN);
        let font = self.face(TextRole::SectionHeader);
        let inner = panel.inset(margin);
        let title = Rect::new(inner.left(), inner.top(), inner.width, font.line_height());
        write(
            surface,
            font,
            title,
            &details.title,
            Color::from(palette.on_surface),
        );
        let top = title.bottom() + to_i32(margin);
        let shown = Rect::new(
            inner.left(),
            top,
            match self.bar(Axis::Facts).bounds {
                Some(bar) => u32::try_from(bar.left() - inner.left())
                    .unwrap_or(0)
                    .saturating_sub(margin / 2),
                None => inner.width,
            },
            u32::try_from(inner.bottom() - top).unwrap_or(0),
        );
        let list = details.facts.measured_height(self.density, &self.theme);
        ScrollView::new(
            ScrollOrientation::Vertical,
            shown,
            self.bar(Axis::Facts).offset(),
        )
        .paint(surface, |surface| {
            details.facts.render(
                surface,
                Rect::new(shown.left(), shown.top(), shown.width, list),
                self.density,
                &self.theme,
            );
        });
        self.draw_bar(surface, Axis::Facts);
    }

    fn draw_notices(&self, surface: &mut Surface) {
        let footer = self.footer();
        if footer == 0 {
            return;
        }
        let palette = self.theme.palette();
        let margin = self.px(PANEL_MARGIN);
        let font = self.face(TextRole::Caption);
        let band = Rect::new(
            self.canvas.left(),
            self.canvas.bottom() - to_i32(footer),
            self.canvas.width,
            footer,
        );
        fill_area(
            surface,
            Rect::new(
                band.left(),
                band.top(),
                band.width,
                plate_border(&self.theme, self.density),
            ),
            Color::from(palette.rim),
        );
        let mut row = Rect::new(
            band.left() + to_i32(margin),
            band.top() + to_i32(margin / 2),
            band.width.saturating_sub(2 * margin),
            font.line_height(),
        );
        let ink = Color::from(palette.on_surface_muted);
        let room = usize::try_from(footer.saturating_sub(margin) / row.height.max(1)).unwrap_or(0);
        let said = self.stated().count();
        let kept = if said > room {
            room.saturating_sub(1)
        } else {
            said
        };
        let rest = (said > kept).then(|| format!("And {} more.", said - kept));
        for text in self.stated().take(kept).chain(rest.as_deref()) {
            write(surface, font, row, text, ink);
            row = Rect::new(row.left(), row.bottom(), row.width, row.height);
        }
    }

    /// Let go of every animation finished by `now_ns`: a list that came all
    /// the way out stays there, and one that is all the way in is gone.
    /// [`render`](Self::render) does this once it has drawn the frame; a shell
    /// whose due frame had nothing in sight to draw calls it itself.
    pub fn settle(&mut self, now_ns: u64) {
        for spread in &mut self.spreads {
            if spread.fade.running() && spread.fade.strength(now_ns) == spread.fade.target() {
                spread.fade.settle();
            }
        }
        let before = self.spreads.len();
        self.spreads
            .retain(|spread| spread.fade.running() || spread.fade.target() != 0);
        self.unframed |= self.spreads.len() != before;
    }

    /// The rectangle a frame that only moves lists must repaint: all that each
    /// moving list can cover, and the stem to its card, clipped to the view —
    /// or `None` when nothing in sight moves. The page beneath a list is laid
    /// out as if nothing were listed, so nothing outside it changes.
    #[must_use]
    pub fn frame_damage(&self) -> Option<Rect> {
        self.spreads
            .iter()
            .filter(|spread| spread.fade.running())
            .filter_map(|spread| {
                let (host, tray) = self.tray(spread)?;
                let card = self.layout.place(host)?.rect;
                Some(
                    self.viewport
                        .to_view(tray.rect.union(&card))
                        .intersection(&self.area),
                )
            })
            .filter(|reach| !reach.is_empty())
            .reduce(|reach, other| reach.union(&other))
    }
}

/// Send `fade` toward `to` from the strength it stands at, answering whether
/// that is somewhere new for it to go.
fn retarget(fade: &mut Fade, now_ns: u64, duration_ms: u16, to: u8) -> bool {
    if fade.target() == to {
        return false;
    }
    *fade = Fade::start(now_ns, duration_ms, fade.strength(now_ns), to);
    true
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
