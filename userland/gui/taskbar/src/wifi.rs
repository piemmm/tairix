//! The bar's Wi-Fi (`plans/WIRELESS.md` §8): the radio the network signal
//! speaks for and the panel a primary press on it opens — the radio's toggle,
//! what it is doing, the networks around it, and the ways on to another
//! network and to Settings.
//!
//! The panel holds no authority and reads nothing: the session hands it what
//! the wireless service last said ([`WifiState`]) and carries out what a
//! control asks ([`WifiAction`]). What it shows is built when what it draws
//! moves, and not while it is closed, so neither a paint nor a pointer sample
//! formats a name.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::wlan::{
    signal_bars, IfName, SecurityClass, WlanNetworkRecord, WlanState, WlanStatus,
};
use tairix_abi::Errno;
use tairix_controls::{
    paint_surface_plate, plate_border, AuthorityState, Button, ButtonAction, ButtonContent,
    ChromeLayer, ControlState, ListRow, RenderInvariant, RowAction, SelectorAction, Toggle,
};
use tairix_font::BitmapFont;
use tairix_geometry::{to_i32, Point, Rect, Region, Scale};
use tairix_icon::{IconArtwork, IconKind};
use tairix_inline::ArrayVec;
use tairix_input::{InputEvent, Key, NamedKey};
use tairix_raster::{Color, Surface};
use tairix_theme::{TextRole, Theme};
use tairix_util::sentence::sentence;
use tairix_visible::MIXED_SCRIPTS;
use tairix_wlanclient::{
    listing_order, networks_draw_alike, ssid_mixes_scripts, ssid_shown, Sighting, Standing,
    WlanError, NOT_SUPPORTED,
};

use crate::edge::Edge;
use crate::layout::{local_rect, BarLayout};
use crate::notifications::StatusKind;
use crate::popover::panel_origin;
use crate::sound::PanelOutcome;

/// The panel's width in logical pixels: a network's name, its marks and a
/// word of standing.
const PANEL_WIDTH: u32 = 300;

/// The most networks the panel lists: a bound on its height, not a capacity.
/// Settings lists them all.
pub(crate) const PANEL_NETWORKS_MAX: usize = 8;

const TOGGLE_LABEL: &str = "Wi-Fi";
const OTHER_LABEL: &str = "Other Network\u{2026}";
const SETTINGS_LABEL: &str = "Wi-Fi Settings\u{2026}";

/// What the bar shows of Wi-Fi: the radio it speaks for, as the wireless
/// service last said, and whether this session may change what it does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WifiState {
    /// The radio's status.
    pub status: WlanStatus,
    /// The networks it last saw, or why they could not be read.
    pub networks: Result<Vec<WlanNetworkRecord>, WlanError>,
    /// Whether this session may change what the radio does and joins.
    pub may_change: bool,
}

impl WifiState {
    /// The radio's interface name.
    #[must_use]
    pub const fn iface(&self) -> IfName {
        self.status.iface
    }

    /// What the network signal shows for the radio: its strength once joined,
    /// joining, on and joined to nothing, or off.
    #[must_use]
    pub fn signal(&self) -> StatusKind {
        if !self.status.radio {
            return StatusKind::WifiOff;
        }
        match (self.status.state, self.status.link) {
            (WlanState::Connected, Some(link)) => StatusKind::Wifi(signal_bars(link.quality)),
            (WlanState::Joining, _) => StatusKind::WifiJoining,
            _ => StatusKind::WifiDisconnected,
        }
    }

    /// The one line the panel states the radio's standing in.
    fn headline(&self) -> String {
        Standing::of(&self.status).to_string()
    }

    /// Whether the radio is joined to a network, or joining one, so it may
    /// be asked to leave.
    fn joined(&self) -> bool {
        Standing::of(&self.status).joined()
    }

