//! The dialog a debugger's breakpoint is added through: a choice of what
//! stops the machine, then where and what narrows it, read by the emulator
//! that owns the dialog, which refuses here what it cannot hold.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_controls::{
    Button, ButtonContent, ColumnAction, ControlRole, ControlState, Dialog, FieldAction,
    FieldColumn, FieldControl, FieldGroup, FieldRow, FormAction, FormDialog, TextAction, TextField,
};
use tairix_geometry::{Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_raster::Surface;
use tairix_theme::Theme;

/// The dialog's title.
pub(crate) const TITLE: &str = "Add Breakpoint";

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
    form: FormDialog,
    kind: K,
    /// The most a field holds.
    most: usize,
}

impl<K: Kind> Adding<K> {
    /// The dialog, its fields holding at most `most` characters; none where
    /// `K` has no kinds.
    #[must_use]
    pub fn new(most: usize) -> Option<Self> {
        let &(kind, _) = K::ALL.first()?;
        let names: Vec<&str> = K::ALL.iter().map(|(_, name)| *name).collect();
        let (at, detail) = kind.labels();
        let group = FieldGroup::new(
            "STOP WHEN",
            vec![
                FieldRow::choice("Kind", &names, 0),
                text_row(at, most, ""),
                detail_row(detail, most, ""),
            ],
        );
        let dialog = Dialog::new(TITLE).in_window().with_actions(vec![
            Button::labelled("Cancel"),
            Button::new(
                ButtonContent::Label(String::from("Add")),
                ControlRole::Recommended,
            ),
        ]);
        Some(Self {
            form: FormDialog::new(dialog, FieldColumn::new(vec![group]), WIDTH),
            kind,
            most,
        })
    }

    /// The window's extent: its width, and as tall as what it holds.
    #[must_use]
    pub fn extent(&self, scale: Scale, theme: &Theme) -> (u32, u32) {
        self.form.extent(scale, theme)
    }

    /// Paints the whole client.
    pub fn render(&self, surface: &mut Surface, scale: Scale, theme: &Theme) {
        self.form.render(surface, scale, theme);
    }

    /// Takes `event` at monotonic `at_ns`: the answer, once there is one.
    pub fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked<K>> {
        match self.form.on_input(event, at_ns, looks, damage)? {
            FormAction::Field(acted) => {
                self.take(&acted, looks, damage);
                None
            }
            FormAction::Action(index) => Some(self.answer(index)),
            FormAction::Dismissed => Some(Asked::Cancel),
        }
    }

    /// What the fields held could not be held: `why`, said under them.
    pub fn refuse(&mut self, why: &str, looks: (Scale, &Theme), damage: &mut Region) {
        self.say(Some(String::from(why)), looks, damage);
    }

    /// `reason` said under the fields, or none; the dialog redrawn where
    /// that changed.
    fn say(&mut self, reason: Option<String>, looks: (Scale, &Theme), damage: &mut Region) {
        if self.form.dialog_mut().set_reason(reason) {
            damage.add(self.whole(looks));
        }
    }

    /// The whole client, as damage.
    fn whole(&self, (scale, theme): (Scale, &Theme)) -> Rect {
        let (width, height) = self.extent(scale, theme);
        Rect::new(0, 0, width, height)
    }

    fn take(&mut self, acted: &ColumnAction, looks: (Scale, &Theme), damage: &mut Region) {
        match (acted.action.row, &acted.action.action) {
            (row::KIND, FieldAction::Selected { index }) => {
                if let Some(&(kind, _)) = K::ALL.get(*index) {
                    self.choose(kind);
                    self.say(None, looks, damage);
                    damage.add(self.whole(looks));
                }
            }
            (_, FieldAction::Text(TextAction::Edited)) => self.say(None, looks, damage),
            _ => {}
        }
    }

    /// `kind` chosen: each field its label, keeping what was typed where the
    /// label stays the same.
    fn choose(&mut self, kind: K) {
        let (was_at, was_detail) = self.kind.labels();
        let (at, detail) = kind.labels();
        self.kind = kind;
        let most = self.most;
        let kept = |row: usize, keep: bool, typed: &Self| {
            if keep {
                String::from(typed.typed(row))
            } else {
                String::new()
            }
        };
        let at_text = kept(row::AT, was_at == at, self);
        let detail_text = kept(row::DETAIL, detail.is_some() && was_detail == detail, self);
        let Some(group) = self.form.column_mut().groups_mut().first_mut() else {
            return;
        };
        let rows = group.rows_mut();
        if let Some(row) = rows.get_mut(row::AT) {
            *row = text_row(at, most, &at_text);
        }
        if let Some(row) = rows.get_mut(row::DETAIL) {
            *row = detail_row(detail, most, &detail_text);
        }
    }

    /// The text of row `n`.
    fn typed(&self, n: usize) -> &str {
        let row = self
            .form
            .column()
            .groups()
            .first()
            .and_then(|group| group.rows().get(n));
        match row.map(FieldRow::control) {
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

fn text_row(label: &str, most: usize, text: &str) -> FieldRow {
    FieldRow::new(
        label,
        FieldControl::Text(TextField::new().with_max_len(most).with_text(text)),
    )
}

/// The detail row labelled `detail`: a field, or one standing disabled for a
/// kind with none.
fn detail_row(detail: Option<&str>, most: usize, text: &str) -> FieldRow {
    let mut row = text_row(detail.unwrap_or("\u{2014}"), most, text);
    if detail.is_none() {
        row.set_state(ControlState::disabled());
    }
    row
}

#[cfg(test)]
#[path = "adding_tests.rs"]
mod tests;
