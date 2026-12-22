//! The join window (`plans/WIRELESS.md` §8): the desktop's own window for a
//! network that needs what the session does not hold — a secured network not
//! remembered, or one joined by name.
//!
//! It is a window of its own rather than a scrim, so the passphrase can be
//! looked up elsewhere while it stands. The passphrase is typed into a
//! [`SecretField`]; it is copied into a wiped buffer only as the join is
//! asked, for the one exchange that carries it, and the field is erased with
//! the window.

use alloc::string::String;
use alloc::vec;

use tairix_abi::input::KeyInput;
use tairix_abi::wlan::{IfName, SecurityFamily, WlanNetworkRecord, PASSPHRASE_MAX};
use tairix_controls::{
    damage, Button, ButtonContent, Checkbox, ColumnAction, ControlRole, Dialog, FieldColumn,
    FieldControl, FieldGroup, FieldRow, FormAction, FormDialog, SecretField, SelectionState,
    TextField,
};
use tairix_util::sentence::sentence;
use tairix_visible::MIXED_SCRIPTS;
use tairix_wlanclient::trip::{
    label as join_label, JoinAsk, Wanted, NAMED_SECURITY, NAME_TYPED_MAX,
};
use tairix_wlanclient::{ssid_mixes_scripts, ssid_shown};
use tairix_wm::{Compositor, InputEvent, Point, Rect, Region, Surface, WindowId};

use crate::alert::{dialog_title, Speaker, ALERT_ARM_NS};
use crate::shell::{prompt_origin, DesktopShell};
use crate::shown::Announced;

/// Diagnostic event id: the join window is on screen and its answers armed,
/// so a host typing into it can wait for a real surface.
pub const WIFI_JOIN_SHOWN: tairix_log::EventId = tairix_log::EventId(20_056);

/// The exact message [`WIFI_JOIN_SHOWN`] is emitted with.
pub const WIFI_JOIN_SHOWN_MESSAGE: &str = "Wi-Fi join window on screen";

/// The window's width, in logical pixels.
const WIDTH: u32 = 420;

/// The window's title, after the desktop's name.
const TITLE: &str = "Join Wi-Fi Network";

const CANCEL: usize = 0;

/// What the window joins.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum JoinTarget {
    /// A network the radio saw.
    Seen {
        /// The radio.
        iface: IfName,
        /// The network.
        network: WlanNetworkRecord,
    },
    /// A network joined by name: one that hides it, or one out of view.
    Other {
        /// The radio.
        iface: IfName,
    },
}

/// How the window was answered.
pub enum JoinOutcome {
    /// Nothing is joined.
    Cancelled,
    /// Join this.
    Join(JoinAsk),
}

/// The rows of the one group, by what each holds.
#[derive(Copy, Clone)]
struct Rows {
    name: Option<usize>,
    security: Option<usize>,
    passphrase: usize,
    remember: usize,
}

/// The join window on screen.
pub struct JoinWindow {
    wm: WindowId,
    target: JoinTarget,
    rows: Rows,
    form: FormDialog,
    extent: (u32, u32),
    armed_at: Option<u64>,
    /// Whether the actions had armed when the press in hand began.
    pressed_armed: bool,
    returns_to: Option<WindowId>,
    owed: Region,
    announced: Announced,
}

impl JoinWindow {
    /// Put the window up for `target`, taking the keyboard: the user has just
    /// asked for it. `None` when its surface or its window cannot be had.
    pub fn open(
        target: JoinTarget,
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
    ) -> Option<Self> {
        let (form, rows) = form_for(target);
        let (scale, theme) = (compositor.scale(), shell.session().active_theme());
        let extent = form.extent(scale, theme);
        let surface = draw(&form, extent, shell, compositor)?;
        let returns_to = shell.router().focused();
        let title = dialog_title(Speaker::Desktop, TITLE);
        let wm = shell.open_alert_window(compositor, None, surface, &title, (0, true, false))?;
        let took = shell.router().focused() == Some(wm);
        Some(Self {
            wm,
            target,
            rows,
            form,
            extent,
            armed_at: None,
            pressed_armed: false,
            returns_to: returns_to.filter(|_| took),
            owed: Region::new(),
            announced: Announced::Unseen,
        })
    }