    /// Whether `other` draws as this does in the panel, which states of the
    /// radio only its standing — no figure of its link.
    fn draws_as(&self, other: &Self) -> bool {
        self.status.iface == other.status.iface
            && Standing::of(&self.status) == Standing::of(&other.status)
            && networks_draw_alike(&self.networks, &other.networks)
            && self.may_change == other.may_change
    }
}

/// What a control of the panel asks of the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WifiAction {
    /// The panel opened on a radio that is on: what is around it is worth
    /// looking for afresh.
    Scan {
        /// The radio.
        iface: IfName,
    },
    /// Turn the radio on or off.
    SetRadio {
        /// The radio.
        iface: IfName,
        /// On.
        on: bool,
    },
    /// Leave the network joined, or stop joining one.
    Disconnect {
        /// The radio.
        iface: IfName,
    },
    /// Join a network the radio saw.
    Join {
        /// The radio.
        iface: IfName,
        /// The network, as the radio last saw it.
        network: WlanNetworkRecord,
    },
    /// Join a network by name: one that hides it, or one not in view.
    JoinOther {
        /// The radio.
        iface: IfName,
    },
    /// Open Settings at its Wi-Fi pane.
    OpenSettings,
}

/// What opening the panel came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Opened {
    /// There is no radio to open it for.
    No,
    /// Open, asking nothing.
    Open,
    /// Open, asking for a scan.
    Scanning(WifiAction),
}

/// A part of the panel the keyboard can rest on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Part {
    Toggle,
    Disconnect,
    Row(usize),
    Other,
    Settings,
}

/// Where the open panel and its parts lie, in screen coordinates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WifiPanelLayout {
    /// The whole panel.
    pub panel: Rect,
    /// The radius the window manager rounds it with, the plate's own.
    pub corner_radius: u32,
    /// The radio's toggle.
    pub toggle: Rect,
    /// The line stating what the radio is doing.
    pub headline: Rect,
    /// *Disconnect*, while the radio is joined or joining.
    pub disconnect: Option<Rect>,
    /// Why the controls are denied, while they are.
    pub notice: Option<Rect>,
    /// One row per network listed.
    pub rows: ArrayVec<Rect, PANEL_NETWORKS_MAX>,
    /// *Other Network…*.
    pub other: Rect,
    /// *Wi-Fi Settings…*.
    pub settings: Rect,
}

impl WifiPanelLayout {
    /// The panel opened outward from `anchor`, the network signal's slot on
    /// `bar` pinned to `edge`, laid out for what `panel` holds.
    pub(crate) fn compute(
        edge: Edge,
        bar: &BarLayout,
        anchor: Rect,
        panel: &WifiPanel,
        scale: Scale,
        theme: &Theme,
    ) -> Self {
        let metrics = theme.metrics();
        let inset = scale.scale_length(metrics.control_inset);
        let gap = scale.scale_length(metrics.control_gap);
        let row = scale.scale_length(metrics.control_height);
        let caption = BitmapFont::for_role(theme.fonts(), TextRole::Caption, scale);
        let width = scale.scale_length(PANEL_WIDTH);
        let inner = width.saturating_sub(inset * 2);
        let notice_height = panel
            .notice
            .as_ref()
            .map_or(0, |_| caption.line_height() + gap);
        let listed = u32::try_from(panel.rows.len()).unwrap_or(u32::MAX);
        let list_height = match listed {
            0 => 0,
            rows => row.saturating_mul(rows).saturating_add(gap),
        };
        let height = (inset * 2)
            .saturating_add(row * 3)
            .saturating_add(gap * 2)
            .saturating_add(notice_height)
            .saturating_add(list_height);
        let origin = panel_origin(edge, bar.bar, anchor, width, height);
        let left = origin.x.saturating_add(to_i32(inset));
        let mut top = origin.y.saturating_add(to_i32(inset));
        let mut take = |height: u32, after: u32| {
            let rect = Rect::new(left, top, inner, height);
            top = top.saturating_add(to_i32(height + after));
            rect
        };
        let toggle = take(row, gap);
        let status = take(row, gap);
        let notice = panel
            .notice
            .as_ref()
            .map(|_| take(caption.line_height(), gap));
        let last = panel.rows.len().saturating_sub(1);
        let mut rows = ArrayVec::new();
        for at in 0..panel.rows.len() {
            // The panel lists no more networks than it has rows for.
            let _ = rows.try_push(take(row, if at == last { gap } else { 0 }));
        }
        let actions = take(row, 0);
        let (headline, disconnect) = if panel.shows_disconnect() {
            let button = panel
                .disconnect
                .measured_width(scale, theme)
                .min(status.width / 2);
            let headline_width = status.width.saturating_sub(button + gap);
            (
                Rect::new(status.left(), status.top(), headline_width, status.height),
                Some(Rect::new(
                    status.right().saturating_sub(to_i32(button)),
                    status.top(),
                    button,
                    status.height,
                )),
            )
        } else {
            (status, None)
        };
        let half = actions.width.saturating_sub(gap) / 2;
        let other = Rect::new(actions.left(), actions.top(), half, actions.height);
        let settings = Rect::new(
            actions.right().saturating_sub(to_i32(half)),
            actions.top(),
            half,
            actions.height,
        );
        Self {
            panel: Rect::new(origin.x, origin.y, width, height),
            corner_radius: scale.scale_length(metrics.popup_corner_radius),
            toggle,
            headline,
            disconnect,
            notice,
            rows,
            other,
            settings,
        }
    }

