//! The dialog a debugger's breakpoint is added through: a choice of what
//! stops the machine, then where and what narrows it, read by the emulator
//! that owns the dialog, which refuses here what it cannot hold.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_controls::{
    Button, ButtonContent, ControlRole, ControlState, Dialog, DialogAction, FieldAction,
    FieldControl, FieldGroup, FieldGroupAction, FieldLayout, FieldRow, Keystroke, TextField,
};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::{InputEvent, Key, NamedKey};
use tairix_raster::Surface;
use tairix_theme::Theme;

/// The dialog's title.
pub const TITLE: &str = "Add Breakpoint";

const WIDTH: u32 = 460;

/// The rows: the kind, then what it is at and what narrows it.
mod row {
    pub const KIND: usize = 0;
    pub const AT: usize = 1;
    pub const DETAIL: usize = 2;
}

/// What can stop an emulator's machine.
pub trait Kind: Copy + PartialEq + 'static {
    /// Every kind, as the choice lists it, the first chosen at first.
    const ALL: &'static [(Self, &'static str)];

    /// The two fields' labels; none where the kind has no second.
    fn labels(self) -> (&'static str, Option<&'static str>);
}

/// What the dialog answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked<K> {
    /// Nothing is added.
    Cancel,
    /// What the fields hold, for the emulator to read: the kind, then the
    /// first field's text and the second's.
    Add(K, String, String),
}

/// The dialog's state.
#[derive(Debug)]
pub struct Adding<K: Kind> {
    dialog: Dialog,
    group: FieldGroup,
    kind: K,
    /// The most a field holds.
    most: usize,
    pointer: Point,
    /// The press under way began on an open choice list, so none of it is
    /// the actions'.
    list_press: bool,
}

impl<K: Kind> Adding<K> {
    /// The dialog, its fields holding at most `most` characters; none where
    /// `K` has no kinds.
    #[must_use]
    pub fn new(most: usize) -> Option<Self> {
        let &(kind, _) = K::ALL.first()?;
        let names: Vec<&str> = K::ALL.iter().map(|(_, name)| *name).collect();
        let group = FieldGroup::new(
            "STOP WHEN",
            vec![
                FieldRow::choice("Kind", &names, 0),
                text_row(kind.labels().0, most),
                detail_row(kind, most),
            ],
        );
        let actions = vec![
            Button::labelled("Cancel"),
            Button::new(
                ButtonContent::Label(String::from("Add")),
                ControlRole::Recommended,
            ),
        ];
        Some(Self {
            dialog: Dialog::new(TITLE).in_window().with_actions(actions),
            group,
            kind,
            most,
            pointer: Point::ORIGIN,
            list_press: false,
        })
    }