    /// The window.
    #[must_use]
    pub const fn wm(&self) -> WindowId {
        self.wm
    }

    /// Start the arm delay at `now_ns` if it has not started: a click or a
    /// key meant for what was there a moment ago answers nothing.
    pub fn stamp(&mut self, now_ns: u64) {
        if self.armed_at.is_none() {
            self.armed_at = Some(now_ns.saturating_add(ALERT_ARM_NS));
        }
    }

    fn armed(&self, now_ns: u64) -> bool {
        self.armed_at.is_some_and(|at| now_ns >= at)
    }

    /// One pointer event at the window-local `local`.
    pub fn pointer(
        &mut self,
        local: Point,
        event: &InputEvent,
        now_ns: u64,
        shell: &DesktopShell,
        compositor: &Compositor,
    ) -> Option<JoinOutcome> {
        if matches!(event, InputEvent::PointerPressed { .. }) {
            self.pressed_armed = self.armed(now_ns);
        }
        let mut drew = damage::sink();
        let looks = (compositor.scale(), shell.session().active_theme());
        if !matches!(event, InputEvent::PointerMoved { .. }) {
            let _ = self.form.on_input(
                &InputEvent::PointerMoved { to: local },
                now_ns,
                looks,
                &mut drew,
            );
        }
        let acted = self.form.on_input(event, now_ns, looks, &mut drew);
        let outcome = match acted {
            Some(FormAction::Action(index)) if self.pressed_armed => {
                self.answer(index, looks, &mut drew)
            }
            Some(FormAction::Field(acted)) => {
                self.took(&acted, looks, &mut drew);
                None
            }
            _ => None,
        };
        self.owed.add_region(&drew);
        outcome
    }

    /// One key press.
    pub fn key(
        &mut self,
        record: &KeyInput,
        now_ns: u64,
        shell: &DesktopShell,
        compositor: &Compositor,
    ) -> Option<JoinOutcome> {
        let event = tairix_input::wire::key_input_event(*record);
        let looks = (compositor.scale(), shell.session().active_theme());
        let mut drew = damage::sink();
        let outcome = match self.form.on_input(&event, now_ns, looks, &mut drew) {
            Some(FormAction::Dismissed) => Some(JoinOutcome::Cancelled),
            Some(FormAction::Action(index)) if self.armed(now_ns) => {
                self.answer(index, looks, &mut drew)
            }
            Some(FormAction::Field(acted)) => {
                self.took(&acted, looks, &mut drew);
                None
            }
            _ => None,
        };
        self.owed.add_region(&drew);
        outcome
    }

    /// When the window's marker next moves on its own.
    #[must_use]
    pub fn deadline_ns(&self) -> Option<u64> {
        self.form.deadline_ns()
    }

    /// Bring the window up to `now_ns`.
    pub fn advance(&mut self, now_ns: u64, shell: &DesktopShell, compositor: &Compositor) {
        let looks = (compositor.scale(), shell.session().active_theme());
        let mut drew = damage::sink();
        self.form.advance(now_ns, looks, &mut drew);
        self.owed.add_region(&drew);
    }

    /// A row changed: a choice of security says whether a passphrase is
    /// asked, and any edit takes back the reason stated under the fields.
    fn took(
        &mut self,
        acted: &ColumnAction,
        looks: (tairix_wm::Scale, &tairix_theme::Theme),
        drew: &mut Region,
    ) {
        if Some(acted.action.row) == self.rows.security {
            let open = self.other_family() == Some(SecurityFamily::Open);
            if let Some(row) = self.row_mut(self.rows.passphrase) {
                let mut state = row.state();
                state.enabled = !open;
                row.set_state(state);
            }
            drew.add(self.whole(looks));
        }
        if self.form.set_reason(None) {
            drew.add(self.whole(looks));
        }
    }