    fn part(&self, part: Part) -> Option<Rect> {
        match part {
            Part::Toggle => Some(self.toggle),
            Part::Disconnect => self.disconnect,
            Part::Row(at) => self.rows.get(at).copied(),
            Part::Other => Some(self.other),
            Part::Settings => Some(self.settings),
        }
    }
}

/// The Wi-Fi panel the network signal opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WifiPanel {
    open: bool,
    state: Option<WifiState>,
    settings_installed: bool,
    toggle: Toggle,
    headline: String,
    /// Why the controls are denied, while they are.
    notice: Option<String>,
    disconnect: Button,
    rows: Vec<ListRow>,
    /// The network each row stands for.
    listed: Vec<WlanNetworkRecord>,
    other: Button,
    settings: Button,
    /// Whether *Disconnect* stands beside the headline.
    joined: bool,
    focus: Option<Part>,
    /// Where the pointer last was, for rows built under it.
    pointer: RenderInvariant<Point>,
    /// Where the rows lay when the pointer last moved: what it rests on.
    rows_at: RenderInvariant<Rect>,
    /// A press is held on the panel: nothing it draws moves until it ends.
    pressing: RenderInvariant<bool>,
    /// A reading arrived during the press, to be shown once it ends.
    deferred: RenderInvariant<bool>,
    /// The rows keep an order a reading has since changed, for the pointer
    /// resting on them: the reading's own order is shown once it leaves.
    holding: RenderInvariant<bool>,
    /// How many networks the open panel was last reported listing.
    announced: Option<usize>,
}