    /// The window's extent: its width, and as tall as what it holds.
    #[must_use]
    pub fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32) {
        let width = scale.scale_length(WIDTH);
        let band = self.dialog.content_width(width, scale, theme);
        let column =
            FieldGroup::shared_column(core::slice::from_ref(&self.group), band, scale, theme);
        let content = self.group.measured_height(band, column, scale, theme);
        (
            width,
            self.dialog.height_for_content(content, width, scale, theme),
        )
    }

    fn layout(&self, scale: Scale, theme: &Theme) -> (Rect, FieldLayout) {
        let (width, height) = self.extent(scale, theme);
        let bounds = Rect::new(0, 0, width, height);
        let content = self
            .dialog
            .content_rect(bounds, scale, theme)
            .unwrap_or(Rect::EMPTY);
        let column = FieldGroup::shared_column(
            core::slice::from_ref(&self.group),
            content.width,
            scale,
            theme,
        );
        let height = self
            .group
            .measured_height(content.width, column, scale, theme);
        let rect = Rect::new(content.left(), content.top(), content.width, height);
        // A choice list may hang anywhere in the client, over the actions
        // included, since it is modal.
        let layout = FieldLayout::new(rect, column).within(bounds);
        (bounds, self.group.place_popup(layout, scale, theme))
    }

    /// Paints the whole client.
    pub fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme) {
        let (bounds, layout) = self.layout(scale, theme);
        self.dialog.render(surface, bounds, scale, theme);
        self.group.render(surface, layout, scale, theme);
        self.group.render_popup(surface, layout.popup, scale, theme);
    }

    fn listing(&self) -> bool {
        self.group.rows().iter().any(FieldRow::popup_open)
    }

    /// Takes `event` at monotonic `at_ns`: the answer, once there is one.
    pub fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        (scale, theme): (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked<K>> {
        let (bounds, layout) = self.layout(scale, theme);
        let listing = self.listing();
        if let Some(stroke) = Keystroke::pressed(*event, at_ns) {
            if stroke.key == Key::Named(NamedKey::Escape) && !listing {
                return Some(Asked::Cancel);
            }
            if let Some(action) = self.group.on_key(stroke, layout, scale, theme, damage) {
                self.take(&action, bounds, damage);
                return None;
            }
            if listing {
                return None;
            }
            return match self.dialog.on_key(stroke.key) {
                Some(DialogAction::ActionActivated { index }) => Some(self.answer(index)),
                _ => None,
            };
        }
        if let InputEvent::PointerMoved { to } = event {
            self.pointer = *to;
        }
        if matches!(event, InputEvent::PointerPressed { .. }) {
            // A press that takes an open list away is not also a press on
            // whatever the list hung over.
            self.list_press = listing;
        }
        if let Some(action) = self.group.on_pointer(event, layout, scale, theme, damage) {
            self.take(&action, bounds, damage);
        }
        let to_actions = !listing && !self.list_press;
        if matches!(
            event,
            InputEvent::PointerReleased { .. } | InputEvent::PointerCancelled
        ) {
            self.list_press = false;
        }
        if !to_actions {
            return None;
        }
        match self.dialog.on_pointer(event, bounds, scale, theme, damage) {
            Some(DialogAction::ActionActivated { index }) => Some(self.answer(index)),
            _ => None,
        }
    }

    /// What the fields held could not be held: `why`, said under them.
    pub fn refuse(&mut self, why: &str, (scale, theme): (Scale, &Theme), damage: &mut Region) {
        self.dialog = self.dialog.clone().with_message(why);
        damage.add(self.layout(scale, theme).0);
    }

    fn take(&mut self, action: &FieldGroupAction, whole: Rect, damage: &mut Region) {
        if let (row::KIND, FieldAction::Selected { index }) = (action.row, &action.action) {
            let Some(&(kind, _)) = K::ALL.get(*index) else {
                return;
            };
            self.kind = kind;
            let most = self.most;
            let rows = self.group.rows_mut();
            if let Some(at) = rows.get_mut(row::AT) {
                *at = text_row(kind.labels().0, most);
            }
            if let Some(detail) = rows.get_mut(row::DETAIL) {
                *detail = detail_row(kind, most);
            }
            damage.add(whole);
        }
    }

    /// The text of row `n`.
    fn typed(&self, n: usize) -> &str {
        match self.group.rows().get(n).map(FieldRow::control) {
            Some(FieldControl::Text(field)) => field.text(),
            _ => "",
        }
    }

    fn answer(&self, index: usize) -> Asked<K> {
        if index == 0 {
            return Asked::Cancel;
        }
        Asked::Add(
            self.kind,
            String::from(self.typed(row::AT)),
            String::from(self.typed(row::DETAIL).trim()),
        )
    }
}

fn text_row(label: &str, most: usize) -> FieldRow {
    FieldRow::new(
        label,
        FieldControl::Text(TextField::new().with_max_len(most)),
    )
}

/// The detail row of `kind`: a field, or one standing disabled.
fn detail_row<K: Kind>(kind: K, most: usize) -> FieldRow {
    let (_, detail) = kind.labels();
    let mut row = text_row(detail.unwrap_or("\u{2014}"), most);
    if detail.is_none() {
        row.set_state(ControlState::disabled());
    }
    row
}

#[cfg(test)]
#[path = "adding_tests.rs"]
mod tests;