    /// Answer action `index`: *Cancel*, or *Join* once what the fields hold
    /// can be joined. A join refused here leaves the window up, saying why.
    fn answer(
        &mut self,
        index: usize,
        looks: (tairix_wm::Scale, &tairix_theme::Theme),
        drew: &mut Region,
    ) -> Option<JoinOutcome> {
        if index == CANCEL {
            return Some(JoinOutcome::Cancelled);
        }
        match self.ask() {
            Ok(ask) => Some(JoinOutcome::Join(ask)),
            Err(why) => {
                if self.form.set_reason(Some(why)) {
                    drew.add(self.whole(looks));
                }
                None
            }
        }
    }

    /// The join the fields ask for, or why they ask for none.
    fn ask(&self) -> Result<JoinAsk, String> {
        let (iface, wanted) = match &self.target {
            JoinTarget::Seen { iface, network } => (*iface, Wanted::Seen(network)),
            JoinTarget::Other { iface } => (
                *iface,
                Wanted::Named {
                    name: self.text(self.rows.name).unwrap_or(""),
                    family: self.other_family().unwrap_or(SecurityFamily::Personal),
                },
            ),
        };
        let typed = self.secret().unwrap_or("");
        JoinAsk::typed(iface, wanted, typed, self.remembered())
            .map_err(|why| sentence(&alloc::format!("{why}")))
    }

    fn row(&self, at: usize) -> Option<&FieldRow> {
        self.form.column().groups().first()?.rows().get(at)
    }

    fn row_mut(&mut self, at: usize) -> Option<&mut FieldRow> {
        self.form
            .column_mut()
            .groups_mut()
            .first_mut()?
            .rows_mut()
            .get_mut(at)
    }

    fn text(&self, at: Option<usize>) -> Option<&str> {
        match self.row(at?)?.control() {
            FieldControl::Text(field) => Some(field.text()),
            _ => None,
        }
    }

    fn secret(&self) -> Option<&str> {
        match self.row(self.rows.passphrase)?.control() {
            FieldControl::Secret(field) => field.secret(),
            _ => None,
        }
    }

    fn remembered(&self) -> bool {
        matches!(
            self.row(self.rows.remember).map(FieldRow::control),
            Some(FieldControl::Checkbox(checkbox)) if checkbox.selection() == SelectionState::Selected
        )
    }

    fn other_family(&self) -> Option<SecurityFamily> {
        match self.row(self.rows.security?)?.control() {
            FieldControl::Combo(combo) => NAMED_SECURITY
                .get(combo.selected()?)
                .map(|(_, family)| *family),
            _ => None,
        }
    }

    fn whole(&self, (scale, theme): (tairix_wm::Scale, &tairix_theme::Theme)) -> Rect {
        let (width, height) = self.form.extent(scale, theme);
        Rect::new(0, 0, width, height)
    }

    /// Redraw the window in the look and at the scale now in use, fitted
    /// again and centred where its size changed.
    pub fn repaint(&mut self, shell: &DesktopShell, compositor: &mut Compositor) {
        let extent = self
            .form
            .extent(compositor.scale(), shell.session().active_theme());
        let resized = extent != self.extent;
        self.extent = extent;
        if let Some(surface) = draw(&self.form, extent, shell, compositor) {
            if compositor.set_surface(self.wm, surface) {
                self.owed.clear();
            }
        }
        if resized {
            if let Some(bounds) = compositor.window(self.wm).map(tairix_wm::Window::bounds) {
                let at = prompt_origin(compositor.screen_rect(), (bounds.width, bounds.height));
                let _ = compositor.move_window(self.wm, at);
            }
        }
    }