impl Default for WifiPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiPanel {
    /// A closed panel with no radio.
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            state: None,
            settings_installed: false,
            toggle: Toggle::new(TOGGLE_LABEL, false),
            headline: String::new(),
            notice: None,
            disconnect: Button::labelled(Standing::NotConnected.leave_label()),
            rows: Vec::new(),
            listed: Vec::new(),
            other: Button::labelled(OTHER_LABEL),
            settings: Button::labelled(SETTINGS_LABEL),
            joined: false,
            focus: None,
            pointer: RenderInvariant::new(Point::ORIGIN),
            rows_at: RenderInvariant::new(Rect::new(0, 0, 0, 0)),
            pressing: RenderInvariant::new(false),
            deferred: RenderInvariant::new(false),
            holding: RenderInvariant::new(false),
            announced: None,
        }
    }

    /// Whether the panel is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// The networks the panel lists, in its order.
    #[must_use]
    pub fn listed(&self) -> &[WlanNetworkRecord] {
        &self.listed
    }

    /// Open the panel, if there is a radio to show, asking for a scan when
    /// the radio is on and this session may change it.
    pub(crate) fn open(&mut self) -> Opened {
        let Some(state) = self.state.as_ref() else {
            return Opened::No;
        };
        let scan = WifiAction::Scan {
            iface: state.iface(),
        };
        let opened = if state.status.radio && state.may_change {
            Opened::Scanning(scan)
        } else {
            Opened::Open
        };
        self.open = true;
        self.announced = None;
        *self.pressing = false;
        if core::mem::take(&mut *self.deferred) || *self.holding {
            self.restate();
        }
        self.set_focus(None);
        opened
    }

    /// Close the panel.
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.announced = None;
        *self.pressing = false;
        *self.rows_at = Rect::new(0, 0, 0, 0);
        self.cancel_pointer();
        self.set_focus(None);
    }

    /// The pointer is no longer the panel's: no control stays pressed,
    /// armed or hovered, so no release after the panel reopens acts.
    fn cancel_pointer(&mut self) {
        let cancel = InputEvent::PointerCancelled;
        let nowhere = Rect::new(0, 0, 0, 0);
        let mut unseen = tairix_controls::damage::sink();
        let _ = self.toggle.on_pointer(&cancel, nowhere, &mut unseen);
        let _ = self.disconnect.on_pointer(&cancel, nowhere, &mut unseen);
        for row in &mut self.rows {
            let _ = row.on_pointer(&cancel, nowhere, &mut unseen);
        }
        let _ = self.other.on_pointer(&cancel, nowhere, &mut unseen);
        let _ = self.settings.on_pointer(&cancel, nowhere, &mut unseen);
    }

    /// Fire `report` with how many networks the open panel lists, once for
    /// each listing on screen: what a host clicking a network waits on.
    pub(crate) fn report_listed(&mut self, report: impl FnOnce(usize)) {
        let listed = self.listed.len();
        if self.open && listed > 0 && self.announced != Some(listed) {
            self.announced = Some(listed);
            report(listed);
        }
    }

    /// Whether Settings is installed, which *Wi-Fi Settings…* opens.
    pub(crate) fn set_settings_installed(&mut self, installed: bool) -> bool {
        if self.settings_installed == installed {
            return false;
        }
        self.settings_installed = installed;
        self.restate()
    }

    /// Adopt what the wireless service last said, answering whether the
    /// panel's pixels moved. A radio that went away closes the panel.
    pub(crate) fn adopt(&mut self, state: Option<WifiState>) -> bool {
        let alike = match (&self.state, &state) {
            (Some(held), Some(fresh)) => held.draws_as(fresh),
            (held, fresh) => held.is_none() && fresh.is_none(),
        };
        if alike {
            self.state = state;
            return false;
        }
        if state.is_none() {
            self.close();
        }
        self.state = state;
        self.restate()
    }

    /// Build what the panel shows from the radio's state, keeping the
    /// keyboard on the part it rests on, answering whether anything it draws
    /// moved. A press held on the panel defers it to the press's end, so
    /// nothing moves between a press and its release; a closed panel, to its
    /// opening.
    fn restate(&mut self) -> bool {
        if *self.pressing || !self.open {
            *self.deferred = true;
            return false;
        }
        let focused = self.focus.map(|part| self.part_key(part));
        let Some(state) = self.state.as_ref() else {
            self.rows.clear();
            self.listed.clear();
            return true;
        };
        let toggle = (self.toggle.is_on(), self.toggle.state());
        let controls = (
            self.disconnect.state(),
            self.other.state(),
            self.settings.state(),
            self.joined,
        );
        let may = |enabled: bool| {
            let mut control = ControlState::idle();
            control.enabled = enabled && state.may_change;
            control.authority = if state.may_change {
                AuthorityState::Allowed
            } else {
                AuthorityState::Denied
            };
            control
        };
        self.toggle.set_on(state.status.radio);
        self.toggle.set_state(may(true));
        let headline = state.headline();
        let notice = match &state.networks {
            Err(error) => Some(sentence(&format!("networks could not be listed: {error}"))),
            Ok(_) => (!state.may_change)
                .then(|| sentence(&WlanError::Refused(Errno::ReadOnly).to_string())),
        };
        let mut moved = headline != self.headline || notice != self.notice;
        self.headline = headline;
        self.notice = notice;
        self.joined = state.joined();
        self.disconnect.set_state(may(self.joined));
        let leave = Standing::of(&state.status).leave_label();
        let relabelled = !matches!(
            self.disconnect.content(),
            ButtonContent::Label(label) if label == leave
        ) && self
            .disconnect
            .set_content(ButtonContent::Label(String::from(leave)));
        let fresh = if state.status.radio {
            ordered(state.networks.as_deref().unwrap_or_default())
        } else {
            Vec::new()
        };
        let listed = if self.pointer_on_rows() {
            let listed = held(&self.listed, &fresh);
            *self.holding = listed != fresh;
            listed
        } else {
            *self.holding = false;
            fresh
        };
        let pointer = *self.pointer;
        let rows = listed
            .iter()
            .map(|network| {
                let mut row = row_of(network, state, may(network.security.family().is_some()))
                    .with_pointer(pointer);
                let before = self
                    .listed
                    .iter()
                    .position(|was| same_network(was, network));
                if let Some(old) = before.and_then(|at| self.rows.get(at)) {
                    row.carry_press(old);
                }
                row
            })
            .collect();
        self.listed = listed;
        let old_rows = core::mem::replace(&mut self.rows, rows);
        self.other.set_state(may(state.status.radio));
        let mut settings = ControlState::idle();
        settings.enabled = self.settings_installed;
        self.settings.set_state(settings);
        let part = focused.and_then(|key| self.part_of(&key));
        self.set_focus(part);
        moved |= relabelled
            || self.rows != old_rows
            || (self.toggle.is_on(), self.toggle.state()) != toggle
            || (
                self.disconnect.state(),
                self.other.state(),
                self.settings.state(),
                self.joined,
            ) != controls;
        moved
    }

    const fn shows_disconnect(&self) -> bool {
        self.joined
    }

    fn pointer_on_rows(&self) -> bool {
        self.rows_at.contains(*self.pointer)
    }

    /// Feed a pointer event, in screen coordinates, to the open panel.
    pub(crate) fn on_pointer(
        &mut self,
        event: &InputEvent,
        pointer: Point,
        layout: &WifiPanelLayout,
        damage: &mut Region,
    ) -> PanelOutcome<WifiAction> {
        *self.pointer = pointer;
        *self.rows_at = layout
            .rows
            .iter()
            .fold(Rect::new(0, 0, 0, 0), |span, row| span.union(row));
        let Some(iface) = self.state.as_ref().map(WifiState::iface) else {
            return PanelOutcome::Dismiss;
        };
        if matches!(event, InputEvent::PointerPressed { .. }) {
            if !layout.panel.contains(pointer) {
                return PanelOutcome::Dismiss;
            }
            *self.pressing = true;
        }
        let mut action = None;
        if let Some(SelectorAction::Set { on }) =
            self.toggle.on_pointer(event, layout.toggle, damage)
        {
            action = Some(WifiAction::SetRadio { iface, on });
        }
        if let Some(rect) = layout.disconnect {
            if let Some(ButtonAction::Activated) = self.disconnect.on_pointer(event, rect, damage) {
                action = Some(WifiAction::Disconnect { iface });
            }
        }
        for (at, (row, rect)) in self.rows.iter_mut().zip(&layout.rows).enumerate() {
            if let Some(RowAction::Activated) = row.on_pointer(event, *rect, damage) {
                action = self.listed.get(at).and_then(|network| join(iface, network));
            }
        }
        if let Some(ButtonAction::Activated) = self.other.on_pointer(event, layout.other, damage) {
            action = Some(WifiAction::JoinOther { iface });
        }
        if let Some(ButtonAction::Activated) =
            self.settings.on_pointer(event, layout.settings, damage)
        {
            action = Some(WifiAction::OpenSettings);
        }
        let released = matches!(
            event,
            InputEvent::PointerReleased { .. } | InputEvent::PointerCancelled
        );
        if released {
            *self.pressing = false;
        }
        let owed = (released && core::mem::take(&mut *self.deferred))
            || (*self.holding && !self.pointer_on_rows());
        if owed && self.restate() {
            damage.add(layout.panel);
        }
        match action {
            Some(action) => PanelOutcome::Act(action),
            None if damage.is_empty() => PanelOutcome::Ignored,
            None => PanelOutcome::Changed,
        }
    }

    /// Feed a key to the open panel: Escape closes it, the arrows and Tab
    /// move the keyboard between its parts, and Space or Enter acts on the
    /// part it rests on.
    pub(crate) fn on_key(
        &mut self,
        key: Key,
        shift: bool,
        layout: &WifiPanelLayout,
        damage: &mut Region,
    ) -> PanelOutcome<WifiAction> {
        let Some(iface) = self.state.as_ref().map(WifiState::iface) else {
            return PanelOutcome::Dismiss;
        };
        let back = match key {
            Key::Named(NamedKey::Escape) => return PanelOutcome::Dismiss,
            Key::Named(NamedKey::Up) => Some(true),
            Key::Named(NamedKey::Down) => Some(false),
            Key::Named(NamedKey::Tab) => Some(shift),
            _ => None,
        };
        if let Some(back) = back {
            let before = self.focus;
            let next = self.step_focus(back);
            if next == before {
                return PanelOutcome::Ignored;
            }
            for part in [before, next].into_iter().flatten() {
                if let Some(rect) = layout.part(part) {
                    damage.add(rect);
                }
            }
            self.set_focus(next);
            return PanelOutcome::Changed;
        }
        let action = match self.focus {
            Some(Part::Toggle) => self
                .toggle
                .on_key(key)
                .map(|SelectorAction::Set { on }| WifiAction::SetRadio { iface, on }),
            Some(Part::Disconnect) => self
                .disconnect
                .on_key(key)
                .map(|ButtonAction::Activated| WifiAction::Disconnect { iface }),
            Some(Part::Row(at)) => match self.rows.get_mut(at).and_then(|row| row.on_key(key)) {
                Some(RowAction::Activated) => {
                    self.listed.get(at).and_then(|network| join(iface, network))
                }
                None => None,
            },
            Some(Part::Other) => self
                .other
                .on_key(key)
                .map(|ButtonAction::Activated| WifiAction::JoinOther { iface }),
            Some(Part::Settings) => self
                .settings
                .on_key(key)
                .map(|ButtonAction::Activated| WifiAction::OpenSettings),
            None => None,
        };
        action.map_or(PanelOutcome::Ignored, PanelOutcome::Act)
    }

    /// The parts the keyboard may rest on, in order.
    fn parts(&self) -> Vec<Part> {
        let mut parts = Vec::with_capacity(self.rows.len() + 4);
        let usable = |state: ControlState| state.enabled;
        if usable(self.toggle.state()) {
            parts.push(Part::Toggle);
        }
        if self.shows_disconnect() && usable(self.disconnect.state()) {
            parts.push(Part::Disconnect);
        }
        parts.extend(
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, row)| usable(row.state()))
                .map(|(at, _)| Part::Row(at)),
        );
        if usable(self.other.state()) {
            parts.push(Part::Other);
        }
        if usable(self.settings.state()) {
            parts.push(Part::Settings);
        }
        parts
    }

    /// The part one step on from the focus, backwards when `back`, wrapping.
    fn step_focus(&self, back: bool) -> Option<Part> {
        let parts = self.parts();
        let last = parts.len().checked_sub(1)?;
        let at = match (
            self.focus
                .and_then(|part| parts.iter().position(|p| *p == part)),
            back,
        ) {
            (None | Some(0), true) => last,
            (None, false) => 0,
            (Some(at), true) => at - 1,
            (Some(at), false) if at == last => 0,
            (Some(at), false) => at + 1,
        };
        parts.get(at).copied()
    }

    fn set_focus(&mut self, part: Option<Part>) {
        self.focus = part;
        self.toggle.set_focused(part == Some(Part::Toggle));
        self.disconnect.set_focused(part == Some(Part::Disconnect));
        for (at, row) in self.rows.iter_mut().enumerate() {
            row.set_focused(part == Some(Part::Row(at)));
        }
        self.other.set_focused(part == Some(Part::Other));
        self.settings.set_focused(part == Some(Part::Settings));
    }

    /// What `part` is, in terms that survive the rows being rebuilt.
    fn part_key(&self, part: Part) -> PartKey {
        match part {
            Part::Row(at) => self.listed.get(at).map_or(PartKey::Part(part), |network| {
                PartKey::Network(Sighting::of(network))
            }),
            other => PartKey::Part(other),
        }
    }

    /// The part `key` names now, if it remains and the keyboard may rest
    /// on it.
    fn part_of(&self, key: &PartKey) -> Option<Part> {
        let part = match *key {
            PartKey::Network(sighting) => Part::Row(
                self.listed
                    .iter()
                    .position(|network| Sighting::of(network) == sighting)?,
            ),
            PartKey::Part(part) => part,
        };
        self.parts().contains(&part).then_some(part)
    }

    /// Visit each network's row laid out as `layout` with every glyph it asks
    /// the artwork cache for as it paints, by kind and side.
    pub(crate) fn visit_glyphs(
        &self,
        layout: &WifiPanelLayout,
        (scale, theme): (Scale, &Theme),
        mut visit: impl FnMut(Rect, IconKind, u32),
    ) {
        for (row, &rect) in self.rows.iter().zip(&layout.rows) {
            for (kind, side) in row.glyphs(rect, scale, theme) {
                visit(rect, kind, side);
            }
        }
    }

    /// Paint the open panel into its own surface, the part `within` of it,
    /// its networks wearing the pictures `artwork` resolves.
    pub(crate) fn paint(
        &self,
        layout: &WifiPanelLayout,
        (scale, theme): (Scale, &Theme),
        artwork: &mut dyn IconArtwork,
        surface: &mut Surface,
        within: Rect,
    ) {
        if self.state.is_none() {
            return;
        }
        let origin = layout.panel.origin;
        let reached = |rect: Rect| {
            Some(local_rect(rect, origin)).filter(|rect| !within.intersection(rect).is_empty())
        };
        let _ = paint_surface_plate(
            surface,
            (0, 0, layout.panel.width, layout.panel.height),
            (layout.corner_radius, plate_border(theme, scale)),
            theme,
            (theme.palette().surface_raised, ChromeLayer::Ground),
        );
        if let Some(rect) = reached(layout.toggle) {
            self.toggle.render(surface, rect, scale, theme);
        }
        if let Some(headline) = reached(layout.headline) {
            let body = BitmapFont::for_role(theme.fonts(), TextRole::Body, scale);
            body.draw_text(
                surface,
                headline.left(),
                body.centred_top(headline.top(), headline.height),
                body.truncate_to_width(&self.headline, headline.width),
                Color::from(theme.palette().on_surface),
            );
        }
        if let Some(rect) = layout.disconnect.and_then(reached) {
            self.disconnect.render(surface, rect, scale, theme);
        }
        if let (Some(notice), Some(rect)) = (self.notice.as_ref(), layout.notice.and_then(reached))
        {
            let caption = BitmapFont::for_role(theme.fonts(), TextRole::Caption, scale);
            caption.draw_text(
                surface,
                rect.left(),
                rect.top(),
                caption.truncate_to_width(notice, rect.width),
                Color::from(theme.palette().on_surface_muted),
            );
        }
        for (row, rect) in self.rows.iter().zip(&layout.rows) {
            if let Some(rect) = reached(*rect) {
                row.render(surface, rect, scale, theme, artwork, None);
            }
        }
        if let Some(rect) = reached(layout.other) {
            self.other.render(surface, rect, scale, theme);
        }
        if let Some(rect) = reached(layout.settings) {
            self.settings.render(surface, rect, scale, theme);
        }
    }
}