    /// Paint what input changed since the last paint.
    pub fn paint_owed(&mut self, shell: &DesktopShell, compositor: &mut Compositor) {
        if self.owed.is_empty() {
            return;
        }
        let (scale, theme) = (compositor.scale(), shell.session().active_theme());
        let form = &self.form;
        if compositor.repaint_window(self.wm, self.extent, &self.owed, |frame, rects| {
            damage::paint_parts(frame, rects, |frame| form.render(frame, scale, theme));
        }) {
            self.owed.clear();
        }
    }

    /// Take the window down, its passphrase erased with it, handing the
    /// keyboard back to the window that held it.
    pub fn close(self, shell: &mut DesktopShell, compositor: &mut Compositor) {
        let _ = shell.close_transient_window(compositor, self.wm, self.returns_to);
    }
}

/// The join window the desktop has up, if any, and the join it was answered
/// with, held for the wireless service until the serve loop takes it.
#[derive(Default)]
pub struct JoinWindows {
    up: Option<JoinWindow>,
    asked: Option<JoinAsk>,
}

impl JoinWindows {
    /// Put a join window up for `target`, taking down one already up: the
    /// network asked for last is the one meant. Answers whether it is up.
    pub fn open(
        &mut self,
        target: JoinTarget,
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
    ) -> bool {
        if let Some(shown) = self.up.take() {
            shown.close(shell, compositor);
        }
        self.up = JoinWindow::open(target, shell, compositor);
        self.up.is_some()
    }

    /// Whether `wm` is the join window.
    #[must_use]
    pub fn owns(&self, wm: WindowId) -> bool {
        self.up.as_ref().is_some_and(|shown| shown.wm() == wm)
    }

    /// One pointer event at the join window's local `local`.
    pub fn pointer(
        &mut self,
        local: Point,
        event: &InputEvent,
        now_ns: u64,
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
    ) {
        let answered = self
            .up
            .as_mut()
            .and_then(|shown| shown.pointer(local, event, now_ns, shell, compositor));
        self.conclude(answered, shell, compositor);
    }

    /// One key press for the join window.
    pub fn key(
        &mut self,
        record: &KeyInput,
        now_ns: u64,
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
    ) {
        let answered = self
            .up
            .as_mut()
            .and_then(|shown| shown.key(record, now_ns, shell, compositor));
        self.conclude(answered, shell, compositor);
    }

    fn conclude(
        &mut self,
        answered: Option<JoinOutcome>,
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
    ) {
        let Some(answered) = answered else {
            return;
        };
        if let Some(shown) = self.up.take() {
            shown.close(shell, compositor);
        }
        if let JoinOutcome::Join(ask) = answered {
            self.asked = Some(ask);
        }
    }

    /// The join the window was answered with, once.
    pub fn take_asked(&mut self) -> Option<JoinAsk> {
        self.asked.take()
    }

    /// Start the window's arm at `now_ns`, the moment it is first on screen.
    pub fn stamp(&mut self, now_ns: u64) {
        if let Some(shown) = self.up.as_mut() {
            shown.stamp(now_ns);
        }
    }

    /// When the window's marker next moves on its own.
    #[must_use]
    pub fn deadline_ns(&self) -> Option<u64> {
        self.up.as_ref().and_then(JoinWindow::deadline_ns)
    }

    /// Fire `report` once the window has been on screen in a `presented`
    /// frame and its answers are armed, at `now_ns`.
    pub fn report_newly_shown(&mut self, now_ns: u64, presented: bool, report: impl FnOnce()) {
        if let Some(shown) = self.up.as_mut() {
            if shown.announced.advance(presented, shown.armed_at, now_ns) {
                report();
            }
        }
    }

    /// When an announcement held back for the window's arm falls due.
    #[must_use]
    pub fn shown_deadline(&self) -> Option<u64> {
        self.up
            .as_ref()
            .and_then(|shown| shown.announced.due(shown.armed_at))
    }

    /// Bring the window up to `now_ns`.
    pub fn advance(&mut self, now_ns: u64, shell: &DesktopShell, compositor: &Compositor) {
        if let Some(shown) = self.up.as_mut() {
            shown.advance(now_ns, shell, compositor);
        }
    }

    /// Paint what input changed in the window since the last paint.
    pub fn paint_owed(&mut self, shell: &DesktopShell, compositor: &mut Compositor) {
        if let Some(shown) = self.up.as_mut() {
            shown.paint_owed(shell, compositor);
        }
    }

    /// Redraw the window in the look and at the scale now in use.
    pub fn repaint(&mut self, shell: &DesktopShell, compositor: &mut Compositor) {
        if let Some(shown) = self.up.as_mut() {
            shown.repaint(shell, compositor);
        }
    }
}

/// What the window says of a network in range: that it asks for a
/// passphrase, and where its name mixes scripts, that it may not be the
/// network it looks like.
fn seen_message(network: &WlanNetworkRecord) -> String {
    let asks = alloc::format!(
        "\u{201c}{}\u{201d} asks for a passphrase.",
        ssid_shown(&network.ssid)
    );
    if ssid_mixes_scripts(&network.ssid) {
        alloc::format!("{asks} {MIXED_SCRIPTS}: it may not be the network it looks like.")
    } else {
        asks
    }
}

/// The form for `target`, and where its rows are.
fn form_for(target: JoinTarget) -> (FormDialog, Rows) {
    let passphrase = FieldRow::new(
        join_label::PASSPHRASE,
        FieldControl::Secret(SecretField::new(PASSPHRASE_MAX)),
    );
    let remember = FieldRow::new(
        "",
        FieldControl::Checkbox(Checkbox::new(
            join_label::REMEMBER,
            SelectionState::Selected,
        )),
    );
    let (message, rows, layout) = match target {
        JoinTarget::Seen { network, .. } => (
            seen_message(&network),
            vec![passphrase, remember],
            Rows {
                name: None,
                security: None,
                passphrase: 0,
                remember: 1,
            },
        ),
        JoinTarget::Other { .. } => {
            let securities: alloc::vec::Vec<&str> =
                NAMED_SECURITY.iter().map(|(label, _)| *label).collect();
            (
                String::from("Join a network by its name, as it is spelt."),
                vec![
                    FieldRow::new(
                        join_label::NAME,
                        FieldControl::Text(TextField::new().with_max_len(NAME_TYPED_MAX)),
                    ),
                    FieldRow::choice(join_label::SECURITY, &securities, 0),
                    passphrase,
                    remember,
                ],
                Rows {
                    name: Some(0),
                    security: Some(1),
                    passphrase: 2,
                    remember: 3,
                },
            )
        }
    };
    let dialog = Dialog::new(TITLE)
        .in_window()
        .with_message(message)
        .with_actions(vec![
            Button::labelled("Cancel"),
            Button::new(
                ButtonContent::Label(String::from("Join")),
                ControlRole::Recommended,
            ),
        ]);
    let group = FieldGroup::new("NETWORK", rows);
    let mut form = FormDialog::new(dialog, FieldColumn::new(vec![group]), WIDTH);
    // What the window asks for is typed straight away.
    form.column_mut().set_focused(true);
    (form, layout)
}

/// `form` drawn whole at the client `extent`.
fn draw(
    form: &FormDialog,
    (width, height): (u32, u32),
    shell: &DesktopShell,
    compositor: &Compositor,
) -> Option<Surface> {
    let mut surface = Surface::new(width, height)?;
    form.render(
        &mut surface,
        compositor.scale(),
        shell.session().active_theme(),
    );
    Some(surface)
}

#[cfg(test)]
#[path = "wifijoin_tests.rs"]
mod tests;