/// A part, or the network a row stands for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum PartKey {
    Part(Part),
    Network(Sighting),
}

/// `fresh`, with the networks `old` listed where they were, for a list the
/// pointer rests on: no row moves under it. Networks new to it follow.
fn held(old: &[WlanNetworkRecord], fresh: &[WlanNetworkRecord]) -> Vec<WlanNetworkRecord> {
    let mut listed: Vec<WlanNetworkRecord> = old
        .iter()
        .filter_map(|was| fresh.iter().find(|now| same_network(was, now)).copied())
        .collect();
    listed.extend(
        fresh
            .iter()
            .filter(|now| !old.iter().any(|was| same_network(was, now))),
    );
    listed
}

/// Whether `a` and `b` are the one network, which its row stands for.
fn same_network(a: &WlanNetworkRecord, b: &WlanNetworkRecord) -> bool {
    Sighting::of(a) == Sighting::of(b)
}

/// What choosing `network` asks: to join it, unless it is the one joined.
fn join(iface: IfName, network: &WlanNetworkRecord) -> Option<WifiAction> {
    (!network.connected && network.security.family().is_some()).then_some(WifiAction::Join {
        iface,
        network: *network,
    })
}

/// The networks the panel lists: the first [`PANEL_NETWORKS_MAX`] in the
/// order every surface lists them. A network that hides its name is joined
/// through *Other Network…*.
fn ordered(networks: &[WlanNetworkRecord]) -> Vec<WlanNetworkRecord> {
    listing_order(networks)
        .into_iter()
        .take(PANEL_NETWORKS_MAX)
        .copied()
        .collect()
}

/// The row standing for `network`: its strength, its name, the secured mark
/// where it asks for a passphrase, and a word for where it stands.
fn row_of(network: &WlanNetworkRecord, state: &WifiState, control: ControlState) -> ListRow {
    let mut row = ListRow::new(ssid_shown(&network.ssid))
        .with_icon(IconKind::wifi_signal(signal_bars(network.quality)))
        .with_state(control);
    if network.security != SecurityClass::Open {
        row = row.with_mark(IconKind::Secured);
    }
    if let Some(standing) = standing(network, state) {
        row = row.with_trailing(standing);
    }
    row.set_selected(network.connected);
    row
}

/// What a network's row says of it after its name: a name that may pass for
/// another's is said before anything but the link it is.
fn standing(network: &WlanNetworkRecord, state: &WifiState) -> Option<&'static str> {
    let joining = state.status.state == WlanState::Joining
        && state
            .status
            .link
            .is_some_and(|link| link.network.ssid == network.ssid);
    if network.connected {
        Some("Connected")
    } else if joining {
        Some("Joining")
    } else if ssid_mixes_scripts(&network.ssid) {
        Some(MIXED_SCRIPTS)
    } else if network.security.family().is_none() {
        Some(NOT_SUPPORTED)
    } else if network.known {
        Some("Known")
    } else {
        None
    }
}

#[cfg(test)]
#[path = "wifi_tests.rs"]
pub(crate) mod tests;
